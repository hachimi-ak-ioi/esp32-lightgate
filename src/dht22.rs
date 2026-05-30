//! DHT22 温湿度传感器（GPIO 位碰撞驱动）

use embassy_time::{Duration, Instant, Timer};
use esp_hal::gpio::{Flex, Level};

/// 读取超时（微秒）
const TIMEOUT_US: u64 = 200;
/// 位碰撞参考：高脉冲 > 50μs 判为 1（DHT22 规格：0=26~28μs, 1=70μs）
const HIGH_THRESH_US: u64 = 50;

/// DHT22 错误
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Error {
    /// 传感器未应答（无连接或损坏）
    NoResponse,
    /// 读取超时
    Timeout,
    /// 校验和不匹配
    Checksum { expected: u8, actual: u8 },
}

/// DHT22 温湿度传感器
pub struct Dht22 {
    pin: Flex<'static>,
}

impl Dht22 {
    /// 从 GPIO 引脚创建 DHT22 实例。
    ///
    /// `pin` 必须已外部 4.7kΩ 上拉到 3.3V。
    pub fn new(pin: Flex<'static>) -> Self {
        Self { pin }
    }

    /// 读取一次温湿度。
    ///
    /// 返回 `(relative_humidity, temperature_celsius)`，精度 x10（例：245 = 24.5°C）。
    pub async fn read(&mut self) -> Result<(u16, i16), Error> {
        // ── 1. 主机触发（可异步等待）──────────────────────────────
        self.pin.set_output_enable(true);
        self.pin.set_level(Level::Low);
        self.pin.set_input_enable(false);
        Timer::after(Duration::from_millis(2)).await;

        // 释放总线（进入高阻态，外部上拉电阻拉高总线）
        self.pin.set_output_enable(false);
        self.pin.set_input_enable(true);

        // ⚠️ 进入时序关键区，不能再调用任何 `.await`

        // ── 2. 等待传感器握手应答信号 ──────────────────────────────
        // 等待传感器拉低总线（80μs 低电平）
        if !self.wait_for_level(false, TIMEOUT_US) {
            return Err(Error::NoResponse);
        }
        // 等待传感器拉高总线（80μs 高电平）
        if !self.wait_for_level(true, TIMEOUT_US) {
            return Err(Error::NoResponse);
        }
        // 等待传感器再次拉低（第一位数据的 50μs 低电平开始）
        if !self.wait_for_level(false, TIMEOUT_US) {
            return Err(Error::NoResponse);
        }

        // ── 3. 读取 40 bit 数据 ───────────────────────────────
        let mut data = [0u8; 5];
        for byte in &mut data {
            for _ in 0..8 {
                // 等待低电平结束（高电平开始，测量宽度）
                if !self.wait_for_level(true, TIMEOUT_US) {
                    return Err(Error::Timeout);
                }
                let start = Instant::now();
                if !self.wait_for_level(false, TIMEOUT_US) {
                    return Err(Error::Timeout);
                }
                let dt = (Instant::now() - start).as_micros();
                *byte = (*byte << 1) | if dt > HIGH_THRESH_US { 1 } else { 0 };
            }
        }

        // ── 4. 校验和 ──────────────────────────────────────────
        let checksum = data[..4].iter().fold(0u8, |s, v| s.wrapping_add(*v));
        if checksum != data[4] {
            return Err(Error::Checksum {
                expected: checksum,
                actual: data[4],
            });
        }

        // ── 5. 数据解码 ──────────────────────────────────────────
        let rh = u16::from_be_bytes([data[0], data[1]]);
        let t_high = data[2];
        let t_low = data[3];
        let negative = (t_high & 0x80) != 0;
        let abs_temp = (((t_high & 0x7F) as u16) << 8 | t_low as u16) as i16;
        let temp = if negative { -abs_temp } else { abs_temp };

        Ok((rh, temp))
    }

    /// 自旋等待引脚变为指定电平（同步，微秒级精度）。
    /// 阻塞期间不会 yield，确保 DHT22 时序关键区不被打断。
    fn wait_for_level(&mut self, wait_high: bool, timeout_us: u64) -> bool {
        let deadline = Instant::now() + Duration::from_micros(timeout_us);
        loop {
            if self.pin.is_high() == wait_high {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
        }
    }
}
