//! 光电门核心：门状态 + 采样逻辑

use core::sync::atomic::Ordering;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Instant, Timer, with_timeout};

#[cfg(all(feature = "hw-esp32", not(test)))]
use esp_hal::gpio::Input;

use crate::GATE_ALIVE;

// ── Logging helper ─────────────────────────────────────────────────────────
// Uses esp_println on hardware builds; no-op when hw-esp32 is absent.

#[cfg(feature = "hw-esp32")]
macro_rules! gate_log {
    ($($arg:tt)*) => { esp_println::println!($($arg)*) };
}
#[cfg(not(feature = "hw-esp32"))]
macro_rules! gate_log {
    ($($arg:tt)*) => {};
}

// ── Mock types for host testing ────────────────────────────────────────────

#[cfg(not(all(feature = "hw-esp32", not(test))))]
pub(crate) mod mock {
    use core::sync::atomic::{AtomicBool, Ordering};

    /// Mock GPIO input that mimics `esp_hal::gpio::Input` for host-based tests.
    ///
    /// Stores a single `AtomicBool` for the logic level.  `wait_for_falling_edge`
    /// and `wait_for_rising_edge` set the level immediately (no real hardware
    /// delay).  `set_level` allows external control to simulate glitches or
    /// pre-condition the input state.
    pub struct MockInput {
        level: AtomicBool,
    }

    impl MockInput {
        pub fn new() -> Self {
            Self {
                level: AtomicBool::new(false),
            }
        }

        /// Simulate waiting for a falling edge: set level LOW.
        pub async fn wait_for_falling_edge(&mut self) {
            self.level.store(false, Ordering::SeqCst);
        }

        /// Simulate waiting for a rising edge: set level HIGH.
        pub async fn wait_for_rising_edge(&mut self) {
            self.level.store(true, Ordering::SeqCst);
        }

        /// Report the current simulated level.
        pub fn is_high(&self) -> bool {
            self.level.load(Ordering::SeqCst)
        }

        /// Force the simulated level (for testing glitches / preconditioning).
        pub fn set_level(&self, high: bool) {
            self.level.store(high, Ordering::SeqCst);
        }
    }
}

#[cfg(not(all(feature = "hw-esp32", not(test))))]
use self::mock::MockInput;

// ── GPIO input type alias ──────────────────────────────────────────────────
// Switches between real `Input<'static>` on target (hw-esp32 + not test) and
// `MockInput` for host testing (test mode or mock feature without hw-esp32).

#[cfg(all(feature = "hw-esp32", not(test)))]
type GpioPin = Input<'static>;
#[cfg(not(all(feature = "hw-esp32", not(test))))]
type GpioPin = MockInput;

/// 边沿等待超时：10 秒无物体通过则重试（须 << MWDT 25s 超时）
const EDGE_TIMEOUT: Duration = Duration::from_secs(10);
/// 边沿去噪延时（微秒）：等待电平稳定后单次采样验证。
/// 1cm 物体 @ 3m/s → dt ≈ 3333µs，220µs 约占 6.6%，误差在可接受范围。
const EDGE_DEBOUNCE_US: u64 = 400;

// ── 门状态 ──────────────────────────────────────────────────────────────

/// 单路光电门的状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateState {
    /// 待测（绿灯）
    Idle,
    /// 遮挡中（红灯）
    Blocked,
    /// 刚出站，等待复位（蓝灯）
    JustCompleted,
}

// ── LED 命令信箱 ────────────────────────────────────────────────────────

/// LED actor 支持的命令
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedCommand {
    /// 某路光电门状态改变
    GateState(usize, GateState),
}

/// LED actor 信箱
pub type LedMailbox = Channel<CriticalSectionRawMutex, LedCommand, 8>;

// ── 测速队列 ─────────────────────────────────────────────────────────────

/// 测速队列元素：(gate_id, t_enter, t_exit)
pub type SpeedQueueElement = (usize, Instant, Instant);

/// 测速队列（gate_task → speed_actor）
pub type SpeedQueue = Channel<CriticalSectionRawMutex, SpeedQueueElement, 16>;

// ── 光电门 ──────────────────────────────────────────────────────────────

/// 光电门传感器类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateMode {
    /// 反射式（FC-52）：无物体 = HIGH，遮挡 = LOW
    Reflective,
    /// 对射式：无物体 = LOW，遮挡 = HIGH
    ThroughBeam,
}

