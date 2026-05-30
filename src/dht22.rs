//! DHT22 温湿度传感器（RMT RX 硬件时序驱动）
//!
//! RMT 外设负责高精度脉冲捕获，彻底消除同步忙等待对 Embassy 调度器的阻塞。
//!
//! ## 协议简述
//! 1. 主机拉低总线 ≥1ms（触发信号）
//! 2. 主机释放总线，外部 4.7kΩ 上拉电阻拉高
//! 3. DHT22 应答：先拉低 80μs，再拉高 80μs
//! 4. 40 bit 数据，每位 = 50μs 低电平 + 26μs（'0'）或 70μs（'1'）高电平
//! 5. RMT RX 捕获全部 82+ 个电平跳变，解析出温湿度
//!
//! ## 时钟约定
//! 上层调用者在初始化时传入 `ticks_per_us`，驱动根据此值将所有时序阈值
//! 换算为 RMT 硬件时钟周期数。当前代码中预期 RMT 配置为 1 MHz
//!（80 MHz 源时钟 ÷ 80 分频），即 `ticks_per_us = 1`。

use embassy_time::{Duration, Timer};
use esp_hal::rmt::{Channel as RmtChannel, PulseCode, Rx};
use esp_hal::Async;

/// RMT 接收缓冲区（64 entry × 4 B = 256 B，刚好在栈限制内）。
/// DHT22 完整传输最多产生 1（同步高）+ 1（应答低）+ 1（应答高）+ 40 × 2（数据边沿）= 83 个电平区间，
/// 64 entry 绰绰有余。
const BUF_SIZE: usize = 64;

/// DHT22 有效量程
const TEMP_MIN: i16 = -400; // -40.0°C
const TEMP_MAX: i16 = 800; //  +80.0°C
const RH_MAX: u16 = 1000; // 100.0%

