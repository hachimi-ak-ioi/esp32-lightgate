//! 动量守恒实验状态机。
//!
//! 气垫导轨实验中，每个滑块有两个遮光条，通过一次光电门产生两次遮断事件。
//! 本模块将同一滑块连续两次 speed 事件配对取平均，作为一次有效速度。
//!
//! Gate0 → 滑块 m₁（碰前 v₁，碰后 v₁'）
//! Gate1 → 滑块 m₂（碰前 v₂，碰后 v₂'）
//! 动量守恒验证: m₁v₁ + m₂v₂ ≈ m₁v₁' + m₂v₂'

use std::time::{Duration, Instant};

/// 同一门连续两次遮光视为同一滑块通过的最大时间间隔
const PAIR_WINDOW: Duration = Duration::from_millis(500);
/// 事件日志最大行数（超出时截断旧条目，防止内存无限增长）
const MAX_LOG_LINES: usize = 200;

// ── 实验阶段 ─────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    /// 未开始
    Idle,
    /// 实验中——等待数据
    Running,
    /// 采集完成 (4 对均完成)
    Complete,
}

// ── 速度槽位 ─────────────────────────────────────────────────────────────

/// 四个速度值对应的槽位
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpeedSlot {
    V1,   // Gate0 第一对 → m₁ 碰前
    V1P,  // Gate0 第二对 → m₁ 碰后
    V2,   // Gate1 第一对 → m₂ 碰前
    V2P,  // Gate1 第二对 → m₂ 碰后
}

impl SpeedSlot {
    pub fn label(&self) -> &'static str {
        match self {
            SpeedSlot::V1 => "m₁ 碰前 v₁",
            SpeedSlot::V1P => "m₁ 碰后 v₁'",
            SpeedSlot::V2 => "m₂ 碰前 v₂",
            SpeedSlot::V2P => "m₂ 碰后 v₂'",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "v1" => Some(SpeedSlot::V1),
            "v1p" => Some(SpeedSlot::V1P),
            "v2" => Some(SpeedSlot::V2),
            "v2p" => Some(SpeedSlot::V2P),
            _ => None,
        }
    }

    /// 在 signs 数组中的索引
    pub fn idx(&self) -> usize {
        match self {
            SpeedSlot::V1 => 0,
            SpeedSlot::V1P => 1,
            SpeedSlot::V2 => 2,
            SpeedSlot::V2P => 3,
        }
    }
}

// ── 配对事件 ─────────────────────────────────────────────────────────────

#[derive(Clone)]
#[allow(dead_code)]
pub struct PairingEvent {
    pub gate: u8,
    pub avg_speed: f64,
    pub raw: [f64; 2],
    pub which: SpeedSlot,
}

// ── 完整状态（序列化后推送前端） ────────────────────────────────────────

#[derive(Clone)]
pub struct MomentumState {
    pub phase: Phase,
    pub m1_kg: f64,
    pub m2_kg: f64,
    pub v1: Option<f64>,
    pub v1p: Option<f64>,
    pub v2: Option<f64>,
    pub v2p: Option<f64>,
    pub signs: [i8; 4],
    pub p_before: Option<f64>,
    pub p_after: Option<f64>,
    pub error_pct: Option<f64>,
    /// 碰撞前总动能 (J) = ½m₁v₁² + ½m₂v₂²
    pub ke_before: Option<f64>,
    /// 碰撞后总动能 (J) = ½m₁v₁'² + ½m₂v₂'²
    pub ke_after: Option<f64>,
    /// 弹性系数 = KE_after / KE_before (≈1 → 弹性, <1 → 非弹性)
    pub elasticity: Option<f64>,
    pub paired_count: u8,
    pub log: Vec<String>,
}

impl MomentumState {
    /// 转为 serde_json::Value 以便 WebSocket 推送
    pub fn to_json_value(&self) -> serde_json::Value {
        let phase_str = match self.phase {
            Phase::Idle => "idle",
            Phase::Running => "running",
            Phase::Complete => "complete",
        };
        // 过滤 NaN/Inf 防止序列化静默丢弃
        let sanitize = |v: Option<f64>| -> Option<f64> {
            v.filter(|x| x.is_finite())
        };
        serde_json::json!({
            "type": "momentum_state",
            "phase": phase_str,
            "m1_kg": self.m1_kg,
            "m2_kg": self.m2_kg,
            "v1": sanitize(self.v1),
            "v1p": sanitize(self.v1p),
            "v2": sanitize(self.v2),
            "v2p": sanitize(self.v2p),
            "signs": self.signs,
            "p_before": sanitize(self.p_before),
            "p_after": sanitize(self.p_after),
            "error_pct": sanitize(self.error_pct),
            "ke_before": sanitize(self.ke_before),
            "ke_after": sanitize(self.ke_after),
            "elasticity": sanitize(self.elasticity),
            "paired_count": self.paired_count,
            "log": self.log,
        })
    }
}

// ── 状态机 ──────────────────────────────────────────────────────────────