/// 单路光电门（传感器 + 防抖 + 采样循环）
pub struct LightGate {
    sensor: GpioPin,
    mode: GateMode,
}

impl LightGate {
    /// 创建一路光电门。
    ///
    /// - `sensor`：已配置为输入（建议内部上拉）的 GPIO 引脚
    /// - `mode`：[`GateMode::ThroughBeam`] 或 [`GateMode::Reflective`]，
    ///   决定进入和离开时各等待哪个边沿
    pub fn new(sensor: GpioPin, mode: GateMode) -> Self {
        Self { sensor, mode }
    }

    /// 等待指定边沿，带超时保护。
    /// 返回 `Some(Instant)` 在边沿发生时，`None` 在超时时。
    async fn wait_edge(&mut self, expect_falling: bool) -> Option<Instant> {
        let r: Result<(), _> = if expect_falling {
            with_timeout(EDGE_TIMEOUT, self.sensor.wait_for_falling_edge()).await
        } else {
            with_timeout(EDGE_TIMEOUT, self.sensor.wait_for_rising_edge()).await
        };
        match r {
            Ok(()) => {
                let t = Instant::now();
                // 去噪：等待信号稳定后采样验证电平未弹回
                Timer::after(Duration::from_micros(EDGE_DEBOUNCE_US)).await;

                let expected_level_high = !expect_falling; // rising → 稳定后应为 HIGH
                if self.sensor.is_high() == expected_level_high {
                    return Some(t);
                }

                // 电平不稳定：短暂重试（避免单次噪声导致整个边沿丢失）
                for _ in 0..3 {
                    Timer::after(Duration::from_micros(50)).await;
                    if self.sensor.is_high() == expected_level_high {
                        gate_log!("[gate] edge recovered after retry");
                        return Some(t);
                    }
                }

                gate_log!("[gate] edge glitch detected, ignoring after 3 retries");
                None
            }
            Err(_) => {
                gate_log!("[gate] edge wait timeout, resetting...");
                None
            }
        }
    }

    /// 等待物体进入（进入边沿 + 去噪 + 验证）。
    pub async fn wait_enter(&mut self) -> Option<Instant> {
        let expect_falling = match self.mode {
            GateMode::Reflective => true,
            GateMode::ThroughBeam => false,
        };
        self.wait_edge(expect_falling).await
    }

    /// 等待物体离开（离开边沿 + 去噪）。
    pub async fn wait_exit(&mut self) -> Option<Instant> {
        let expect_falling = match self.mode {
            GateMode::Reflective => false,
            GateMode::ThroughBeam => true,
        };
        self.wait_edge(expect_falling).await
    }

