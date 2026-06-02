//! 光电门核心：门状态 + 采样逻辑

use core::sync::atomic::Ordering;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use esp_hal::gpio::Input;

use crate::GATE_ALIVE;

/// 边沿等待超时：10 秒无物体通过则重试（须 << MWDT 25s 超时）
const EDGE_TIMEOUT: Duration = Duration::from_secs(10);
/// 边沿去噪延时（微秒）：等待电平稳定后再采样验证。
/// 1cm 物体 @ 3m/s → dt ≈ 3333µs，220µs 约占 6.6%，误差在可接受范围。
/// 如需要更短的物体 / 更高速度，可适当降低此值。
const EDGE_DEBOUNCE_US: u64 = 220;
/// 去抖后重读次数：连续 N 次读取均匹配预期电平才算稳定
const EDGE_CONFIRM_SAMPLES: u32 = 5;
/// 每次重读间隔（微秒）
const EDGE_CONFIRM_INTERVAL_US: u64 = 20;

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

// ── LED 命令信箱 ────────────────────────────────────────────────────────

/// LED actor 支持的命令
#[derive(Clone, Copy, PartialEq, Eq)]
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
pub type SpeedQueue = Channel<CriticalSectionRawMutex, SpeedQueueElement, 4>;

// ── 光电门 ──────────────────────────────────────────────────────────────

/// 光电门传感器类型
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GateMode {
    /// 反射式（FC-52）：无物体 = HIGH，遮挡 = LOW
    Reflective,
    /// 对射式：无物体 = LOW，遮挡 = HIGH
    ThroughBeam,
}

/// 单路光电门（传感器 + 防抖 + 采样循环）
pub struct LightGate {
    sensor: Input<'static>,
    mode: GateMode,
}

impl LightGate {
    /// 创建一路光电门。
    ///
    /// - `sensor`：已配置为输入（建议内部上拉）的 GPIO 引脚
    /// - `mode`：[`GateMode::ThroughBeam`] 或 [`GateMode::Reflective`]，
    ///   决定进入和离开时各等待哪个边沿
    pub fn new(sensor: Input<'static>, mode: GateMode) -> Self {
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
                // 去噪 + 验证：等待信号稳定后多次采样确认电平未弹回
                Timer::after(Duration::from_micros(EDGE_DEBOUNCE_US)).await;

                let expected_level_high = !expect_falling; // rising → 稳定后应为 HIGH
                let mut stable = true;
                for _ in 0..EDGE_CONFIRM_SAMPLES {
                    if self.sensor.is_high() != expected_level_high {
                        stable = false;
                        break;
                    }
                    Timer::after(Duration::from_micros(EDGE_CONFIRM_INTERVAL_US)).await;
                }

                if stable {
                    Some(t)
                } else {
                    esp_println::println!("[gate] edge glitch detected, ignoring");
                    None
                }
            }
            Err(_) => {
                esp_println::println!("[gate] edge wait timeout, resetting...");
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
    pub async fn run(
        mut self,
        gate_id: usize,
        led_mailbox: &LedMailbox,
        speed_queue: &SpeedQueue,
    ) {
        esp_println::println!("[gate-{}] started.", gate_id);

        loop {
            GATE_ALIVE.fetch_add(1, Ordering::Relaxed);

            // ── 物体进入 ──
            let Some(t_enter) = self.wait_enter().await else { continue; };
            // LED 状态用 try_send，避免信箱满时阻塞 gate 检测导致退出边沿丢失
            if led_mailbox
                .try_send(LedCommand::GateState(gate_id, GateState::Blocked))
                .is_err()
            {
                esp_println::println!("[gate-{}] LED mailbox full, dropping Blocked", gate_id);
            }

            // ── 物体离开 ──
            let Some(t_exit) = self.wait_exit().await else { continue; };
            if led_mailbox
                .try_send(LedCommand::GateState(gate_id, GateState::JustCompleted))
                .is_err()
            {
                esp_println::println!("[gate-{}] LED mailbox full, dropping JustCompleted", gate_id);
            }

            // 推送测速事件（队列满则丢弃，防背压阻塞门检测）
            if speed_queue.try_send((gate_id, t_enter, t_exit)).is_err() {
                esp_println::println!("[gate-{}] speed queue full, dropping event", gate_id);
            }

            // 展示结果色，然后恢复待测
            Timer::after(Duration::from_millis(50)).await;
            if led_mailbox
                .try_send(LedCommand::GateState(gate_id, GateState::Idle))
                .is_err()
            {
                esp_println::println!("[gate-{}] LED mailbox full, dropping Idle", gate_id);
            }
        }
    }
}