pub struct MomentumExperiment {
    phase: Phase,
    m1_kg: f64,
    m2_kg: f64,
    v1: Option<f64>,
    v1p: Option<f64>,
    v2: Option<f64>,
    v2p: Option<f64>,
    /// [v1, v1p, v2, v2p] 的方向符号 (±1)
    signs: [i8; 4],
    /// 每门的待配对缓冲: (时间戳, 速度 m/s)
    pending: [(Option<Instant>, Option<f64>); 2],
    /// 每门已完成的配对次数 — 按顺序分配槽位
    gate_pair_count: [u8; 2],
    log: Vec<String>,
}

impl MomentumExperiment {
    pub fn new() -> Self {
        Self {
            phase: Phase::Idle,
            m1_kg: 0.150,
            m2_kg: 0.150,
            v1: None,
            v1p: None,
            v2: None,
            v2p: None,
            signs: [1, 1, 1, 1],
            pending: [(None, None), (None, None)],
            gate_pair_count: [0, 0],
            log: Vec::new(),
        }
    }

    // ── 公开查询 ─────────────────────────────────────────────────────────

    pub fn state(&self) -> MomentumState {
        let (p_before, p_after, error_pct) = self.compute_momentum();
        let (ke_before, ke_after, elasticity) = self.compute_energy();
        let paired_count = self.gate_pair_count[0] + self.gate_pair_count[1];
        MomentumState {
            phase: self.phase,
            m1_kg: self.m1_kg,
            m2_kg: self.m2_kg,
            v1: self.v1,
            v1p: self.v1p,
            v2: self.v2,
            v2p: self.v2p,
            signs: self.signs,
            p_before,
            p_after,
            error_pct,
            ke_before,
            ke_after,
            elasticity,
            paired_count,
            log: self.log.clone(),
        }
    }

    // ── 操作 ─────────────────────────────────────────────────────────────

    /// 开始实验，设置质量（单位：克）
    pub fn start(&mut self, m1_g: f64, m2_g: f64) -> MomentumState {
        self.phase = Phase::Running;
        self.m1_kg = m1_g / 1000.0;
        self.m2_kg = m2_g / 1000.0;
        self.v1 = None;
        self.v1p = None;
        self.v2 = None;
        self.v2p = None;
        self.signs = [1, 1, 1, 1];
        self.pending = [(None, None), (None, None)];
        self.gate_pair_count = [0, 0];
        self.log.clear();
        self.add_log(format!(
            "🚀 实验开始: m₁={:.0}g ({:.3}kg), m₂={:.0}g ({:.3}kg)",
            m1_g, self.m1_kg, m2_g, self.m2_kg
        ));
        self.state()
    }

    /// 重置实验
    pub fn reset(&mut self) -> MomentumState {
        self.phase = Phase::Idle;
        self.v1 = None;
        self.v1p = None;
        self.v2 = None;
        self.v2p = None;
        self.signs = [1, 1, 1, 1];
        self.pending = [(None, None), (None, None)];
        self.gate_pair_count = [0, 0];
        self.log.clear();
        self.add_log("🔄 实验已重置".into());
        self.state()
    }

    /// 手动设置某个速度值
    pub fn set_speed(&mut self, which: &str, speed_ms: f64) -> MomentumState {
        if self.phase == Phase::Idle {
            return self.state();
        }
        match SpeedSlot::from_str(which) {
            Some(SpeedSlot::V1) => {
                self.v1 = Some(speed_ms);
                self.add_log(format!("✎ 手动设置 v₁ = {:.3} m/s", speed_ms));
            }
            Some(SpeedSlot::V1P) => {
                self.v1p = Some(speed_ms);
                self.add_log(format!("✎ 手动设置 v₁' = {:.3} m/s", speed_ms));
            }
            Some(SpeedSlot::V2) => {
                self.v2 = Some(speed_ms);
                self.add_log(format!("✎ 手动设置 v₂ = {:.3} m/s", speed_ms));
            }
            Some(SpeedSlot::V2P) => {
                self.v2p = Some(speed_ms);
                self.add_log(format!("✎ 手动设置 v₂' = {:.3} m/s", speed_ms));
            }
            None => {}
        }
        self.state()
    }

    /// 切换某速度的方向符号
    pub fn toggle_sign(&mut self, which: &str) -> MomentumState {
        if let Some(slot) = SpeedSlot::from_str(which) {
            let idx = slot.idx();
            self.signs[idx] = -self.signs[idx];
            let sign_str = if self.signs[idx] > 0 { "+" } else { "−" };
            self.add_log(format!(
                "符号切换: {} → {} ({})",
                slot.label(),
                sign_str,
                if self.signs[idx] > 0 {
                    "正向"
                } else {
                    "反向"
                }
            ));
        }
        self.state()
    }