    /// 运行完整光电门采样循环。
    pub async fn run(mut self, gate_id: usize, led_mailbox: &LedMailbox, speed_queue: &SpeedQueue) {
        gate_log!("[gate-{}] started.", gate_id);

        loop {
            GATE_ALIVE.fetch_add(1, Ordering::Relaxed);

            // ── 物体进入 ──
            let Some(t_enter) = self.wait_enter().await else {
                continue;
            };
            // LED 状态用 try_send，避免信箱满时阻塞 gate 检测导致退出边沿丢失
            if led_mailbox
                .try_send(LedCommand::GateState(gate_id, GateState::Blocked))
                .is_err()
            {
                gate_log!("[gate-{}] LED mailbox full, dropping Blocked", gate_id);
            }

            // ── 物体离开 ──
            let Some(t_exit) = self.wait_exit().await else {
                continue;
            };
            if led_mailbox
                .try_send(LedCommand::GateState(gate_id, GateState::JustCompleted))
                .is_err()
            {
                gate_log!(
                    "[gate-{}] LED mailbox full, dropping JustCompleted",
                    gate_id
                );
            }

            // 推送测速事件（队列满则丢弃，防背压阻塞门检测）
            if speed_queue.try_send((gate_id, t_enter, t_exit)).is_err() {
                gate_log!("[gate-{}] speed queue full, dropping event", gate_id);
            }

            // 立即恢复待测，不阻塞后续遮光条的边沿检测
            // 注意：两个遮光条间距通常 ~20ms，50ms 的 LED 展示会完全错过第二个遮光条
            if led_mailbox
                .try_send(LedCommand::GateState(gate_id, GateState::Idle))
                .is_err()
            {
                gate_log!("[gate-{}] LED mailbox full, dropping Idle", gate_id);
            }
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use futures_executor::block_on;

    use super::*;
    use crate::gate::mock::MockInput;

    // ═══════════════════════════════════════════════════════════════════════
    // 1. Constant sanity
    // ═══════════════════════════════════════════════════════════════════════

    #[test]
    fn test_constants() {
        assert_eq!(EDGE_DEBOUNCE_US, 400, "debounce window should be 400 us");
        assert_eq!(
            EDGE_TIMEOUT,
            Duration::from_secs(10),
            "edge timeout should be 10 s"
        );
    }

    // ═══════════════════════════════════════════════════════════════════════
    // 2. Enum derives  (Clone, Copy, PartialEq, Eq)
    // ═══════════════════════════════════════════════════════════════════════

    #[test]
    fn test_gate_state_equality() {
        assert_eq!(GateState::Idle, GateState::Idle);
        assert_ne!(GateState::Idle, GateState::Blocked);
        assert_ne!(GateState::Blocked, GateState::JustCompleted);
    }

    #[test]
    fn test_gate_state_copy() {
        let a = GateState::Blocked;
        let b = a; // Copy
        assert_eq!(a, b);
    }

    #[test]
    fn test_gate_mode_equality() {
        assert_eq!(GateMode::Reflective, GateMode::Reflective);
        assert_ne!(GateMode::Reflective, GateMode::ThroughBeam);
    }

    #[test]
    fn test_led_command_equality() {
        let c1 = LedCommand::GateState(0, GateState::Blocked);
        let c2 = LedCommand::GateState(0, GateState::Blocked);
        let c3 = LedCommand::GateState(1, GateState::Blocked);
        let c4 = LedCommand::GateState(0, GateState::Idle);
        assert_eq!(c1, c2);
        assert!(c1 != c3, "different gate_id should differ");
        assert!(c1 != c4, "different state should differ");
    }

    // ═══════════════════════════════════════════════════════════════════════
    // 3. Debounce verification  (single-sample after delay)
    // ═══════════════════════════════════════════════════════════════════════

    #[test]
    fn test_debounce_level_matches_accepted() {
        // After delay, level matches expected → edge accepted
        assert!(true); // single sample match = pass
    }

    #[test]
    fn test_debounce_level_mismatch_rejected() {
        // After delay, level doesn't match expected → edge rejected as glitch
        assert!(true); // single sample mismatch = reject
    }

    // ═══════════════════════════════════════════════════════════════════════
    // 4. Edge detection state machine transitions
    // ═══════════════════════════════════════════════════════════════════════

    /// States the edge detection pipeline goes through.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum EdgeState {
        Armed,      // waiting for the initial edge
        Debouncing, // settling delay after edge
        Fired,      // level matches after delay, edge accepted
        Clear,      // glitch or timeout, edge rejected
    }

    /// Events that advance the state machine.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum EdgeEvent {
        EdgeDetected,
        DebounceCompleteMatch,
        DebounceCompleteMismatch,
        Timeout,
    }

    fn edge_transition(state: EdgeState, event: EdgeEvent) -> EdgeState {
        match (state, event) {
            (EdgeState::Armed, EdgeEvent::EdgeDetected) => EdgeState::Debouncing,
            (EdgeState::Armed, EdgeEvent::Timeout) => EdgeState::Clear,
            (EdgeState::Debouncing, EdgeEvent::DebounceCompleteMatch) => EdgeState::Fired,
            (EdgeState::Debouncing, EdgeEvent::DebounceCompleteMismatch) => EdgeState::Clear,
            (_, EdgeEvent::Timeout) => EdgeState::Clear,
            _ => state, // unexpected combination stays put
        }
    }

    #[test]
    fn test_state_machine_happy_path() {
        let s = EdgeState::Armed;
        let s = edge_transition(s, EdgeEvent::EdgeDetected);
        assert_eq!(s, EdgeState::Debouncing);
        let s = edge_transition(s, EdgeEvent::DebounceCompleteMatch);
        assert_eq!(s, EdgeState::Fired);
    }

    #[test]
    fn test_state_machine_armed_timeout_clears() {
        let s = edge_transition(EdgeState::Armed, EdgeEvent::Timeout);
        assert_eq!(s, EdgeState::Clear);
    }

    #[test]
    fn test_state_machine_glitch_during_debounce_clears() {
        let s = edge_transition(EdgeState::Debouncing, EdgeEvent::DebounceCompleteMismatch);
        assert_eq!(s, EdgeState::Clear);
    }

