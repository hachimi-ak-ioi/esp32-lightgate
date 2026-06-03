//! 爆炸分离实验状态机 (explosion / string-cut experiment).
//!
//! 两滑块初始静止（p=0），中间有压缩弹簧，细线拉紧连接。
//! 剪线后弹簧释放，两车反向弹开，各通过一个光电门。
//!
//! 每个滑块有 2 个遮光条 → 一次通过产生两次遮断事件。
//! 本模块将同一滑块连续两次 speed 事件配对取平均，作为一次有效速度。
//!
//! Gate0 → 滑块 m₁ (v₁)
//! Gate1 → 滑块 m₂ (v₂)
//! 动量守恒验证: m₁v₁ + m₂v₂ ≈ 0

use std::time::{Duration, Instant};

/// 同一门连续两次遮光视为同一滑块通过的最大时间间隔
const PAIR_WINDOW: Duration = Duration::from_millis(500);
/// 事件日志最大行数
const MAX_LOG_LINES: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Idle,
    Running,
    Complete,
}

#[derive(Clone)]
pub struct ExplosionState {
    pub phase: Phase,
    pub m1_kg: f64,
    pub m2_kg: f64,
    pub v1: Option<f64>,
    pub v2: Option<f64>,
    /// [v1, v2] 的方向符号 (±1)
    pub signs: [i8; 2],
    /// 总动量 m₁v₁ + m₂v₂（期望 ≈ 0）
    pub p_total: Option<f64>,
    /// 总动能 (J) = ½m₁v₁² + ½m₂v₂²
    pub ke_total: Option<f64>,
    pub ke_m1: Option<f64>,
    pub ke_m2: Option<f64>,
    /// 速度大小比 = |v₁| / |v₂|
    pub velocity_ratio: Option<f64>,
    /// 质量比 = m₂ / m₁（期望的速度比）
    pub mass_ratio: Option<f64>,
    /// 速度比与质量比的相对偏差 = |velocity_ratio - mass_ratio| / mass_ratio * 100%
    pub ratio_error_pct: Option<f64>,
    pub paired_count: u8,
    pub log: Vec<String>,
}

impl ExplosionState {
    pub fn to_json_value(&self) -> serde_json::Value {
        let phase_str = match self.phase {
            Phase::Idle => "idle",
            Phase::Running => "running",
            Phase::Complete => "complete",
        };
        let sanitize = |v: Option<f64>| -> Option<f64> {
            v.filter(|x| x.is_finite())
        };
        serde_json::json!({
            "type": "explosion_state",
            "phase": phase_str,
            "m1_kg": self.m1_kg,
            "m2_kg": self.m2_kg,
            "v1": sanitize(self.v1),
            "v2": sanitize(self.v2),
            "signs": self.signs,
            "p_total": sanitize(self.p_total),
            "ke_total": sanitize(self.ke_total),
            "ke_m1": sanitize(self.ke_m1),
            "ke_m2": sanitize(self.ke_m2),
            "velocity_ratio": sanitize(self.velocity_ratio),
            "mass_ratio": sanitize(self.mass_ratio),
            "ratio_error_pct": sanitize(self.ratio_error_pct),
            "paired_count": self.paired_count,
            "log": self.log,
        })
    }
}

pub struct ExplosionExperiment {
    phase: Phase,
    m1_kg: f64,
    m2_kg: f64,
    v1: Option<f64>,
    v2: Option<f64>,
    signs: [i8; 2],
    /// 每门的待配对缓冲: (时间戳, 速度 m/s)
    pending: [(Option<Instant>, Option<f64>); 2],
    /// 每门已完成的配对次数 — 最多 1 对 / 门
    gate_pair_count: [u8; 2],
    log: Vec<String>,
}

impl ExplosionExperiment {
    pub fn new() -> Self {
        Self {
            phase: Phase::Idle,
            m1_kg: 0.150,
            m2_kg: 0.150,
            v1: None,
            v2: None,
            signs: [1, 1],
            pending: [(None, None), (None, None)],
            gate_pair_count: [0, 0],
            log: Vec::new(),
        }
    }

