//! 完全非弹性碰撞实验状态机 (perfectly inelastic collision).
//!
//! 滑块 A 通过 Gate 0 后撞击静止在轨道中间的滑块 B，二者粘合在一起
//! 通过 Gate 1。A 和 B 的遮光条各产生一个配对，自带冗余验证。
//!
//! Gate 0 → 滑块 A 碰前 (v₁)，1 对
//! Gate 1 → 粘合体 A+B (v_after_a, v_after_b)，2 对
//! 动量守恒验证: m₁v₁ ≈ (m₁+m₂)v_after

use std::time::{Duration, Instant};

const PAIR_WINDOW: Duration = Duration::from_millis(500);
const MAX_LOG_LINES: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Idle,
    Running,
    Complete,
}

#[derive(Clone)]
pub struct InelasticState {
    pub phase: Phase,
    pub m1_kg: f64,
    pub m2_kg: f64,
    pub v1: Option<f64>,
    /// Gate 1 第 1 对 — 来自 A 遮光条
    pub v_after_a: Option<f64>,
    /// Gate 1 第 2 对 — 来自 B 遮光条
    pub v_after_b: Option<f64>,
    pub signs: [i8; 3],
    pub p_before: Option<f64>,
    pub p_after: Option<f64>,
    pub error_pct: Option<f64>,
    pub ke_before: Option<f64>,
    pub ke_after: Option<f64>,
    pub ke_loss_pct: Option<f64>,
    /// |v_after_a - v_after_b| / avg * 100%
    pub consistency_pct: Option<f64>,
    pub paired_count: u8,
    pub log: Vec<String>,
}

impl InelasticState {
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
            "type": "inelastic_state",
            "phase": phase_str,
            "m1_kg": self.m1_kg,
            "m2_kg": self.m2_kg,
            "v1": sanitize(self.v1),
            "v_after_a": sanitize(self.v_after_a),
            "v_after_b": sanitize(self.v_after_b),
            "signs": self.signs,
            "p_before": sanitize(self.p_before),
            "p_after": sanitize(self.p_after),
            "error_pct": sanitize(self.error_pct),
            "ke_before": sanitize(self.ke_before),
            "ke_after": sanitize(self.ke_after),
            "ke_loss_pct": sanitize(self.ke_loss_pct),
            "consistency_pct": sanitize(self.consistency_pct),
            "paired_count": self.paired_count,
            "log": self.log,
        })
    }
}

pub struct InelasticExperiment {
    phase: Phase,
    m1_kg: f64,
    m2_kg: f64,
    v1: Option<f64>,
    v_after_a: Option<f64>,
    v_after_b: Option<f64>,
    signs: [i8; 3],
    pending: [(Option<Instant>, Option<f64>); 2],
    /// Gate 0 最多 1 对，Gate 1 最多 2 对
    gate_pair_count: [u8; 2],
    log: Vec<String>,
}

impl InelasticExperiment {
    pub fn new() -> Self {
        Self {
            phase: Phase::Idle,
            m1_kg: 0.150,
            m2_kg: 0.150,
            v1: None,
            v_after_a: None,
            v_after_b: None,
            signs: [1, 1, 1],
            pending: [(None, None), (None, None)],
            gate_pair_count: [0, 0],
            log: Vec::new(),
        }
    }

    pub fn state(&self) -> InelasticState {
        let (
            p_before, p_after, error_pct,
            ke_before, ke_after, ke_loss_pct,
            consistency_pct,
        ) = self.compute();
        let paired_count = self.gate_pair_count[0] + self.gate_pair_count[1];
        InelasticState {
            phase: self.phase,
            m1_kg: self.m1_kg,
            m2_kg: self.m2_kg,
            v1: self.v1,
            v_after_a: self.v_after_a,
            v_after_b: self.v_after_b,
            signs: self.signs,
            p_before,
            p_after,
            error_pct,
            ke_before,
            ke_after,
            ke_loss_pct,
            consistency_pct,
            paired_count,
            log: self.log.clone(),
        }
    }

    pub fn start(&mut self, m1_g: f64, m2_g: f64) -> InelasticState {
        self.phase = Phase::Running;
        self.m1_kg = m1_g / 1000.0;
        self.m2_kg = m2_g / 1000.0;
        self.v1 = None;
        self.v_after_a = None;
        self.v_after_b = None;
        self.signs = [1, 1, 1];
        self.pending = [(None, None), (None, None)];
        self.gate_pair_count = [0, 0];
        self.log.clear();
        self.add_log(format!(
            "实验开始: m₁={:.0}g ({:.3}kg), m₂={:.0}g ({:.3}kg)",
            m1_g, self.m1_kg, m2_g, self.m2_kg
        ));
        self.state()
    }

