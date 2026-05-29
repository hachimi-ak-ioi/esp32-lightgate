#![no_std]

use embassy_time::{Duration, Instant, Timer};
use esp_hal::gpio::Input;

/// 单路光电门
///
/// 封装 FC-51/FC-52 红外传感器的边沿检测和防抖逻辑。
/// 每路光电门拥有独立的 `Input` 引脚，可分别实例化。
pub struct LightGate {
    sensor: Input<'static>,
}

impl LightGate {
    /// 从已配置的 `Input` 引脚创建光电门。
    ///
    /// `sensor` 必须已设置合适的 Pull（通常 `Pull::Up`）。
    pub fn new(sensor: Input<'static>) -> Self {
        Self { sensor }
    }

    /// 等待物体进入光闸（下降沿），返回进站时间戳。
    ///
    /// 内部含 1.5ms 防抖：唤醒后瞬间掐表，再延迟过滤机械抖动。
    pub async fn wait_enter(&mut self) -> Instant {
        self.sensor.wait_for_falling_edge().await;
        let t = Instant::now();
        Timer::after(Duration::from_micros(1500)).await;
        t
    }

    /// 等待物体离开光闸（上升沿），返回出站时间戳。
    ///
    /// 内部含 1.5ms 防抖。
    pub async fn wait_exit(&mut self) -> Instant {
        self.sensor.wait_for_rising_edge().await;
        let t = Instant::now();
        Timer::after(Duration::from_micros(1500)).await;
        t
    }

    /// 完整的一次通过：进站 + 出站，返回 `(t_enter, t_exit)`。
    pub async fn wait_passage(&mut self) -> (Instant, Instant) {
        let t_enter = self.wait_enter().await;
        let t_exit = self.wait_exit().await;
        (t_enter, t_exit)
    }
}
