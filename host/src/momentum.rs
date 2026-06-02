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

#[derive(Clone, Copy, PartialEq, Eq)]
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
}