    pub fn reset(&mut self) -> InelasticState {
        self.phase = Phase::Idle;
        self.v1 = None;
        self.v_after_a = None;
        self.v_after_b = None;
        self.signs = [1, 1, 1];
        self.pending = [(None, None), (None, None)];
        self.gate_pair_count = [0, 0];
        self.log.clear();
        self.add_log("实验已重置".into());
        self.state()
    }

    pub fn set_speed(&mut self, which: &str, speed_ms: f64) -> InelasticState {
        if self.phase == Phase::Idle {
            return self.state();
        }
        match which {
            "v1" => {
                self.v1 = Some(speed_ms);
                self.add_log(format!("手动设置 v₁ = {:.3} m/s", speed_ms));
            }
            "va" => {
                self.v_after_a = Some(speed_ms);
                self.add_log(format!("手动设置 v_after_a = {:.3} m/s", speed_ms));
            }
            "vb" => {
                self.v_after_b = Some(speed_ms);
                self.add_log(format!("手动设置 v_after_b = {:.3} m/s", speed_ms));
            }
            _ => {}
        }
        self.state()
    }

    pub fn toggle_sign(&mut self, which: &str) -> InelasticState {
        let idx = match which {
            "v1" => 0,
            "va" => 1,
            "vb" => 2,
            _ => return self.state(),
        };
        self.signs[idx] = -self.signs[idx];
        let sign_str = if self.signs[idx] > 0 { "+" } else { "−" };
        let label = match idx {
            0 => "v₁",
            1 => "v_after_a",
            2 => "v_after_b",
            _ => unreachable!(),
        };
        self.add_log(format!(
            "符号切换: {} → {} ({})",
            label,
            sign_str,
            if self.signs[idx] > 0 { "正向" } else { "反向" }
        ));
        self.state()
    }