    /// 处理一个原始 speed 事件。
    /// 返回 `(Option<PairingEvent>, MomentumState)` —
    /// 如果有配对成功则返回配对事件，始终返回完整状态。
    pub fn feed_speed(&mut self, gate_id: u8, speed_ms: f64) -> (Option<PairingEvent>, MomentumState) {
        if self.phase != Phase::Running {
            return (None, self.state());
        }
        if gate_id > 1 || !speed_ms.is_finite() || speed_ms <= 0.0 {
            return (None, self.state());
        }

        let g = gate_id as usize;
        let now = Instant::now();

        // 检查是否有待配对的 speed 且在时间窗口内
        let paired = if let (Some(pending_time), Some(pending_speed)) = self.pending[g] {
            let elapsed = now.checked_duration_since(pending_time).unwrap_or(Duration::ZERO);
            if elapsed <= PAIR_WINDOW && pending_speed > 0.0 {
                // ── 配对成功 ──
                let avg = (pending_speed + speed_ms) / 2.0;
                let count = self.gate_pair_count[g];

                // 按顺序分配槽位: 第 1 对→碰前，第 2 对→碰后
                let which = match (g, count) {
                    (0, 0) => SpeedSlot::V1,
                    (0, 1) => SpeedSlot::V1P,
                    (1, 0) => SpeedSlot::V2,
                    (1, 1) => SpeedSlot::V2P,
                    _ => {
                        // 超出预期对数，忽略
                        self.pending[g] = (None, None);
                        self.add_log(format!(
                            "⚠️ Gate{} 额外配对忽略 (已有 {} 对)",
                            gate_id, count
                        ));
                        return (None, self.state());
                    }
                };

                // 写入对应槽位
                match which {
                    SpeedSlot::V1 => self.v1 = Some(avg),
                    SpeedSlot::V1P => self.v1p = Some(avg),
                    SpeedSlot::V2 => self.v2 = Some(avg),
                    SpeedSlot::V2P => self.v2p = Some(avg),
                }
                self.gate_pair_count[g] += 1;
                self.pending[g] = (None, None);

                self.add_log(format!(
                    "✓ {} = {:.3} m/s  (α: {:.3}, β: {:.3})",
                    which.label(),
                    avg,
                    pending_speed,
                    speed_ms,
                ));

                let event = PairingEvent {
                    gate: gate_id,
                    avg_speed: avg,
                    raw: [pending_speed, speed_ms],
                    which,
                };

                // 检查实验是否完成（所有 4 个速度值均非空，含手动覆盖填写的值）
                if self.v1.is_some() && self.v1p.is_some() && self.v2.is_some() && self.v2p.is_some() {
                    self.phase = Phase::Complete;
                    self.add_log("★ 动量守恒数据采集完成！".into());
                }

                Some(event)
            } else {
                // 超时未配对 → 旧值过期，记录单次并覆盖 pending
                self.add_log(format!(
                    "⏰ Gate{} 配对超时 (间隔 {:.0}ms)，丢弃旧值 {:.3}",
                    gate_id,
                    elapsed.as_millis(),
                    pending_speed,
                ));
                None
            }
        } else {
            None
        };

        // 如果没有配对，将当前值设为待配对
        if paired.is_none() {
            let slider = if gate_id == 0 { "m₁" } else { "m₂" };
            self.add_log(format!(
                "← 收到 {} → Gate{}: {:.3} m/s",
                slider, gate_id, speed_ms
            ));
            self.pending[g] = (Some(now), Some(speed_ms));
        }

        (paired, self.state())
    }

    // ── 内部 ─────────────────────────────────────────────────────────────

    fn add_log(&mut self, text: String) {
        let ts = chrono::Local::now().format("%H:%M:%S").to_string();
        self.log.push(format!("{} {}", ts, text));
        // 超出上限时截断旧条目，防止内存无限增长
        if self.log.len() > MAX_LOG_LINES {
            let excess = self.log.len() - MAX_LOG_LINES;
            self.log.drain(0..excess);
        }
    }

