//! 阻尼衰减实验状态机 (damping decay experiment).
//!
//! 滑块在气垫导轨两端之间反复反弹，不断通过两个光电门。
//! 每次通过测一次速度，记录完整衰减过程。
//!
//! 方向自动推断：同一门连续两次 = 反弹翻转；不同门 = 同向保持。
//! 反弹损耗分析：同一门连续两次的速度比 = 恢复系数 e。

use std::time::{Duration, Instant};

// ── Clock abstraction (enables deterministic time in tests) ─────────────

pub trait Clock {
    fn now(&self) -> Instant;
}

pub struct RealClock;

impl Clock for RealClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// 同一门连续两次遮光视为同一滑块通过的最大时间间隔
const PAIR_WINDOW: Duration = Duration::from_millis(500);
/// 事件日志最大行数
const MAX_LOG_LINES: usize = 200;

// ── 实验阶段 ─────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Idle,
    Running,
    Complete,
}

// ── 单次通过 ─────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct PassRecord {
    pub gate: u8,
    pub speed: f64,
    pub direction: i8,
}

// ── 反弹事件 ─────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct BounceRecord {
    pub pass_before: usize,
    pub pass_after: usize,
    pub gate: u8,
    pub restitution: f64,
    pub label: String,
}

// ── 完整状态（序列化后推送前端） ────────────────────────────────────────

#[derive(Clone)]
pub struct DampingState {
    pub phase: Phase,
    pub m1_kg: f64,
    pub passes: Vec<PassRecord>,
    pub bounces: Vec<BounceRecord>,
    pub restitution_right: Option<f64>,
    pub restitution_left: Option<f64>,
    pub restitution_overall: Option<f64>,
    pub paired_count: u32,
    pub sign_flipped: bool,
    pub log: Vec<String>,
}

impl DampingState {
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
            "type": "damping_state",
            "phase": phase_str,
            "m1_kg": self.m1_kg,
            "passes": self.passes.iter().map(|p| serde_json::json!({
                "gate": p.gate,
                "speed": p.speed,
                "dir": p.direction,
            })).collect::<Vec<_>>(),
            "bounces": self.bounces.iter().map(|b| serde_json::json!({
                "pass_before": b.pass_before,
                "pass_after": b.pass_after,
                "gate": b.gate,
                "restitution": b.restitution,
                "label": b.label,
            })).collect::<Vec<_>>(),
            "restitution_right": sanitize(self.restitution_right),
            "restitution_left": sanitize(self.restitution_left),
            "restitution_overall": sanitize(self.restitution_overall),
            "paired_count": self.paired_count,
            "sign_flipped": self.sign_flipped,
            "log": self.log,
        })
    }
}

// ── 实验状态机 ───────────────────────────────────────────────────────────

pub struct DampingExperiment<C: Clock = RealClock> {
    state: DampingState,
    /// 每门待配对的速度值（最多缓冲一个，收到第二个立即配对）
    pending: [Vec<f64>; 2],
    /// 上次配对时间（用于超时清理）
    last_pending_time: [Option<Instant>; 2],
    /// 方向追踪：上一个通过的 gate id 和当前方向
    last_gate: Option<u8>,
    current_direction: i8,
    /// 时钟源（用于控制时间流逝，测试时注入 MockClock）
    clock: C,
}

impl<C: Clock> DampingExperiment<C> {
    pub fn with_clock(clock: C) -> Self {
        Self {
            state: DampingState {
                phase: Phase::Idle,
                m1_kg: 0.2,
                passes: vec![],
                bounces: vec![],
                restitution_right: None,
                restitution_left: None,
                restitution_overall: None,
                paired_count: 0,
                sign_flipped: false,
                log: vec![],
            },
            pending: [vec![], vec![]],
            last_pending_time: [None, None],
            last_gate: None,
            current_direction: 1,
            clock,
        }
    }

    // ── API ───────────────────────────────────────────────────────────