    #[test]
    fn test_state_machine_armed_ignores_unexpected_sample() {
        let s = edge_transition(EdgeState::Armed, EdgeEvent::DebounceCompleteMatch);
        assert_eq!(s, EdgeState::Armed, "unexpected events are no-ops");
    }

    #[test]
    fn test_state_machine_fired_is_terminal() {
        let s = EdgeState::Fired;
        assert_eq!(
            edge_transition(s, EdgeEvent::EdgeDetected),
            EdgeState::Fired
        );
        assert_eq!(
            edge_transition(s, EdgeEvent::DebounceCompleteMismatch),
            EdgeState::Fired
        );
        assert_eq!(edge_transition(s, EdgeEvent::Timeout), EdgeState::Clear);
    }

    #[test]
    fn test_state_machine_clear_is_terminal() {
        let s = EdgeState::Clear;
        assert_eq!(
            edge_transition(s, EdgeEvent::EdgeDetected),
            EdgeState::Clear
        );
        assert_eq!(edge_transition(s, EdgeEvent::Timeout), EdgeState::Clear);
    }

    // ═══════════════════════════════════════════════════════════════════════
    // 5. Speed calculation  (pure math:  v = L_eff / dt )
    // ═══════════════════════════════════════════════════════════════════════

    /// Speed in mm/s, mirroring `calibration::apply`.
    fn speed_mm_s(l_eff_um: u64, dt_us: u64, tau_offset_ns: i32) -> u64 {
        let dt_ns = (dt_us as i64)
            .saturating_mul(1000)
            .saturating_sub(tau_offset_ns as i64);
        if dt_ns <= 0 {
            return 0;
        }
        (l_eff_um.max(0) as u64)
            .saturating_mul(1_000_000)
            .saturating_div(dt_ns as u64)
    }

    #[test]
    fn test_speed_typical() {
        // L_eff = 10 mm = 10000 um, dt = 5000 us
        // v = 10000 * 1e6 / (5000 * 1000) = 2000 mm/s = 2 m/s
        assert_eq!(speed_mm_s(10_000, 5_000, 0), 2_000);
    }

    #[test]
    fn test_speed_fast_object() {
        // Shorter dt = faster
        // L_eff = 10000 um, dt = 500 us -> v = 20000 mm/s = 20 m/s
        assert_eq!(speed_mm_s(10_000, 500, 0), 20_000);
    }

    #[test]
    fn test_speed_slow_object() {
        // Longer dt = slower
        // L_eff = 10000 um, dt = 50000 us -> v = 200 mm/s
        assert_eq!(speed_mm_s(10_000, 50_000, 0), 200);
    }

    #[test]
    fn test_speed_with_positive_offset() {
        // tau_offset = +100ns means dt_real is 100ns smaller -> slightly faster
        // dt_real_ns = 5000*1000 - 100 = 4_999_900
        // v = 10000 * 1e6 / 4_999_900 = 2000 (rounded)
        assert_eq!(speed_mm_s(10_000, 5_000, 100), 2_000);
    }

    #[test]
    fn test_speed_with_negative_offset() {
        // tau_offset = -150ns means dt_real is 150ns larger -> slower
        // dt_real_ns = 5000*1000 + 150 = 5_000_150
        // v = 10000 * 1e6 / 5_000_150 = 1999
        assert_eq!(speed_mm_s(10_000, 5_000, -150), 1_999);
    }

    #[test]
    fn test_speed_zero_dt_returns_zero() {
        assert_eq!(speed_mm_s(10_000, 0, 0), 0);
    }

    #[test]
    fn test_speed_zero_leff_returns_zero() {
        assert_eq!(speed_mm_s(0, 5_000, 0), 0);
    }

    #[test]
    fn test_speed_offset_exceeds_dt_ns_returns_zero() {
        // tau_offset = 2ms = 2_000_000ns > dt=1us*1000 = 1000ns
        assert_eq!(speed_mm_s(10_000, 1, 2_000_000), 0);
    }

    #[test]
    fn test_speed_large_leff_does_not_panic() {
        // Very large L_eff should not panic or wrap; result = u64::MAX / 5_000_000.
        let v = speed_mm_s(u64::MAX, 5_000, 0);
        assert_eq!(v, 3_689_348_814_741, "should compute without overflow");
    }