    pub fn state(&self) -> ExplosionState {
        let (p_total, ke_total, ke_m1, ke_m2, velocity_ratio, mass_ratio, ratio_error_pct) =
            self.compute();
        let paired_count = self.gate_pair_count[0] + self.gate_pair_count[1];
        ExplosionState {
            phase: self.phase,
            m1_kg: self.m1_kg,
            m2_kg: self.m2_kg,
            v1: self.v1,
            v2: self.v2,
            signs: self.signs,
            p_total,
            ke_total,
            ke_m1,
            ke_m2,
            velocity_ratio,
            mass_ratio,
            ratio_error_pct,
            paired_count,
            log: self.log.clone(),
        }
    }

    /// 开始实验，质量单位为克
    pub fn start(&mut self, m1_g: f64, m2_g: f64) -> ExplosionState {
        self.phase = Phase::Running;
        self.m1_kg = m1_g / 1000.0;
        self.m2_kg = m2_g / 1000.0;
        self.v1 = None;
        self.v2 = None;
        self.signs = [1, 1];
        self.pending = [(None, None), (None, None)];
        self.gate_pair_count = [0, 0];
        self.log.clear();
        self.add_log(format!(
            "实验开始: m₁={:.0}g ({:.3}kg), m₂={:.0}g ({:.3}kg)",
            m1_g, self.m1_kg, m2_g, self.m2_kg
        ));
        self.state()
    }

    /// 重置实验
    pub fn reset(&mut self) -> ExplosionState {
        self.phase = Phase::Idle;
        self.v1 = None;
        self.v2 = None;
        self.signs = [1, 1];
        self.pending = [(None, None), (None, None)];
        self.gate_pair_count = [0, 0];
        self.log.clear();
        self.add_log("实验已重置".into());
        self.state()
    }

    /// 手动设置某个速度值
    pub fn set_speed(&mut self, which: &str, speed_ms: f64) -> ExplosionState {
        if self.phase == Phase::Idle {
            return self.state();
        }
        match which {
            "v1" => {
                self.v1 = Some(speed_ms);
                self.add_log(format!("手动设置 v₁ = {:.3} m/s", speed_ms));
            }
            "v2" => {
                self.v2 = Some(speed_ms);
                self.add_log(format!("手动设置 v₂ = {:.3} m/s", speed_ms));
            }
            _ => {}
        }
        self.state()
    }

    /// 切换某速度的方向符号
    pub fn toggle_sign(&mut self, which: &str) -> ExplosionState {
        let idx = match which {
            "v1" => 0,
            "v2" => 1,
            _ => return self.state(),
        };
        self.signs[idx] = -self.signs[idx];
        let sign_str = if self.signs[idx] > 0 { "+" } else { "−" };
        let label = if idx == 0 { "v₁" } else { "v₂" };
        self.add_log(format!(
            "符号切换: {} → {} ({})",
            label,
            sign_str,
            if self.signs[idx] > 0 { "正向" } else { "反向" }
        ));
        self.state()
    }

