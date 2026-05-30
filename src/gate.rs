//! 光电门核心：门状态 + 采样逻辑

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::gpio::Input;

// ── 门状态 ──────────────────────────────────────────────────────────────

/// 单路光电门的状态
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GateState {
    /// 待测（绿灯）
    Idle,
    /// 遮挡中（红灯）
    Blocked,
    /// 刚出站，等待复位（蓝灯）
    JustCompleted,
}

/// 根据多路门状态，按优先级计算复合 LED 颜色
///
/// 优先级：JustCompleted > Blocked > Idle
pub fn composite_led_color(states: &[GateState]) -> (u8, u8, u8) {
    if states.iter().any(|s| *s == GateState::JustCompleted) {
        return (0, 0, 128);
    }
    if states.iter().any(|s| *s == GateState::Blocked) {
        return (128, 0, 0);
    }
    (0, 20, 0)
}

// ── 队列元素类型 ─────────────────────────────────────────────────────────

/// 状态更新队列元素：(gate_id, state)
pub type StateQueueElement = (usize, GateState);
/// 测速队列元素：(gate_id, t_enter, t_exit)
pub type SpeedQueueElement = (usize, Instant, Instant);

/// 状态更新队列
pub type StateQueue = Channel<CriticalSectionRawMutex, StateQueueElement, 8>;
/// 测速队列
pub type SpeedQueue = Channel<CriticalSectionRawMutex, SpeedQueueElement, 4>;

// ── 光电门 ──────────────────────────────────────────────────────────────

/// 单路光电门（传感器 + 防抖 + 采样循环）
pub struct LightGate {
    sensor: Input<'static>,
}

impl LightGate {
    pub fn new(sensor: Input<'static>) -> Self {
        Self { sensor }
    }

    pub async fn wait_enter(&mut self) -> Instant {
        self.sensor.wait_for_falling_edge().await;
        let t = Instant::now();
        Timer::after(Duration::from_micros(1500)).await;
        t
    }

    pub async fn wait_exit(&mut self) -> Instant {
        self.sensor.wait_for_rising_edge().await;
        let t = Instant::now();
        Timer::after(Duration::from_micros(1500)).await;
        t
    }

    /// 运行完整光电门采样循环。
    ///
    /// 阻塞当前任务，持续发送状态更新到 `state_queue` 和测速事件到 `speed_queue`。
    pub async fn run(
        mut self,
        gate_id: usize,
        state_queue: &StateQueue,
        speed_queue: &SpeedQueue,
    ) {
        esp_println::println!("[gate-{}] started.", gate_id);

        loop {
            // ── 物体进入 ──
            let t_enter = self.wait_enter().await;
            state_queue.send((gate_id, GateState::Blocked)).await;

            // ── 物体离开 ──
            let t_exit = self.wait_exit().await;
            state_queue.send((gate_id, GateState::JustCompleted)).await;

            // 推送测速事件
            speed_queue.send((gate_id, t_enter, t_exit)).await;

            // 展示结果色，然后恢复待测
            Timer::after(Duration::from_millis(200)).await;
            state_queue.send((gate_id, GateState::Idle)).await;
        }
    }
}