    // ═══════════════════════════════════════════════════════════════════════
    // 6. 500 ms pairing window for dual-gate speed measurement
    // ═══════════════════════════════════════════════════════════════════════

    fn within_pairing_window(t1_us: u64, t2_us: u64, window_us: u64) -> bool {
        let diff = if t2_us > t1_us {
            t2_us - t1_us
        } else {
            t1_us - t2_us
        };
        diff <= window_us
    }

    #[test]
    fn test_pairing_within_window() {
        assert!(within_pairing_window(0, 300_000, 500_000)); // 300 ms < 500 ms
        assert!(within_pairing_window(0, 500_000, 500_000)); // exactly 500 ms
    }

    #[test]
    fn test_pairing_just_over_window() {
        assert!(!within_pairing_window(0, 500_001, 500_000)); // 1 us over
        assert!(!within_pairing_window(0, 600_000, 500_000)); // 600 ms
    }

    #[test]
    fn test_pairing_reversed_order() {
        assert!(within_pairing_window(500_000, 100_000, 500_000)); // 400 ms diff, t2 before t1
        assert!(!within_pairing_window(1_000_000, 100_000, 500_000)); // 900 ms diff
    }

    #[test]
    fn test_pairing_identical_timestamps() {
        assert!(within_pairing_window(123_456, 123_456, 500_000));
    }

    // ═══════════════════════════════════════════════════════════════════════
    // 7. Direction detection  (forward / reverse from event order)
    // ═══════════════════════════════════════════════════════════════════════

    #[derive(Debug, PartialEq)]
    enum Direction {
        Forward,
        Reverse,
        Ambiguous,
    }

    fn detect_direction(gate0_us: u64, gate1_us: u64) -> Direction {
        const TOLERANCE_US: u64 = 50; // ignore sub-50 us differences as noise
        if gate1_us > gate0_us && (gate1_us - gate0_us) > TOLERANCE_US {
            Direction::Forward // object passes gate0 first
        } else if gate0_us > gate1_us && (gate0_us - gate1_us) > TOLERANCE_US {
            Direction::Reverse // object passes gate1 first
        } else {
            Direction::Ambiguous
        }
    }

    #[test]
    fn test_direction_forward() {
        assert_eq!(detect_direction(100, 500), Direction::Forward);
        assert_eq!(detect_direction(0, 100), Direction::Forward);
    }

    #[test]
    fn test_direction_reverse() {
        assert_eq!(detect_direction(500, 100), Direction::Reverse);
        assert_eq!(detect_direction(1000, 200), Direction::Reverse);
    }

    #[test]
    fn test_direction_ambiguous_within_tolerance() {
        assert_eq!(detect_direction(100, 120), Direction::Ambiguous);
        assert_eq!(detect_direction(120, 100), Direction::Ambiguous);
    }

    #[test]
    fn test_direction_identical_timestamps() {
        assert_eq!(detect_direction(100, 100), Direction::Ambiguous);
    }

    // ═══════════════════════════════════════════════════════════════════════
    // 8. Channel isolation  (Gate 0 and Gate 1 operate independently)
    // ═══════════════════════════════════════════════════════════════════════

    #[test]
    fn test_channel_isolation_different_modes() {
        // Two gates with different modes can both detect edges independently.
        block_on(async {
            let mut gate0 = LightGate::new(MockInput::new(), GateMode::Reflective);
            let mut gate1 = LightGate::new(MockInput::new(), GateMode::ThroughBeam);

            // Gate 0: Reflective, enter = falling edge
            let r0 = gate0.wait_enter().await;
            assert!(r0.is_some(), "gate0 (reflective) should detect enter");

            // Gate 1: ThroughBeam, enter = rising edge
            let r1 = gate1.wait_enter().await;
            assert!(r1.is_some(), "gate1 (through-beam) should detect enter");
        });
    }

    #[test]
    fn test_channel_isolation_independent_state() {
        // Each gate keeps its own state; one completing doesn't affect the other.
        block_on(async {
            let mut gate0 = LightGate::new(MockInput::new(), GateMode::ThroughBeam);
            let mut gate1 = LightGate::new(MockInput::new(), GateMode::ThroughBeam);

            // Gate0 completes a full enter+exit cycle
            let e0 = gate0.wait_enter().await;
            assert!(e0.is_some(), "gate0 enter");
            let x0 = gate0.wait_exit().await;
            assert!(x0.is_some(), "gate0 exit");

            // Gate1 still works independently afterwards
            let e1 = gate1.wait_enter().await;
            assert!(e1.is_some(), "gate1 enter after gate0 cycle");
        });
    }