    /// 处理一个原始 speed 事件。
    /// 配对逻辑与动量实验相同：两遮光条在 500ms 内到达则配对取平均。
    /// 每门最多 1 对。
    pub fn feed_speed(&mut self, gate_id: u8, speed_ms: f64) -> (bool, ExplosionState) {
        if self.phase != Phase::Running {
            return (false, self.state());
        }
        if gate_id > 1 || !speed_ms.is_finite() || speed_ms <= 0.0 {
            return (false, self.state());
        }

        let g = gate_id as usize;
        let now = Instant::now();

        let paired = if let (Some(pending_time), Some(pending_speed)) = self.pending[g] {
            let elapsed = now
                .checked_duration_since(pending_time)
                .unwrap_or(Duration::ZERO);
            if elapsed <= PAIR_WINDOW && pending_speed > 0.0 {
                let avg = (pending_speed + speed_ms) / 2.0;

                if self.gate_pair_count[g] >= 1 {
                    self.pending[g] = (None, None);
                    self.add_log(format!("Gate{} 额外配对忽略", gate_id));
                    return (false, self.state());
                }

                match g {
                    0 => self.v1 = Some(avg),
                    1 => self.v2 = Some(avg),
                    _ => unreachable!(),
                }
                self.gate_pair_count[g] += 1;
                self.pending[g] = (None, None);

                let label = if g == 0 { "v₁" } else { "v₂" };
                self.add_log(format!(
                    "{} = {:.3} m/s  (α: {:.3}, β: {:.3})",
                    label, avg, pending_speed, speed_ms,
                ));

                if self.v1.is_some() && self.v2.is_some() {
                    self.phase = Phase::Complete;
                    self.add_log("爆炸分离数据采集完成！".into());
                }

                true
            } else {
                self.add_log(format!(
                    "Gate{} 配对超时 (间隔 {:.0}ms)，丢弃旧值 {:.3}",
                    gate_id,
                    elapsed.as_millis(),
                    pending_speed,
                ));
                false
            }
        } else {
            false
        };

        if !paired {
            let slider = if gate_id == 0 { "m₁" } else { "m₂" };
            self.add_log(format!(
                "← 收到 {} → Gate{}: {:.3} m/s",
                slider, gate_id, speed_ms
            ));
            self.pending[g] = (Some(now), Some(speed_ms));
        }

        (paired, self.state())
    }

    // ── 内部 ─────────────────────────────────────────────────────────

    fn add_log(&mut self, text: String) {
        let ts = chrono::Local::now().format("%H:%M:%S").to_string();
        self.log.push(format!("{} {}", ts, text));
        if self.log.len() > MAX_LOG_LINES {
            let excess = self.log.len() - MAX_LOG_LINES;
            self.log.drain(0..excess);
        }
    }

    /// 计算所有物理量：
    /// - p_total = m₁v₁ + m₂v₂ (期望 ≈ 0)
    /// - ke_total, ke_m1, ke_m2
    /// - velocity_ratio = |v₁| / |v₂|
    /// - mass_ratio = m₂ / m₁
    /// - ratio_error_pct
    fn compute(
        &self,
    ) -> (
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
    ) {
        let signed = |v: Option<f64>, idx: usize| -> Option<f64> {
            v.and_then(|val| {
                let s = val * (self.signs[idx] as f64);
                if s.is_finite() { Some(s) } else { None }
            })
        };

        let sv1 = signed(self.v1, 0);
        let sv2 = signed(self.v2, 1);

        let p1 = sv1.map(|v| self.m1_kg * v);
        let p2 = sv2.map(|v| self.m2_kg * v);
        let p_total = match (p1, p2) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        };