    /// 计算 p_前 = m₁v₁ + m₂v₂, p_后 = m₁v₁' + m₂v₂' 及误差
    fn compute_momentum(&self) -> (Option<f64>, Option<f64>, Option<f64>) {
        let signed = |v: Option<f64>, idx: usize| -> Option<f64> {
            v.and_then(|val| {
                let s = val * (self.signs[idx] as f64);
                if s.is_finite() { Some(s) } else { None }
            })
        };

        let m1v1 = signed(self.v1, 0).map(|v| self.m1_kg * v);
        let m2v2 = signed(self.v2, 2).map(|v| self.m2_kg * v);
        let m1v1p = signed(self.v1p, 1).map(|v| self.m1_kg * v);
        let m2v2p = signed(self.v2p, 3).map(|v| self.m2_kg * v);

        let p_before = match (m1v1, m2v2) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        };
        let p_after = match (m1v1p, m2v2p) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        };

        let error_pct = match (p_before, p_after) {
            (Some(pb), Some(pa)) if pb.abs() > 1e-12 => {
                Some(((pb - pa).abs() / pb.abs()) * 100.0)
            }
            _ => None,
        };

        (p_before, p_after, error_pct)
    }

    /// 计算碰撞前后总动能及弹性系数。
    ///
    /// - KE_before = ½m₁v₁² + ½m₂v₂²
    /// - KE_after  = ½m₁v₁'² + ½m₂v₂'²
    /// - elasticity = KE_after / KE_before（≈1 → 弹性碰撞, <1 → 非弹性）
    fn compute_energy(&self) -> (Option<f64>, Option<f64>, Option<f64>) {
        let signed = |v: Option<f64>, idx: usize| -> Option<f64> {
            v.and_then(|val| {
                let s = val * (self.signs[idx] as f64);
                if s.is_finite() { Some(s) } else { None }
            })
        };

        // KE = 0.5 * m * v^2  （使用 signed 速度，平方后符号无关）
        let ke1 = signed(self.v1, 0).map(|v| 0.5 * self.m1_kg * v * v);
        let ke2 = signed(self.v2, 2).map(|v| 0.5 * self.m2_kg * v * v);
        let ke1p = signed(self.v1p, 1).map(|v| 0.5 * self.m1_kg * v * v);
        let ke2p = signed(self.v2p, 3).map(|v| 0.5 * self.m2_kg * v * v);

        let ke_before = match (ke1, ke2) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        };
        let ke_after = match (ke1p, ke2p) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        };

        let elasticity = match (ke_before, ke_after) {
            (Some(kb), Some(ka)) if kb.abs() > 1e-15 => {
                Some(ka / kb)
            }
            _ => None,
        };

        (ke_before, ke_after, elasticity)
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    /// Feed two events for the same gate rapidly so they form a pair.
    /// The average equals `speed` since both raw values are identical.
    fn feed_pair(exp: &mut MomentumExperiment, gate: u8, speed: f64) {
        let (paired, _) = exp.feed_speed(gate, speed);
        assert!(paired.is_none(), "first event should not pair");
        let (paired, _) = exp.feed_speed(gate, speed);
        assert!(paired.is_some(), "second event should pair");
    }

    // ── 1. Equal mass elastic ────────────────────────────────────────────

    #[test]
    fn test_equal_mass_elastic() {
        let mut exp = MomentumExperiment::new();
        exp.start(50.0, 50.0); // m1 = m2 = 0.050 kg

        // v1 = +1.0 (gate 0, first pair)
        feed_pair(&mut exp, 0, 1.0);
        // v2 magnitude = 1.0, then flip sign to -1
        feed_pair(&mut exp, 1, 1.0);
        exp.toggle_sign("v2");

        // v1p magnitude = 1.0, then flip sign to -1 (bounces back)
        feed_pair(&mut exp, 0, 1.0);
        exp.toggle_sign("v1p");

        // v2p = +1.0 (gate 1, second pair, default sign)
        feed_pair(&mut exp, 1, 1.0);

        let st = exp.state();
        assert_eq!(st.phase, Phase::Complete);

        // p_before = 0.05*(+1.0) + 0.05*(-1.0) = 0
        // p_after  = 0.05*(-1.0) + 0.05*(+1.0) = 0
        let pb = st.p_before.unwrap();
        let pa = st.p_after.unwrap();
        assert!((pb - pa).abs() < 1e-14, "momentum not conserved");
        assert!(pb.abs() < 1e-12, "p_before should be ~0");
    }

    // ── 2. Unequal mass elastic ──────────────────────────────────────────

    #[test]
    fn test_unequal_mass_elastic() {
        let mut exp = MomentumExperiment::new();
        exp.start(100.0, 50.0); // m1 = 0.100, m2 = 0.050

        let m1 = 0.100;
        let m2 = 0.050;
        let v1 = 1.0;
        let v2 = 0.0;
        // 1-D elastic, target initially stationary:
        let v1p = ((m1 - m2) / (m1 + m2)) * v1; // 1/3 ≈ 0.3333
        let v2p = (2.0 * m1 / (m1 + m2)) * v1;  // 4/3 ≈ 1.3333

        exp.set_speed("v1", v1);
        exp.set_speed("v2", v2);
        exp.set_speed("v1p", v1p);
        exp.set_speed("v2p", v2p);

        let st = exp.state();
        let pb = st.p_before.unwrap();
        let pa = st.p_after.unwrap();

        let expected = m1 * v1 + m2 * v2; // 0.1
        assert!((pb - expected).abs() < 1e-14, "p_before wrong");
        assert!((pa - expected).abs() < 1e-14, "p_after wrong");
        assert!((pb - pa).abs() < 1e-14, "momentum not conserved in unequal mass elastic");
    }

    // ── 3. Stationary target ─────────────────────────────────────────────

    #[test]
    fn test_stationary_target() {
        let mut exp = MomentumExperiment::new();
        exp.start(50.0, 50.0); // equal masses

        // Equal-mass elastic: v1 = 2.0, v2 = 0 (stationary target)
        // After collision velocities swap: v1p = 0, v2p = 2.0
        feed_pair(&mut exp, 0, 2.0); // v1 = 2.0
        exp.set_speed("v2", 0.0);
        exp.set_speed("v1p", 0.0);
        exp.set_speed("v2p", 2.0);

        let st = exp.state();
        let pb = st.p_before.unwrap();
        let pa = st.p_after.unwrap();

        assert!((pb - 0.10).abs() < 1e-14, "p_before = 0.05*2 + 0.05*0 = 0.10");
        assert!((pa - 0.10).abs() < 1e-14, "p_after = 0.05*0 + 0.05*2 = 0.10");
        assert!((pb - pa).abs() < 1e-14, "momentum transferred to target");
    }

    // ── 4. Perfectly inelastic ───────────────────────────────────────────

    #[test]
    fn test_perfectly_inelastic() {
        let mut exp = MomentumExperiment::new();
        exp.start(50.0, 50.0); // m1 = m2 = 0.050 kg

        let v1 = 2.0;
        let v2 = 0.0;
        // Objects stick: v_common = (m1*v1 + m2*v2) / (m1+m2) = 1.0
        exp.set_speed("v1", v1);
        exp.set_speed("v2", v2);
        exp.set_speed("v1p", 1.0);
        exp.set_speed("v2p", 1.0);

        let st = exp.state();
        let pb = st.p_before.unwrap();
        let pa = st.p_after.unwrap();

        // (m1+m2) * v_common = 0.10 * 1.0 = 0.10
        assert!((pb - 0.10).abs() < 1e-14, "p_before = 0.05*2 = 0.10");
        assert!((pa - 0.10).abs() < 1e-14, "p_after = (0.05+0.05)*1 = 0.10");
        assert!((pb - pa).abs() < 1e-14, "momentum conserved in inelastic collision");
    }

    // ── 5. Energy conservation for elastic ───────────────────────────────

    #[test]
    fn test_energy_conservation_elastic() {
        let mut exp = MomentumExperiment::new();
        exp.start(50.0, 50.0); // m1 = m2 = 0.050 kg

        // Equal-mass elastic: velocities swap, KE unchanged
        // v1 = 1.0, v2 = -1.0  →  v1p = -1.0, v2p = 1.0
        exp.set_speed("v1", 1.0);
        exp.set_speed("v2", -1.0);
        exp.set_speed("v1p", -1.0);
        exp.set_speed("v2p", 1.0);

        let st = exp.state();
        let m = 0.050;

        // KE = 0.5 * m * (v_signed)^2  (sign doesn't affect KE)
        let ke_before = 0.5 * m * (st.v1.unwrap().powi(2) + st.v2.unwrap().powi(2));
        let ke_after = 0.5 * m * (st.v1p.unwrap().powi(2) + st.v2p.unwrap().powi(2));

        assert!((ke_before - ke_after).abs() < 1e-14, "KE not conserved in elastic collision");
        assert!((ke_before - 0.05).abs() < 1e-14, "KE_before = 0.5*0.05*(1+1) = 0.05");

        // Momentum also conserved
        assert!((st.p_before.unwrap() - st.p_after.unwrap()).abs() < 1e-14);
    }

    // ── 6. Single gate event ─────────────────────────────────────────────

    #[test]
    fn test_single_gate_event() {
        let mut exp = MomentumExperiment::new();
        exp.start(50.0, 50.0);
        assert_eq!(exp.state().phase, Phase::Running);

        // Only one event for gate 0 — no pair should form
        let (paired, st) = exp.feed_speed(0, 1.0);
        assert!(paired.is_none(), "single event should not pair");

        assert_eq!(st.v1, None, "v1 not set with one event");
        assert_eq!(st.v2, None);
        assert_eq!(st.v1p, None);
        assert_eq!(st.v2p, None);
        assert_eq!(st.paired_count, 0);
        assert_eq!(st.phase, Phase::Running, "still collecting");
    }

    // ── 7. Wrong event order ─────────────────────────────────────────────

    #[test]
    fn test_wrong_event_order() {
        let mut exp = MomentumExperiment::new();
        exp.start(50.0, 50.0);

        // Gate 1 fires before gate 0
        exp.feed_speed(1, 2.0); // pending for gate 1
        exp.feed_speed(0, 1.0); // pending for gate 0

        // Complete gate 1 first
        let (paired, _) = exp.feed_speed(1, 2.0);
        assert!(paired.is_some(), "gate 1 should pair");

        // Then gate 0
        let (paired, st) = exp.feed_speed(0, 1.0);
        assert!(paired.is_some(), "gate 0 should pair");

        assert_eq!(st.v2, Some(2.0), "v2 from gate 1 pair");
        assert_eq!(st.v1, Some(1.0), "v1 from gate 0 pair");

        // p_before = 0.05*1 + 0.05*2 = 0.15
        assert!((st.p_before.unwrap() - 0.15).abs() < 1e-14);
    }

    // ── 8. Direction flag ─────────────────────────────────────────────────

    #[test]
    fn test_direction_flag() {
        let mut exp = MomentumExperiment::new();
        exp.start(50.0, 50.0);

        // All speeds positive, all default signs = +1
        exp.set_speed("v1", 1.0);
        exp.set_speed("v2", 1.0);
        exp.set_speed("v1p", 1.0);
        exp.set_speed("v2p", 1.0);

        let st = exp.state();
        assert_eq!(st.signs, [1, 1, 1, 1]);
        assert!((st.p_before.unwrap() - 0.10).abs() < 1e-14);
        assert!((st.p_after.unwrap() - 0.10).abs() < 1e-14);

        // Toggle v2 direction
        exp.toggle_sign("v2");
        let st = exp.state();
        assert_eq!(st.signs[2], -1);
        assert!(st.p_before.unwrap().abs() < 1e-14, "v2 reversed => p_before = 0");

        // Toggle v1 direction too
        exp.toggle_sign("v1");
        let st = exp.state();
        assert_eq!(st.signs[0], -1);
        let expected = -0.10;
        assert!((st.p_before.unwrap() - expected).abs() < 1e-14, "both reversed => p_before = -0.10");
    }

    // ── 9. Timeout ───────────────────────────────────────────────────────

    #[test]
    fn test_timeout() {
        let mut exp = MomentumExperiment::new();
        exp.start(50.0, 50.0);

        // First event: sets pending for gate 0
        let (paired, _) = exp.feed_speed(0, 1.0);
        assert!(paired.is_none());

        // Wait longer than the 500 ms PAIR_WINDOW
        thread::sleep(Duration::from_millis(600));

        // Second event: should detect timeout, discard the old pending,
        // and establish a new pending with the new speed.
        let (paired, st) = exp.feed_speed(0, 2.0);
        assert!(paired.is_none(), "timeout should not pair");
        assert!(st.v1.is_none(), "no pair formed yet");

        // Now feed another event immediately — should pair with the new pending
        let (paired, st) = exp.feed_speed(0, 2.0);
        assert!(paired.is_some(), "immediate follow-up should pair");
        // avg of 2.0 + 2.0 = 2.0
        assert!((st.v1.unwrap() - 2.0).abs() < 1e-14, "v1 = avg(2.0, 2.0) = 2.0");
    }

    // ── 10. Zero mass ────────────────────────────────────────────────────

    #[test]
    fn test_zero_mass() {
        let mut exp = MomentumExperiment::new();

        // m1 = 0 g, m2 = 50 g
        exp.start(0.0, 50.0);
        assert_eq!(exp.m1_kg, 0.0);
        assert_eq!(exp.m2_kg, 0.050);

        exp.set_speed("v1", 2.0);
        exp.set_speed("v2", 1.0);
        exp.set_speed("v1p", 1.0);
        exp.set_speed("v2p", -1.0);

        let st = exp.state();

        // p_before = 0*2 + 0.05*1 = 0.05
        assert!((st.p_before.unwrap() - 0.05).abs() < 1e-14);
        // p_after = 0*1 + 0.05*(-1) = -0.05
        assert!((st.p_after.unwrap() + 0.05).abs() < 1e-14);
        // error = |0.05 - (-0.05)| / |0.05| * 100 = 200%
        assert!((st.error_pct.unwrap() - 200.0).abs() < 1e-10);

        // Also check m2 = 0
        let mut exp2 = MomentumExperiment::new();
        exp2.start(50.0, 0.0);
        assert_eq!(exp2.m2_kg, 0.0);
        exp2.set_speed("v1", 2.0);
        exp2.set_speed("v2", 1.0);
        exp2.set_speed("v1p", 1.0);
        exp2.set_speed("v2p", 2.0);
        let st2 = exp2.state();
        assert!(st2.p_before.unwrap().is_finite());
        assert!(st2.p_after.unwrap().is_finite());
    }

    // ── 11. Negative mass ────────────────────────────────────────────────

    #[test]
    fn test_negative_mass() {
        let mut exp = MomentumExperiment::new();

        // m1 = -50 g (physically meaningless, but must not crash)
        exp.start(-50.0, 50.0);
        assert_eq!(exp.m1_kg, -0.050);

        exp.set_speed("v1", 1.0);
        exp.set_speed("v2", 1.0);
        exp.set_speed("v1p", 1.0);
        exp.set_speed("v2p", 1.0);

        let st = exp.state();
        // p_before = (-0.05)*1.0 + 0.05*1.0 = 0.0
        assert!(st.p_before.unwrap().abs() < 1e-14, "negative mass cancels");
        assert!(st.p_after.unwrap().abs() < 1e-14);
        assert!(st.p_before.unwrap().is_finite());
        assert!(st.p_after.unwrap().is_finite());
        assert!(st.error_pct.is_none(), "zero total momentum => no error_pct");

        // Both masses negative
        let mut exp2 = MomentumExperiment::new();
        exp2.start(-30.0, -50.0);
        exp2.set_speed("v1", 2.0);
        exp2.set_speed("v2", 1.0);
        exp2.set_speed("v1p", 1.5);
        exp2.set_speed("v2p", 0.5);
        let st2 = exp2.state();
        assert!(st2.p_before.unwrap().is_finite());
        assert!(st2.p_after.unwrap().is_finite());
    }

    // ── 12. Extreme velocity ─────────────────────────────────────────────

    #[test]
    fn test_extreme_velocity() {
        // Using set_speed
        let mut exp = MomentumExperiment::new();
        exp.start(50.0, 50.0);

        exp.set_speed("v1", 10.0);
        exp.set_speed("v2", -10.0);
        exp.set_speed("v1p", -10.0);
        exp.set_speed("v2p", 10.0);

        let st = exp.state();
        // p_before = 0.05*10 + 0.05*(-10) = 0
        assert!(st.p_before.unwrap().abs() < 1e-12);
        assert!(st.p_after.unwrap().abs() < 1e-12);
        assert!(st.p_before.unwrap().is_finite());
        assert!(st.p_after.unwrap().is_finite());

        // Using feed_speed
        let mut exp2 = MomentumExperiment::new();
        exp2.start(50.0, 50.0);
        feed_pair(&mut exp2, 0, 10.0);
        feed_pair(&mut exp2, 1, 10.0);
        feed_pair(&mut exp2, 0, 10.0);
        feed_pair(&mut exp2, 1, 10.0);

        let st2 = exp2.state();
        assert_eq!(st2.phase, Phase::Complete);
        assert!(st2.p_before.unwrap().is_finite(), "p_before finite for 10 m/s");
        assert!(st2.p_after.unwrap().is_finite(), "p_after finite for 10 m/s");
    }

    // ── 13. State machine transitions ────────────────────────────────────

    #[test]
    fn test_state_machine_transitions() {
        let mut exp = MomentumExperiment::new();

        // Start in Idle
        assert_eq!(exp.state().phase, Phase::Idle);

        // feed_speed in Idle is a no-op
        let (paired, st) = exp.feed_speed(0, 1.0);
        assert!(paired.is_none());
        assert_eq!(st.phase, Phase::Idle);

        // Idle → Running
        exp.start(50.0, 50.0);
        assert_eq!(exp.state().phase, Phase::Running);

        // Running → still Running while collecting
        feed_pair(&mut exp, 0, 1.0); // v1
        feed_pair(&mut exp, 1, 2.0); // v2
        feed_pair(&mut exp, 0, 3.0); // v1p
        assert_eq!(exp.state().phase, Phase::Running, "v2p still missing");

        // Running → Complete when all 4 slots filled
        feed_pair(&mut exp, 1, 4.0); // v2p
        let st = exp.state();
        assert_eq!(st.phase, Phase::Complete, "all 4 slots filled");
        assert_eq!(st.paired_count, 4);
        assert_eq!(st.v1, Some(1.0));
        assert_eq!(st.v2, Some(2.0));
        assert_eq!(st.v1p, Some(3.0));
        assert_eq!(st.v2p, Some(4.0));

        // feed_speed in Complete is a no-op
        let (paired, st) = exp.feed_speed(0, 99.0);
        assert!(paired.is_none(), "no pairing after Complete");
        assert_eq!(st.phase, Phase::Complete);
        assert_eq!(st.v1, Some(1.0), "value unchanged");

        // Complete → Idle (reset)
        exp.reset();
        let st = exp.state();
        assert_eq!(st.phase, Phase::Idle);
        assert_eq!(st.v1, None);
        assert_eq!(st.paired_count, 0);

        // Idle → Running again (second run)
        exp.start(100.0, 50.0);
        assert_eq!(exp.state().phase, Phase::Running);
        assert!((exp.state().m1_kg - 0.100).abs() < 1e-14);
    }

    // ── 14. Inelastic collision: momentum vs energy ──────────────────────

    #[test]
    fn test_inelastic_collision() {
        let mut exp = MomentumExperiment::new();
        exp.start(50.0, 50.0); // m1 = m2 = 0.050 kg

        // Inelastic: objects stick → common final velocity = 1.0
        let v1 = 2.0;
        let v2 = 0.0;
        exp.set_speed("v1", v1);
        exp.set_speed("v2", v2);
        exp.set_speed("v1p", 1.0);
        exp.set_speed("v2p", 1.0);

        let st = exp.state();
        let m = 0.050;

        // Momentum is conserved
        let expected_p = m * v1 + m * v2; // 0.10
        assert!((st.p_before.unwrap() - expected_p).abs() < 1e-14);
        assert!((st.p_after.unwrap() - expected_p).abs() < 1e-14);
        assert!((st.p_before.unwrap() - st.p_after.unwrap()).abs() < 1e-14,
                "momentum conserved in inelastic collision");

        // Kinetic energy is NOT conserved (distinguishes inelastic from elastic)
        // KE_before = 0.5 * m * (v1^2 + v2^2) = 0.5 * 0.05 * (4 + 0) = 0.10
        // KE_after  = 0.5 * m * (1^2 + 1^2)   = 0.5 * 0.05 * (1 + 1) = 0.05
        let ke_before = 0.5 * m * (st.v1.unwrap().powi(2) + st.v2.unwrap().powi(2));
        let ke_after = 0.5 * m * (st.v1p.unwrap().powi(2) + st.v2p.unwrap().powi(2));
        assert!(ke_before > ke_after, "KE decreases in inelastic collision");
        assert!((ke_before - 2.0 * ke_after).abs() < 1e-14, "KE halved for equal-mass stick");

        // Error percentage is reported and finite
        assert!(st.error_pct.is_some());
        assert!(st.error_pct.unwrap().is_finite());
    }

    // ─── C2: KE computation exposed in state ───────────────────────────

    #[test]
    fn test_ke_elastic_conserved() {
        let mut exp = MomentumExperiment::new();
        exp.start(50.0, 50.0);
        exp.set_speed("v1", 1.0);
        exp.set_speed("v2", -1.0);
        exp.set_speed("v1p", -1.0);
        exp.set_speed("v2p", 1.0);

        let st = exp.state();
        assert!(st.ke_before.is_some(), "ke_before should be computed");
        assert!(st.ke_after.is_some(), "ke_after should be computed");
        assert!(st.elasticity.is_some(), "elasticity should be computed");

        // KE_before = 0.5*0.05*(1^2 + (-1)^2) = 0.05
        assert!((st.ke_before.unwrap() - 0.05).abs() < 1e-14);
        // KE_after = 0.5*0.05*((-1)^2 + 1^2) = 0.05
        assert!((st.ke_after.unwrap() - 0.05).abs() < 1e-14);
        // elasticity = 1.0 (perfectly elastic)
        assert!((st.elasticity.unwrap() - 1.0).abs() < 1e-14);
    }

    #[test]
    fn test_ke_inelastic_halved() {
        let mut exp = MomentumExperiment::new();
        exp.start(50.0, 50.0);
        exp.set_speed("v1", 2.0);
        exp.set_speed("v2", 0.0);
        exp.set_speed("v1p", 1.0);
        exp.set_speed("v2p", 1.0);

        let st = exp.state();

        // KE_before = 0.5*0.05*(4 + 0) = 0.10
        assert!((st.ke_before.unwrap() - 0.10).abs() < 1e-14);
        // KE_after = 0.5*0.05*(1 + 1) = 0.05
        assert!((st.ke_after.unwrap() - 0.05).abs() < 1e-14);
        // elasticity = 0.50 (50% KE retained)
        assert!((st.elasticity.unwrap() - 0.50).abs() < 1e-14);
    }

    #[test]
    fn test_ke_none_when_velocities_missing() {
        let exp = MomentumExperiment::new();
        let st = exp.state();
        assert!(st.ke_before.is_none(), "no velocities → ke_before None");
        assert!(st.ke_after.is_none(), "no velocities → ke_after None");
        assert!(st.elasticity.is_none(), "no velocities → elasticity None");
    }

    #[test]
    fn test_ke_unequal_mass() {
        let mut exp = MomentumExperiment::new();
        exp.start(100.0, 50.0); // m1=0.100, m2=0.050
        exp.set_speed("v1", 2.0);
        exp.set_speed("v2", 1.0);
        exp.set_speed("v1p", 1.0);
        exp.set_speed("v2p", 2.0);

        let st = exp.state();
        let m1 = 0.100;
        let m2 = 0.050;

        // KE_before = 0.5*m1*4 + 0.5*m2*1 = 0.2 + 0.025 = 0.225
        let expected_ke_before = 0.5 * m1 * 4.0 + 0.5 * m2 * 1.0;
        assert!((st.ke_before.unwrap() - expected_ke_before).abs() < 1e-14);

        // KE_after = 0.5*m1*1 + 0.5*m2*4 = 0.05 + 0.1 = 0.15
        let expected_ke_after = 0.5 * m1 * 1.0 + 0.5 * m2 * 4.0;
        assert!((st.ke_after.unwrap() - expected_ke_after).abs() < 1e-14);

        // elasticity = 0.15 / 0.225 = 2/3 ≈ 0.6667
        assert!((st.elasticity.unwrap() - 2.0 / 3.0).abs() < 1e-14);
    }

    #[test]
    fn test_ke_with_sign_flip() {
        let mut exp = MomentumExperiment::new();
        exp.start(50.0, 50.0);
        exp.set_speed("v1", 1.0);
        exp.set_speed("v2", 1.0);
        exp.set_speed("v1p", -1.0);
        exp.set_speed("v2p", -1.0);

        let st = exp.state();
        // KE is unaffected by sign (v^2). Both KE should be 0.025+0.025=0.05
        assert!((st.ke_before.unwrap() - 0.05).abs() < 1e-14);
        assert!((st.ke_after.unwrap() - 0.05).abs() < 1e-14);
        assert!((st.elasticity.unwrap() - 1.0).abs() < 1e-14);
    }
}