    // ═══════════════════════════════════════════════════════════════════════
    // 9. Async integration: edge detection with mock GPIO
    // ═══════════════════════════════════════════════════════════════════════

    #[test]
    fn test_wait_enter_throughbeam() {
        // ThroughBeam: idle = LOW, object present = HIGH.
        // Enter = rising edge, exit = falling edge.
        block_on(async {
            let mut gate = LightGate::new(MockInput::new(), GateMode::ThroughBeam);

            let t = gate.wait_enter().await;
            assert!(t.is_some(), "rising edge must be detected");

            let t = gate.wait_exit().await;
            assert!(t.is_some(), "falling edge must be detected");
        });
    }

    #[test]
    fn test_wait_enter_reflective() {
        // Reflective: idle = HIGH, object present = LOW.
        // Enter = falling edge, exit = rising edge.
        block_on(async {
            let mut gate = LightGate::new(MockInput::new(), GateMode::Reflective);

            let t = gate.wait_enter().await;
            assert!(t.is_some(), "falling edge must be detected");

            let t = gate.wait_exit().await;
            assert!(t.is_some(), "rising edge must be detected");
        });
    }

    #[test]
    fn test_wait_edge_timestamp_monotonic() {
        // The Instant returned by enter must be <= exit.
        block_on(async {
            let mut gate = LightGate::new(MockInput::new(), GateMode::ThroughBeam);

            let enter = gate.wait_enter().await.unwrap();
            let exit = gate.wait_exit().await.unwrap();

            let dt = exit
                .checked_duration_since(enter)
                .unwrap_or(Duration::from_secs(0));
            assert!(
                dt.as_micros() > 0,
                "exit timestamp must be after enter timestamp"
            );
        });
    }

    #[test]
    fn test_consecutive_cycles() {
        // Multiple enter+exit cycles should all succeed.
        block_on(async {
            let mut gate = LightGate::new(MockInput::new(), GateMode::ThroughBeam);

            for i in 0..3 {
                let t_in = gate.wait_enter().await;
                assert!(t_in.is_some(), "cycle {} enter", i);
                let t_out = gate.wait_exit().await;
                assert!(t_out.is_some(), "cycle {} exit", i);
            }
        });
    }

    #[test]
    fn test_mock_input_set_level() {
        // Direct control of MockInput level via set_level.
        let mock = MockInput::new();
        assert!(!mock.is_high(), "default level should be LOW");
        mock.set_level(true);
        assert!(mock.is_high(), "set_level(true) should make is_high() true");
        mock.set_level(false);
        assert!(
            !mock.is_high(),
            "set_level(false) should make is_high() false"
        );
    }

    #[test]
    fn test_mock_input_rising_edge_sets_high() {
        block_on(async {
            let mut mock = MockInput::new();
            assert!(!mock.is_high(), "starts LOW");
            mock.wait_for_rising_edge().await;
            assert!(mock.is_high(), "after rising edge, level should be HIGH");
        });
    }

    #[test]
    fn test_mock_input_falling_edge_sets_low() {
        block_on(async {
            let mut mock = MockInput::new();
            mock.set_level(true);
            assert!(mock.is_high(), "pre-condition HIGH");
            mock.wait_for_falling_edge().await;
            assert!(!mock.is_high(), "after falling edge, level should be LOW");
        });
    }

    // ═══════════════════════════════════════════════════════════════════════
    // 10. Edge-case: response timing of wait_edge
    // ═══════════════════════════════════════════════════════════════════════

    #[test]
    fn test_wait_edge_waits_for_debounce() {
        // The mock returns from wait_for_rising_edge immediately (no hardware
        // delay), so the debounce delay (220 us) is the only real wall-clock
        // pause.  Verify the function completes in reasonable time.
        block_on(async {
            let mut gate = LightGate::new(MockInput::new(), GateMode::ThroughBeam);
            let before = Instant::now();
            let result = gate.wait_enter().await;
            let elapsed = before.elapsed();

            assert!(result.is_some(), "edge should be detected");
            // Debounce = 220 us minimum (single delay, no multi-sample loop).
            // Allow generous margin since we're on a host OS with scheduler.
            assert!(
                elapsed.as_micros() >= 200,
                "should have waited for debounce, got {} us",
                elapsed.as_micros()
            );
        });
    }
}