    pub fn start(&mut self, m1_g: f64) -> Result<&DampingState, String> {
        if self.state.phase == Phase::Running {
            return Err("实验已在进行中".into());
        }
        if m1_g <= 0.0 {
            return Err("质量必须 > 0".into());
        }
        self.reset_internal();
        self.state.m1_kg = m1_g / 1000.0;
        self.state.phase = Phase::Running;
        self.push_log(format!(
            "开始: m₁={:.0}g ({:.3}kg)",
            m1_g, self.state.m1_kg
        ));
        self.state.paired_count = 0;
        Ok(&self.state)
    }

    pub fn stop(&mut self) -> Result<&DampingState, String> {
        if self.state.phase != Phase::Running {
            return Err("实验未在进行中".into());
        }
        self.state.phase = Phase::Complete;
        let n = self.state.passes.len();
        let b = self.state.bounces.len();
        self.push_log(format!("停止: 共 {n} 次通过, {b} 次反弹"));
        Ok(&self.state)
    }

    pub fn reset(&mut self) -> &DampingState {
        self.reset_internal();
        &self.state
    }

    pub fn flip_sign(&mut self) -> Result<&DampingState, String> {
        if self.state.phase == Phase::Idle {
            return Err("请先开始实验".into());
        }
        self.state.sign_flipped = !self.state.sign_flipped;
        for p in &mut self.state.passes {
            p.direction = -p.direction;
        }
        self.push_log(if self.state.sign_flipped {
            "方向已翻转".into()
        } else {
            "方向已恢复".into()
        });
        Ok(&self.state)
    }

    pub fn state(&self) -> &DampingState {
        &self.state
    }

    // ── 核心：接收速度事件 ──────────────────────────────────────────

    /// 被 WS handler 调用。返回 (是否产生新配对, 新状态引用)。
    pub fn feed_speed(&mut self, gate_id: u8, speed_ms: f64) -> (bool, &DampingState) {
        if self.state.phase != Phase::Running {
            return (false, &self.state);
        }
        if speed_ms <= 0.0 {
            return (false, &self.state);
        }

        let g = gate_id as usize;
        if g >= 2 {
            return (false, &self.state);
        }

        let now = self.clock.now();

        // 清理超时未配对的旧值（500ms 窗口）
        if let Some(t) = self.last_pending_time[g] {
            if now.duration_since(t) > PAIR_WINDOW {
                self.pending[g].clear();
                self.last_pending_time[g] = None;
            }
        }

        // 加入待配对缓冲
        self.pending[g].push(speed_ms);
        self.last_pending_time[g] = Some(now);

        // 收到两个 → 配对
        if self.pending[g].len() >= 2 {
            let avg = (self.pending[g][0] + self.pending[g][1]) / 2.0;
            let raw = [self.pending[g][0], self.pending[g][1]];
            self.pending[g].clear();
            self.last_pending_time[g] = None;

            // 方向推断
            let dir = if let Some(last) = self.last_gate {
                if last == gate_id {
                    // 同一门连续 → 反弹，翻转方向
                    self.current_direction = -self.current_direction;
                }
                // else: 不同门 → 同向保持
                self.current_direction
            } else {
                // 首次通过，使用默认正向
                1i8
            };

            self.last_gate = Some(gate_id);

            // 创建 pass
            self.state.passes.push(PassRecord {
                gate: gate_id,
                speed: avg,
                direction: dir,
            });
            self.state.paired_count += 1;

            self.push_log(format!(
                "Gate {}: v={:.3} dir={} raw=[{:.3}, {:.3}]",
                gate_id, avg,
                if dir > 0 { "+" } else { "-" },
                raw[0], raw[1],
            ));

            // 重新计算反弹分析
            self.update_bounce_analysis();

            return (true, &self.state);
        }

        (false, &self.state)
    }

    // ── 内部 ──────────────────────────────────────────────────────────

    fn reset_internal(&mut self) {
        self.state = DampingState {
            phase: Phase::Idle,
            m1_kg: 0.2,
            passes: vec![],
            bounces: vec![],
            restitution_right: None,
            restitution_left: None,
            restitution_overall: None,
            paired_count: 0,
            sign_flipped: false,
            log: vec![],
        };
        self.pending = [vec![], vec![]];
        self.last_pending_time = [None, None];
        self.last_gate = None;
        self.current_direction = 1;
    }