    /// Gate 0: 最多 1 对 → v1. Gate 1: 最多 2 对 → v_after_a, v_after_b.
    pub fn feed_speed(&mut self, gate_id: u8, speed_ms: f64) -> (bool, InelasticState) {
        if self.phase != Phase::Running {
            return (false, self.state());
        }
        if gate_id > 1 || !speed_ms.is_finite() || speed_ms <= 0.0 {
            return (false, self.state());
        }

        let g = gate_id as usize;
        let max_pairs: u8 = if g == 0 { 1 } else { 2 };
        let now = Instant::now();

        let paired = if let (Some(pending_time), Some(pending_speed)) = self.pending[g] {
            let elapsed = now
                .checked_duration_since(pending_time)
                .unwrap_or(Duration::ZERO);
            if elapsed <= PAIR_WINDOW && pending_speed > 0.0 {
                let avg = (pending_speed + speed_ms) / 2.0;

                if self.gate_pair_count[g] >= max_pairs {
                    self.pending[g] = (None, None);
                    self.add_log(format!("Gate{} 额外配对忽略", gate_id));
                    return (false, self.state());
                }

                let count = self.gate_pair_count[g];
                match (g, count) {
                    (0, 0) => self.v1 = Some(avg),
                    (1, 0) => self.v_after_a = Some(avg),
                    (1, 1) => self.v_after_b = Some(avg),
                    _ => unreachable!(),
                }
                self.gate_pair_count[g] += 1;
                self.pending[g] = (None, None);

                let label = match (g, count) {
                    (0, 0) => "v₁",
                    (1, 0) => "v_after_a",
                    (1, 1) => "v_after_b",
                    _ => "?",
                };
                self.add_log(format!(
                    "{} = {:.3} m/s  (α: {:.3}, β: {:.3})",
                    label, avg, pending_speed, speed_ms,
                ));

                if self.v1.is_some() && self.v_after_a.is_some() && self.v_after_b.is_some() {
                    self.phase = Phase::Complete;
                    self.add_log("完全非弹性碰撞数据采集完成！".into());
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
            let slider = if g == 0 { "m₁" } else { "粘合体" };
            self.add_log(format!(
                "← 收到 {} → Gate{}: {:.3} m/s",
                slider, gate_id, speed_ms
            ));
            self.pending[g] = (Some(now), Some(speed_ms));
        }

        (paired, self.state())
    }

    fn add_log(&mut self, text: String) {
        let ts = chrono::Local::now().format("%H:%M:%S").to_string();
        self.log.push(format!("{} {}", ts, text));
        if self.log.len() > MAX_LOG_LINES {
            let excess = self.log.len() - MAX_LOG_LINES;
            self.log.drain(0..excess);
        }
    }

    fn compute(
        &self,
    ) -> (
        Option<f64>, Option<f64>, Option<f64>,  // p_before, p_after, error_pct
        Option<f64>, Option<f64>, Option<f64>,  // ke_before, ke_after, ke_loss_pct
        Option<f64>,                             // consistency_pct
    ) {
        let signed = |v: Option<f64>, idx: usize| -> Option<f64> {
            v.and_then(|val| {
                let s = val * (self.signs[idx] as f64);
                if s.is_finite() { Some(s) } else { None }
            })
        };

        let sv1 = signed(self.v1, 0);
        let sva = signed(self.v_after_a, 1);
        let svb = signed(self.v_after_b, 2);

        let p_before = sv1.map(|v| self.m1_kg * v);

        // v_after = avg(sva, svb), p_after = (m1+m2) * v_after
        let v_after = match (sva, svb) {
            (Some(a), Some(b)) => Some((a + b) / 2.0),
            _ => None,
        };
        let p_after = v_after.map(|v| (self.m1_kg + self.m2_kg) * v);

        let error_pct = match (p_before, p_after) {
            (Some(pb), Some(pa)) if pb.abs() > 1e-12 => {
                Some(((pb - pa).abs() / pb.abs()) * 100.0)
            }
            _ => None,
        };

        let ke_before = sv1.map(|v| 0.5 * self.m1_kg * v * v);
        let ke_after = v_after.map(|v| 0.5 * (self.m1_kg + self.m2_kg) * v * v);

        let ke_loss_pct = match (ke_before, ke_after) {
            (Some(kb), Some(ka)) if kb.abs() > 1e-15 => {
                Some(((kb - ka).abs() / kb.abs()) * 100.0)
            }
            _ => None,
        };

        let consistency_pct = match (sva, svb) {
            (Some(a), Some(b)) => {
                let avg = (a + b) / 2.0;
                if avg.abs() > 1e-15 {
                    Some(((a - b).abs() / avg.abs()) * 100.0)
                } else {
                    None
                }
            }
            _ => None,
        };

        (
            p_before, p_after, error_pct,
            ke_before, ke_after, ke_loss_pct,
            consistency_pct,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    fn feed_pair(exp: &mut InelasticExperiment, gate: u8, speed: f64) {
        let (paired, _) = exp.feed_speed(gate, speed);
        assert!(!paired, "first event should not pair");
        let (paired, _) = exp.feed_speed(gate, speed);
        assert!(paired, "second event should pair");
    }

    #[test]
    fn test_equal_mass_momentum_conserved() {
        let mut exp = InelasticExperiment::new();
        exp.start(50.0, 50.0); // m1 = m2 = 0.050 kg

        feed_pair(&mut exp, 0, 1.0); // v1 = 1.0
        feed_pair(&mut exp, 1, 0.5); // v_after_a = 0.5
        feed_pair(&mut exp, 1, 0.5); // v_after_b = 0.5

        let st = exp.state();
        assert_eq!(st.phase, Phase::Complete);

        // p_before = 0.05*1.0 = 0.05
        assert!((st.p_before.unwrap() - 0.05).abs() < 1e-14);
        // v_after = avg(0.5, 0.5) = 0.5
        // p_after = (0.05+0.05)*0.5 = 0.05
        assert!((st.p_after.unwrap() - 0.05).abs() < 1e-14);
        assert!((st.error_pct.unwrap()) < 1e-14, "momentum conserved");

        // KE_before = 0.5*0.05*1 = 0.025
        assert!((st.ke_before.unwrap() - 0.025).abs() < 1e-14);
        // KE_after = 0.5*0.10*0.25 = 0.0125
        assert!((st.ke_after.unwrap() - 0.0125).abs() < 1e-14);
        // KE_loss = 50%
        assert!((st.ke_loss_pct.unwrap() - 50.0).abs() < 1e-14);

        // consistency: both 0.5 → 0%
        assert!(st.consistency_pct.unwrap() < 1e-14);
    }

    #[test]
    fn test_unequal_mass() {
        let mut exp = InelasticExperiment::new();
        exp.start(100.0, 50.0); // m1=0.100, m2=0.050

        // v_after_theory = 0.1/0.15 * 1.0 = 2/3 ≈ 0.6667
        feed_pair(&mut exp, 0, 1.0);
        feed_pair(&mut exp, 1, 2.0 / 3.0);
        feed_pair(&mut exp, 1, 2.0 / 3.0);

        let st = exp.state();
        assert_eq!(st.phase, Phase::Complete);

        // p_before = 0.1*1.0 = 0.1
        assert!((st.p_before.unwrap() - 0.1).abs() < 1e-12);
        // p_after = 0.15 * 2/3 = 0.1
        assert!((st.p_after.unwrap() - 0.1).abs() < 1e-12);
    }

    #[test]
    fn test_consistency_check() {
        let mut exp = InelasticExperiment::new();
        exp.start(50.0, 50.0);

        feed_pair(&mut exp, 0, 1.0);
        feed_pair(&mut exp, 1, 0.5); // v_after_a = 0.5
        feed_pair(&mut exp, 1, 0.52); // v_after_b = 0.52, small difference

        let st = exp.state();
        // consistency = |0.5 - 0.52| / 0.51 ≈ 0.0392... ≈ 3.92%
        let expected = (0.02 / 0.51) * 100.0;
        assert!((st.consistency_pct.unwrap() - expected).abs() < 0.01);
    }

    #[test]
    fn test_gate0_extra_pair_ignored() {
        let mut exp = InelasticExperiment::new();
        exp.start(50.0, 50.0);

        // First pair for gate 0 → v1
        feed_pair(&mut exp, 0, 1.0);
        assert_eq!(exp.state().v1, Some(1.0));

        // Second pair for gate 0 → ignored
        let (paired, _) = exp.feed_speed(0, 2.0);
        assert!(!paired);
        let (paired, st) = exp.feed_speed(0, 2.0);
        assert!(!paired, "extra gate 0 pair should be ignored");
        assert_eq!(st.v1, Some(1.0), "v1 unchanged");
    }

    #[test]
    fn test_gate1_extra_pair_ignored() {
        let mut exp = InelasticExperiment::new();
        exp.start(50.0, 50.0);

        feed_pair(&mut exp, 0, 1.0);
        feed_pair(&mut exp, 1, 0.5); // v_after_a
        feed_pair(&mut exp, 1, 0.5); // v_after_b

        // Third pair for gate 1 → ignored
        let (paired, _) = exp.feed_speed(1, 0.3);
        assert!(!paired);
        let (paired, st) = exp.feed_speed(1, 0.3);
        assert!(!paired, "extra gate 1 pair should be ignored");
        assert_eq!(st.v_after_b, Some(0.5), "v_after_b unchanged");
    }

    #[test]
    fn test_timeout() {
        let mut exp = InelasticExperiment::new();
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
        let mut exp = InelasticExperiment::new();
        exp.start(50.0, 50.0);

        feed_pair(&mut exp, 0, 1.0);
        feed_pair(&mut exp, 1, 0.5);
        feed_pair(&mut exp, 1, 0.5);

        // Default all +: p_before = +0.05
        let st = exp.state();
        assert!((st.p_before.unwrap() - 0.05).abs() < 1e-14);
        assert_eq!(st.signs, [1, 1, 1]);

        // Flip v1
        exp.toggle_sign("v1");
        let st = exp.state();
        assert_eq!(st.signs[0], -1);
        assert!((st.p_before.unwrap() + 0.05).abs() < 1e-14);
    }

    #[test]
    fn test_state_machine_transitions() {
        let mut exp = InelasticExperiment::new();
        assert_eq!(exp.state().phase, Phase::Idle);

        // feed_speed in Idle is no-op
        let (paired, st) = exp.feed_speed(0, 1.0);
        assert!(!paired);
        assert_eq!(st.phase, Phase::Idle);

        // Idle → Running
        exp.start(50.0, 50.0);
        assert_eq!(exp.state().phase, Phase::Running);

        // Still Running after 2 pairs
        feed_pair(&mut exp, 0, 1.0);
        feed_pair(&mut exp, 1, 0.5);
        assert_eq!(exp.state().phase, Phase::Running);

        // Complete after 3rd pair
        feed_pair(&mut exp, 1, 0.5);
        assert_eq!(exp.state().phase, Phase::Complete);

        // feed_speed in Complete is no-op
        let (paired, st) = exp.feed_speed(0, 99.0);
        assert!(!paired);
        assert_eq!(st.phase, Phase::Complete);

        // Reset
        exp.reset();
        let st = exp.state();
        assert_eq!(st.phase, Phase::Idle);
        assert_eq!(st.v1, None);
        assert_eq!(st.paired_count, 0);
    }
}