        let ke1 = sv1.map(|v| 0.5 * self.m1_kg * v * v);
        let ke2 = sv2.map(|v| 0.5 * self.m2_kg * v * v);
        let ke_m1 = ke1;
        let ke_m2 = ke2;
        let ke_total = match (ke1, ke2) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        };

        let velocity_ratio = match (self.v1, self.v2) {
            (Some(a), Some(b)) if b.abs() > 1e-15 => Some(a.abs() / b.abs()),
            _ => None,
        };

        let mass_ratio = if self.m1_kg.abs() > 1e-15 {
            Some(self.m2_kg / self.m1_kg)
        } else {
            None
        };

        let ratio_error_pct = match (velocity_ratio, mass_ratio) {
            (Some(vr), Some(mr)) if mr.abs() > 1e-15 => {
                Some(((vr - mr).abs() / mr.abs()) * 100.0)
            }
            _ => None,
        };

        (
            p_total,
            ke_total,
            ke_m1,
            ke_m2,
            velocity_ratio,
            mass_ratio,
            ratio_error_pct,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    fn feed_pair(exp: &mut ExplosionExperiment, gate: u8, speed: f64) {
        let (paired, _) = exp.feed_speed(gate, speed);
        assert!(!paired, "first event should not pair");
        let (paired, _) = exp.feed_speed(gate, speed);
        assert!(paired, "second event should pair");
    }

    #[test]
    fn test_equal_mass_zero_momentum() {
        let mut exp = ExplosionExperiment::new();
        exp.start(50.0, 50.0);

        feed_pair(&mut exp, 0, 1.0); // m1 speed = 1.0, direction +
        feed_pair(&mut exp, 1, 1.0); // m2 speed = 1.0, default direction +
        exp.toggle_sign("v2");       // flip m2 to -1.0

        let st = exp.state();
        assert_eq!(st.phase, Phase::Complete);

        // p_total = 0.05*1.0 + 0.05*(-1.0) = 0
        assert!(st.p_total.unwrap().abs() < 1e-14);

        // velocity_ratio = |1.0| / |1.0| = 1.0
        assert!((st.velocity_ratio.unwrap() - 1.0).abs() < 1e-14);
        // mass_ratio = 0.05 / 0.05 = 1.0
        assert!((st.mass_ratio.unwrap() - 1.0).abs() < 1e-14);
        // ratio_error = 0
        assert!(st.ratio_error_pct.unwrap() < 1e-14);
    }

    #[test]
    fn test_unequal_mass() {
        let mut exp = ExplosionExperiment::new();
        exp.start(100.0, 50.0); // m1=0.100, m2=0.050

        // For zero total momentum: m1*v1 = -m2*v2
        // v1/v2 = -m2/m1 = -0.5
        // If v1 = 1.0, then v2 = -2.0
        feed_pair(&mut exp, 0, 1.0);
        feed_pair(&mut exp, 1, 2.0);
        exp.toggle_sign("v2");

        let st = exp.state();
        assert_eq!(st.phase, Phase::Complete);

        // p_total = 0.1*1.0 + 0.05*(-2.0) = 0.1 - 0.1 = 0
        assert!(st.p_total.unwrap().abs() < 1e-14);

        // velocity_ratio = |1.0|/|2.0| = 0.5
        assert!((st.velocity_ratio.unwrap() - 0.5).abs() < 1e-14);
        // mass_ratio = 0.05 / 0.1 = 0.5
        assert!((st.mass_ratio.unwrap() - 0.5).abs() < 1e-14);
        assert!(st.ratio_error_pct.unwrap() < 1e-14);
    }

    #[test]
    fn test_ke_distribution() {
        let mut exp = ExplosionExperiment::new();
        exp.start(100.0, 50.0); // m1=0.100, m2=0.050

        feed_pair(&mut exp, 0, 1.0);
        feed_pair(&mut exp, 1, 2.0);
        exp.toggle_sign("v2");

        let st = exp.state();

        // ke_m1 = 0.5 * 0.1 * 1^2 = 0.05
        assert!((st.ke_m1.unwrap() - 0.05).abs() < 1e-14);
        // ke_m2 = 0.5 * 0.05 * 4 = 0.10
        assert!((st.ke_m2.unwrap() - 0.10).abs() < 1e-14);
        // ke_total = 0.15
        assert!((st.ke_total.unwrap() - 0.15).abs() < 1e-14);
        // Lighter object gets more KE
        assert!(st.ke_m2.unwrap() > st.ke_m1.unwrap());
    }

    #[test]
    fn test_state_machine_transitions() {
        let mut exp = ExplosionExperiment::new();

        assert_eq!(exp.state().phase, Phase::Idle);

        // feed_speed in Idle is a no-op
        let (paired, st) = exp.feed_speed(0, 1.0);
        assert!(!paired);
        assert_eq!(st.phase, Phase::Idle);

        // Idle → Running
        exp.start(50.0, 50.0);
        assert_eq!(exp.state().phase, Phase::Running);
        assert_eq!(exp.state().paired_count, 0);

        // First pair → v1
        feed_pair(&mut exp, 0, 1.0);
        assert_eq!(exp.state().phase, Phase::Running);
        assert_eq!(exp.state().paired_count, 1);

        // Second pair → v2
        feed_pair(&mut exp, 1, 2.0);
        let st = exp.state();
        assert_eq!(st.phase, Phase::Complete);
        assert_eq!(st.paired_count, 2);
        assert_eq!(st.v1, Some(1.0));
        assert_eq!(st.v2, Some(2.0));

        // feed_speed in Complete is a no-op
        let (paired, st) = exp.feed_speed(0, 99.0);
        assert!(!paired);
        assert_eq!(st.phase, Phase::Complete);
        assert_eq!(st.v1, Some(1.0), "value unchanged");

        // Complete → Idle (reset)
        exp.reset();
        let st = exp.state();
        assert_eq!(st.phase, Phase::Idle);
        assert_eq!(st.v1, None);
        assert_eq!(st.paired_count, 0);

        // Idle → Running again
        exp.start(100.0, 200.0);
        assert_eq!(exp.state().phase, Phase::Running);
    }

    #[test]
    fn test_timeout() {
        let mut exp = ExplosionExperiment::new();
        exp.start(50.0, 50.0);

        let (paired, _) = exp.feed_speed(0, 1.0);
        assert!(!paired);

        thread::sleep(Duration::from_millis(600));

        let (paired, st) = exp.feed_speed(0, 2.0);
        assert!(!paired, "timeout should not pair");
        assert!(st.v1.is_none());

        let (paired, st) = exp.feed_speed(0, 2.0);
        assert!(paired);
        assert!((st.v1.unwrap() - 2.0).abs() < 1e-14);
    }

    #[test]
    fn test_sign_toggle() {
        let mut exp = ExplosionExperiment::new();
        exp.start(50.0, 50.0);

        feed_pair(&mut exp, 0, 1.0);
        feed_pair(&mut exp, 1, 1.0);

        // Both default sign +1: p_total = 0.05*1 + 0.05*1 = 0.10
        let st = exp.state();
        assert!((st.p_total.unwrap() - 0.10).abs() < 1e-14);
        assert_eq!(st.signs, [1, 1]);

        // Flip v1
        exp.toggle_sign("v1");
        let st = exp.state();
        assert_eq!(st.signs[0], -1);
        // p_total = 0.05*(-1) + 0.05*1 = 0
        assert!(st.p_total.unwrap().abs() < 1e-14);

        // Flip v2 too
        exp.toggle_sign("v2");
        let st = exp.state();
        assert_eq!(st.signs, [-1, -1]);
        // p_total = 0.05*(-1) + 0.05*(-1) = -0.10
        assert!((st.p_total.unwrap() + 0.10).abs() < 1e-14);
    }

    #[test]
    fn test_manual_set_speed() {
        let mut exp = ExplosionExperiment::new();
        exp.start(50.0, 50.0);

        exp.set_speed("v1", 2.0);
        exp.set_speed("v2", 0.5);

        let st = exp.state();
        // Not Complete because set_speed doesn't auto-complete
        // Actually, we should check — feed_speed is the path that checks completion.
        // After manual set, both are Some but phase stays Running.
        assert_eq!(st.phase, Phase::Running);
        assert_eq!(st.v1, Some(2.0));
        assert_eq!(st.v2, Some(0.5));
    }

    #[test]
    fn test_extra_pair_ignored() {
        let mut exp = ExplosionExperiment::new();
        exp.start(50.0, 50.0);

        // First pair for gate 0 → v1
        feed_pair(&mut exp, 0, 1.0);
        assert_eq!(exp.state().v1, Some(1.0));

        // Second pair for gate 0 → should be ignored (extra)
        let (paired, _) = exp.feed_speed(0, 2.0);
        assert!(!paired, "first event of extra pair starts pending");
        let (paired, st) = exp.feed_speed(0, 2.0);
        assert!(!paired, "extra pair should be ignored");
        assert_eq!(st.v1, Some(1.0), "v1 unchanged");
    }
}