    fn push_log(&mut self, msg: String) {
        self.state.log.push(msg);
        if self.state.log.len() > MAX_LOG_LINES {
            let excess = self.state.log.len() - MAX_LOG_LINES;
            self.state.log.drain(..excess);
        }
    }

    fn update_bounce_analysis(&mut self) {
        let passes = &self.state.passes;
        let mut bounces = vec![];
        let mut gate0_idx = 1u32;
        let mut gate1_idx = 1u32;

        for i in 1..passes.len() {
            if passes[i].gate == passes[i - 1].gate {
                let v_before = passes[i - 1].speed;
                let v_after = passes[i].speed;
                let e = if v_before > 1e-15 {
                    v_after / v_before
                } else {
                    1.0
                };
                let label = if passes[i].gate == 0 {
                    let x = gate0_idx;
                    gate0_idx += 1;
                    format!("左端#{}", x)
                } else {
                    let x = gate1_idx;
                    gate1_idx += 1;
                    format!("右端#{}", x)
                };

                bounces.push(BounceRecord {
                    pass_before: i - 1,
                    pass_after: i,
                    gate: passes[i].gate,
                    restitution: e,
                    label,
                });
            }
        }

        // 分离左右端
        let (sum_r, cnt_r) = bounces
            .iter()
            .filter(|b| b.gate == 1)
            .fold((0.0f64, 0u32), |(s, c), b| (s + b.restitution, c + 1));
        let (sum_l, cnt_l) = bounces
            .iter()
            .filter(|b| b.gate == 0)
            .fold((0.0f64, 0u32), |(s, c), b| (s + b.restitution, c + 1));

        self.state.restitution_right = (cnt_r > 0).then(|| sum_r / cnt_r as f64);
        self.state.restitution_left = (cnt_l > 0).then(|| sum_l / cnt_l as f64);
        self.state.restitution_overall = (cnt_r + cnt_l > 0)
            .then(|| (sum_r + sum_l) / (cnt_r + cnt_l) as f64);
        self.state.bounces = bounces;
    }
}

impl Default for DampingExperiment<RealClock> {
    fn default() -> Self {
        Self::with_clock(RealClock)
    }
}

impl DampingExperiment<RealClock> {
    pub fn new() -> Self {
        Self::default()
    }
}