/// DHT22 错误
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Error {
    /// 传感器未应答（无连接或损坏）
    NoResponse,
    /// 超时（引脚无跳变或数据不完整）
    Timeout,
    /// 校验和不匹配
    Checksum { expected: u8, actual: u8 },
    /// 读数超出物理范围
    OutOfRange { field: &'static str, value: i32 },
}

/// DHT22 温湿度传感器（RMT RX 驱动）
pub struct Dht22 {
    rx_channel: RmtChannel<'static, Async, Rx>,
    /// GPIO 引脚号，用于触发阶段直接操作寄存器
    pin: u8,
    /// 1 μs 对应的 RMT tick 数。
    ///
    /// 由上层初始化时传入，所有时序阈值据此换算。
    /// 例：RMT 源时钟 80 MHz、通道分频 80、无额外 sclk 分频 → 1 tick = 1 μs → `ticks_per_us = 1`。
    ticks_per_us: u16,
}

impl Dht22 {
    /// 创建 DHT22 实例。
    ///
    /// `rx_channel` 必须已通过 [`with_pin()`] 连接到 DHT22 的数据引脚。
    /// `pin` 是该引脚的 GPIO 编号，用于触发阶段直接操作 GPIO 输出寄存器。
    /// `ticks_per_us` 是 1 μs 对应的 RMT 硬件 tick 数（由上层时钟配置决定）。
    pub fn new(rx_channel: RmtChannel<'static, Async, Rx>, pin: u8, ticks_per_us: u16) -> Self {
        Self {
            rx_channel,
            pin,
            ticks_per_us,
        }
    }

    /// 读取一次温湿度。
    ///
    /// 返回 `(relative_humidity, temperature_celsius)`，精度 x10（例：245 = 24.5°C）。
    pub async fn read(&mut self) -> Result<(u16, i16), Error> {
        // SAFETY: 本函数是唯一操作 DHT22 对应 GPIO 输出的代码。
        let gpio = unsafe { &*esp32c6::GPIO::PTR };
        let mask = 1u32 << self.pin;

        // ── 1. 拉低总线 2ms（触发信号）───────────────────────
        // SAFETY: w.bits() 写整个寄存器是安全的，因为只有我们操作此 pin。
        gpio.enable_w1ts().write(|w| unsafe { w.bits(mask) });
        gpio.out_w1tc().write(|w| unsafe { w.bits(mask) });
        // 等待 2ms（此处 yield，但总线被牢牢拉低，无竞争风险）
        Timer::after(Duration::from_millis(2)).await;
        // ↑ 此时总线仍为 LOW，DHT22 还未释放

        // ── 2. 准备 RMT 接收缓冲区 + 启动 RMT RX ────
        let mut buffer = [PulseCode::default(); BUF_SIZE];
        // 在总线 LOW 时启动 RMT RX—无跳变，RMT 不捕获
        let rx_fut = self.rx_channel.receive(&mut buffer);
        // ↑ RMT 硬件已开始监听，但总线 LOW 无边沿

        // ── 3. 释放总线（同步，不 yield）──────────────
        // RMT RX 已经在监听，释放后首个上升沿被完整捕获
        gpio.out_w1ts().write(|w| unsafe { w.bits(mask) });
        gpio.enable_w1tc().write(|w| unsafe { w.bits(mask) });
        // ↑ 总线 HIGH，DHT22 约 20-40µs 后开始应答，
        //   RMT 正在监听，从应答 LOW 到 40bit 数据全部捕获

        // ── 4. 等待 RMT 接收自然结束 ────────────────
        let received = rx_fut.await.map_err(|_| Error::Timeout)?;

        // ── 5. 解析脉冲 → 40 bit 数据 ──────────────
        self.parse_pulses(&buffer[..received])
    }

    /// 解析 DHT22 RMT 脉冲序列 → 40 bit 原始数据。
    ///
    /// 一个 DHT22 数据位 = 50µs 低电平 + 26µs（'0'）或 70µs（'1'）高电平，
    /// 对应的 RMT PulseCode 包含两个连续电平区间。由于 RMT 启动采样的初始电平
    /// 可能为 HIGH 或 LOW，相位会随机偏移，导致：
    /// - `(Low, 50, High, 26)`: length1 是 50µs 锚点，length2 是数据
    /// - `(High, 26, Low, 50)`: length1 是数据，length2 是 50µs 锚点
    ///
    /// 解析策略：动态识别 50µs 锚点，取另一个区间作为数据位值。
    fn parse_pulses(&self, pulses: &[PulseCode]) -> Result<(u16, i16), Error> {
        let tp = self.ticks_per_us;

        // 位判别阈值：50 µs 对应 ticks（区分 '0' ~26µs 和 '1' ~70µs）
        let bit_thresh = 50 * tp;
        // 50µs 锚点容忍范围：±15µs
        let anchor_range = 15 * tp;

        let mut data = [0u8; 5];
        let mut bit_idx = 0;

        for code in pulses {
            let len1 = code.length1();
            let len2 = code.length2();

            // 跳过结束标记或未发生电平翻转的噪声
            if len1 == 0 || len2 == 0 || code.level1() == code.level2() {
                continue;
            }

            // 动态识别：哪个区间是 ~50µs 的锚点，另一个就是数据
            let data_dur = if len1.abs_diff(50 * tp) <= anchor_range {
                len2 // len1 是锚点 → len2 是数据
            } else if len2.abs_diff(50 * tp) <= anchor_range {
                len1 // len2 是锚点 → len1 是数据
            } else {
                // 找不到 50µs 锚点 → 前导码(80+80)或杂波，跳过
                continue;
            };

            // 数据位值必须在 [15, 75] µs（'0' ~26, '1' ~70）
            if data_dur < 15 * tp || data_dur > 75 * tp {
                continue;
            }

            if bit_idx >= 40 {
                break;
            }

            data[bit_idx / 8] <<= 1;
            if data_dur > bit_thresh {
                data[bit_idx / 8] |= 1;
            }
            bit_idx += 1;
        }

        if bit_idx < 40 {
            return Err(Error::Timeout);
        }

        // ── 校验和 ──────────────────────────────────────────
        let checksum = data[..4]
            .iter()
            .fold(0u8, |s, v| s.wrapping_add(*v));
        if checksum != data[4] {
            return Err(Error::Checksum {
                expected: checksum,
                actual: data[4],
            });
        }

        // ── 数据解码 + 范围验证 ──────────────────────────
        let rh = u16::from_be_bytes([data[0], data[1]]);
        if rh > RH_MAX {
            return Err(Error::OutOfRange {
                field: "rh",
                value: rh as i32,
            });
        }

        let t_high = data[2] & 0x7F;
        let t_low = data[3];
        let negative = (data[2] & 0x80) != 0;
        let abs_temp = ((t_high as u16) << 8 | t_low as u16) as i16;
        let temp = if negative { -abs_temp } else { abs_temp };

        if temp < TEMP_MIN || temp > TEMP_MAX {
            return Err(Error::OutOfRange {
                field: "temp",
                value: temp as i32,
            });
        }

        Ok((rh, temp))
    }
}