// ── 测试 ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    // ── MockClock: deterministic time for tests ──────────────────────

    struct MockClock {
        now: Cell<Instant>,
    }

    impl MockClock {
        fn new() -> Self {
            Self { now: Cell::new(Instant::now()) }
        }

        fn advance(&self, d: Duration) {
            self.now.set(self.now.get() + d);
        }
    }

    impl Clock for MockClock {
        fn now(&self) -> Instant {
            self.now.get()
        }
    }

    fn run_pass(exp: &mut DampingExperiment, gate: u8, speeds: [f64; 2]) -> (bool, DampingState) {
        let (p1, _) = exp.feed_speed(gate, speeds[0]);
        std::thread::sleep(std::time::Duration::from_millis(120));
        let (p2, state) = exp.feed_speed(gate, speeds[1]);
        (p1 || p2, state.clone())
    }

    #[test]
    fn test_initial_state() {
        let exp = DampingExperiment::new();
        let s = exp.state();
        assert_eq!(s.phase, Phase::Idle);
        assert!(s.passes.is_empty());
        assert!(s.bounces.is_empty());
        assert_eq!(s.paired_count, 0);
    }

    #[test]
    fn test_start_stop_reset() {
        let mut exp = DampingExperiment::new();

        let s = exp.start(200.0).unwrap();
        assert_eq!(s.phase, Phase::Running);
        assert!((s.m1_kg - 0.2).abs() < 1e-9);

        let s = exp.stop().unwrap();
        assert_eq!(s.phase, Phase::Complete);

        let s = exp.reset();
        assert_eq!(s.phase, Phase::Idle);
        assert!(s.passes.is_empty());
    }

    #[test]
    fn test_cannot_start_while_running() {
        let mut exp = DampingExperiment::new();
        exp.start(150.0).unwrap();
        assert!(exp.start(200.0).is_err());
    }

    #[test]
    fn test_cannot_stop_when_idle() {
        let mut exp = DampingExperiment::new();
        assert!(exp.stop().is_err());
    }

    #[test]
    fn test_feed_ignored_when_idle() {
        let mut exp = DampingExperiment::new();
        let (paired, _) = exp.feed_speed(0, 0.5);
        assert!(!paired);
    }

    #[test]
    fn test_single_pair_creates_pass() {
        let mut exp = DampingExperiment::new();
        exp.start(200.0).unwrap();

        // Send two遮光条 events for Gate 0 → one pass
        let (p1, _) = exp.feed_speed(0, 0.520);
        assert!(!p1);
        let (p2, s) = exp.feed_speed(0, 0.530);
        assert!(p2);

        assert_eq!(s.passes.len(), 1);
        assert_eq!(s.passes[0].gate, 0);
        assert!((s.passes[0].speed - 0.525).abs() < 1e-9);
        assert_eq!(s.passes[0].direction, 1); // first pass defaults to +
        assert_eq!(s.paired_count, 1);
    }

    #[test]
    fn test_direction_auto_flip_on_bounce() {
        let mut exp = DampingExperiment::new();
        exp.start(200.0).unwrap();

        // Pass 0: Gate 0 (→)  dir=+1
        run_pass(&mut exp, 0, [0.5, 0.5]);
        // Pass 1: Gate 1 (→)  dir=+1 (different gate, keep)
        run_pass(&mut exp, 1, [0.49, 0.49]);
        // Pass 2: Gate 1 (←)  dir=-1 (same gate, flip)
        run_pass(&mut exp, 1, [0.44, 0.44]);
        // Pass 3: Gate 0 (←)  dir=-1 (different gate, keep)
        run_pass(&mut exp, 0, [0.40, 0.40]);

        let s = exp.state();
        assert_eq!(s.passes.len(), 4);
        assert_eq!(s.passes[0].direction, 1);
        assert_eq!(s.passes[1].direction, 1);
        assert_eq!(s.passes[2].direction, -1);
        assert_eq!(s.passes[3].direction, -1);
    }

    #[test]
    fn test_bounce_analysis() {
        let mut exp = DampingExperiment::new();
        exp.start(200.0).unwrap();

        // Simulate: 0→, 1→, 1← (bounce at right), 0←, 0→ (bounce at left)
        run_pass(&mut exp, 0, [0.500, 0.500]); // pass 0: dir=+
        run_pass(&mut exp, 1, [0.495, 0.495]); // pass 1: dir=+
        run_pass(&mut exp, 1, [0.445, 0.445]); // pass 2: dir=-, bounce at gate 1
        run_pass(&mut exp, 0, [0.441, 0.441]); // pass 3: dir=-
        run_pass(&mut exp, 0, [0.397, 0.397]); // pass 4: dir=+, bounce at gate 0

        let s = exp.state();

        // Should have 2 bounces
        assert_eq!(s.bounces.len(), 2);

        // Bounce 1: pass 1→2 at Gate 1
        let b1 = &s.bounces[0];
        assert_eq!(b1.gate, 1);
        assert_eq!(b1.pass_before, 1);
        assert_eq!(b1.pass_after, 2);
        assert!((b1.restitution - 0.445 / 0.495).abs() < 0.001);

        // Bounce 2: pass 3→4 at Gate 0
        let b2 = &s.bounces[1];
        assert_eq!(b2.gate, 0);
        assert_eq!(b2.pass_before, 3);
        assert_eq!(b2.pass_after, 4);

        // Restitution values
        assert!(s.restitution_right.is_some());
        assert!(s.restitution_left.is_some());
        assert!(s.restitution_overall.is_some());
    }

    #[test]
    fn test_flip_sign() {
        let mut exp = DampingExperiment::new();
        exp.start(200.0).unwrap();

        run_pass(&mut exp, 0, [0.5, 0.5]); // dir=+

        let s = exp.flip_sign().unwrap();
        assert!(s.sign_flipped);
        assert_eq!(s.passes[0].direction, -1);

        // Flip back
        let s = exp.flip_sign().unwrap();
        assert!(!s.sign_flipped);
        assert_eq!(s.passes[0].direction, 1);
    }

    #[test]
    fn test_flip_sign_rejected_when_idle() {
        let mut exp = DampingExperiment::new();
        assert!(exp.flip_sign().is_err());
    }

    #[test]
    fn test_start_rejects_invalid_mass() {
        let mut exp = DampingExperiment::new();
        assert!(exp.start(0.0).is_err());
        assert!(exp.start(-10.0).is_err());
    }

    #[test]
    fn test_multiple_bounces_full_cycle() {
        let mut exp = DampingExperiment::new();
        exp.start(200.0).unwrap();

        // Full decay cycle: 6 half-cycles
        // 0→, 1→, 1←, 0←, 0→, 1→, 1←, 0←, 0→, 1→, 1←, 0←
        // = 12 passes, 6 bounces (every consecutive same-gate pair)
        run_pass(&mut exp, 0, [0.800, 0.800]);
        run_pass(&mut exp, 1, [0.790, 0.790]);
        run_pass(&mut exp, 1, [0.726, 0.726]); // bounce right #1
        run_pass(&mut exp, 0, [0.718, 0.718]);
        run_pass(&mut exp, 0, [0.653, 0.653]); // bounce left #1
        run_pass(&mut exp, 1, [0.647, 0.647]);
        run_pass(&mut exp, 1, [0.596, 0.596]); // bounce right #2
        run_pass(&mut exp, 0, [0.590, 0.590]);
        run_pass(&mut exp, 0, [0.537, 0.537]); // bounce left #2
        run_pass(&mut exp, 1, [0.531, 0.531]);
        run_pass(&mut exp, 1, [0.489, 0.489]); // bounce right #3
        run_pass(&mut exp, 0, [0.484, 0.484]);

        let s = exp.state();
        assert_eq!(s.passes.len(), 12);
        assert_eq!(s.bounces.len(), 5);
        assert_eq!(s.paired_count, 12);

        // Direction check
        assert_eq!(s.passes[0].direction, 1);
        assert_eq!(s.passes[1].direction, 1);
        assert_eq!(s.passes[2].direction, -1);
        assert_eq!(s.passes[3].direction, -1);
        assert_eq!(s.passes[4].direction, 1);
        assert_eq!(s.passes[5].direction, 1);

        // All restitution values should be reasonable
        for b in &s.bounces {
            assert!(b.restitution > 0.8 && b.restitution < 1.0,
                "restitution {} out of range", b.restitution);
        }
    }

    #[test]
    fn test_pending_cleanup_on_timeout() {
        let clock = MockClock::new();
        let mut exp = DampingExperiment::with_clock(clock);
        exp.start(200.0).unwrap();

        // Send one speed for Gate 0 → pending[0] holds 1 value
        exp.feed_speed(0, 0.5);
        assert_eq!(exp.pending[0].len(), 1);

        // Advance clock past PAIR_WINDOW (500ms)
        exp.clock.advance(PAIR_WINDOW + Duration::from_millis(1));

        // Send a second speed on the same gate → old value should be cleared
        // before pushing, so pending still has only 1 element after the push
        exp.feed_speed(0, 0.51);
        assert_eq!(exp.pending[0].len(), 1);

        // Now send a third value → this should pair with the second, creating a pass
        let (paired, s) = exp.feed_speed(0, 0.52);
        assert!(paired);
        assert_eq!(s.passes.len(), 1);
        assert!((s.passes[0].speed - 0.515).abs() < 1e-9); // (0.51 + 0.52) / 2
    }

    #[test]
    fn test_state_to_json_contains_type() {
        let mut exp = DampingExperiment::new();
        exp.start(200.0).unwrap();
        run_pass(&mut exp, 0, [0.5, 0.5]);

        let json = exp.state().to_json_value();
        assert_eq!(json["type"], "damping_state");
        assert_eq!(json["phase"], "running");
        assert_eq!(json["passes"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn test_default_constructor() {
        let exp = DampingExperiment::default();
        assert_eq!(exp.state().phase, Phase::Idle);
    }
}
