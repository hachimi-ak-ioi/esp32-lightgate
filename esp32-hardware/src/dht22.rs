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
    /// 拆分为两步：`parse_bits()` 从脉冲中提取 40bit，`validate()` 做校验和+量程检查。
    fn parse_pulses(&self, pulses: &[PulseCode]) -> Result<(u16, i16), Error> {
        let data = Self::parse_bits(pulses, self.ticks_per_us)?;
        Self::validate(data)
    }

    /// 从 RMT PulseCode 序列中提取 40 bit 数据。
    ///
    /// 一个 DHT22 数据位 = 50µs 低电平 + 26µs（'0'）或 70µs（'1'）高电平，
    /// 对应的 RMT PulseCode 包含两个连续电平区间。由于 RMT 启动采样的初始电平
    /// 可能为 HIGH 或 LOW，相位会随机偏移，导致：
    /// - `(Low, 50, High, 26)`: length1 是 50µs 锚点，length2 是数据
    /// - `(High, 26, Low, 50)`: length1 是数据，length2 是 50µs 锚点
    ///
    /// 解析策略：动态识别 50µs 锚点，取另一个区间作为数据位值。
    fn parse_bits(pulses: &[PulseCode], tp: u16) -> Result<[u8; 5], Error> {
        let bit_thresh = 50 * tp;
        let anchor_range = 15 * tp;

        let mut data = [0u8; 5];
        let mut bit_idx = 0;

        for code in pulses {
            let len1 = code.length1();
            let len2 = code.length2();

            if len1 == 0 || len2 == 0 || code.level1() == code.level2() {
                continue;
            }

            let data_dur = if len1.abs_diff(50 * tp) <= anchor_range {
                len2
            } else if len2.abs_diff(50 * tp) <= anchor_range {
                len1
            } else {
                continue;
            };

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

        Ok(data)
    }

    /// 校验和验证 + 物理量程检查 + 温湿度解码。
    fn validate(data: [u8; 5]) -> Result<(u16, i16), Error> {
        let checksum = data[..4].iter().fold(0u8, |s, v| s.wrapping_add(*v));
        if checksum != data[4] {
            return Err(Error::Checksum {
                expected: checksum,
                actual: data[4],
            });
        }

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

#[cfg(test)]
mod tests {
    use super::*;
    use esp_hal::gpio::Level;

    // ── Test helpers ─────────────────────────────────────────

    /// Generate standard-phase PulseCodes from 5 bytes.
    /// Each bit: (Low, 50µs, High, data_dur) — anchor first.
    fn bytes_to_pulses(data: &[u8; 5], tp: u16) -> [PulseCode; 40] {
        let mut pulses = [PulseCode::default(); 40];
        for (i, &byte) in data.iter().enumerate() {
            for bit in 0..8 {
                let is_one = (byte >> (7 - bit)) & 1 == 1;
                let data_dur = if is_one { 70 * tp } else { 26 * tp };
                pulses[i * 8 + bit] =
                    PulseCode::new(Level::Low, 50 * tp, Level::High, data_dur);
            }
        }
        pulses
    }

    /// Generate reversed-phase PulseCodes from 5 bytes.
    /// Each bit: (High, data_dur, Low, 50µs) — data first, anchor second.
    fn bytes_to_pulses_reversed(data: &[u8; 5], tp: u16) -> [PulseCode; 40] {
        let mut pulses = [PulseCode::default(); 40];
        for (i, &byte) in data.iter().enumerate() {
            for bit in 0..8 {
                let is_one = (byte >> (7 - bit)) & 1 == 1;
                let data_dur = if is_one { 70 * tp } else { 26 * tp };
                pulses[i * 8 + bit] =
                    PulseCode::new(Level::High, data_dur, Level::Low, 50 * tp);
            }
        }
        pulses
    }

    // ── validate() tests ─────────────────────────────────────

    #[test]
    fn test_validate_normal_values() {
        // 50.0% RH, +25.0 C
        let data = [0x01, 0xF4, 0x00, 0xFA, 0xEF];
        assert_eq!(Dht22::validate(data), Ok((500, 250)));
    }

    #[test]
    fn test_validate_negative_temperature() {
        // 30.5% RH, -10.5 C
        let data = [0x01, 0x31, 0x80, 0x69, 0x1B];
        assert_eq!(Dht22::validate(data), Ok((305, -105)));
    }

    #[test]
    fn test_validate_zero_values() {
        // 0.0% RH, 0.0 C
        let data = [0x00, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(Dht22::validate(data), Ok((0, 0)));
    }

    #[test]
    fn test_validate_upper_boundary() {
        // 100.0% RH, +80.0 C — both at RH_MAX / TEMP_MAX
        let data = [0x03, 0xE8, 0x03, 0x20, 0x0E];
        assert_eq!(Dht22::validate(data), Ok((1000, 800)));
    }

    #[test]
    fn test_validate_lower_boundary() {
        // 0.0% RH, -40.0 C — at TEMP_MIN
        let data = [0x00, 0x00, 0x81, 0x90, 0x11];
        assert_eq!(Dht22::validate(data), Ok((0, -400)));
    }

    #[test]
    fn test_validate_checksum_mismatch() {
        // Frame for 50.0%/25.0C but with corrupted checksum
        let data = [0x01, 0xF4, 0x00, 0xFA, 0x00];
        assert_eq!(
            Dht22::validate(data),
            Err(Error::Checksum {
                expected: 0xEF,
                actual: 0x00
            })
        );
    }

    #[test]
    fn test_validate_humidity_out_of_range() {
        // 100.1% RH > RH_MAX (1000)
        let data = [0x03, 0xE9, 0x00, 0x00, 0xEC];
        assert_eq!(
            Dht22::validate(data),
            Err(Error::OutOfRange {
                field: "rh",
                value: 1001
            })
        );
    }

    #[test]
    fn test_validate_temp_below_min() {
        // -41.0 C < TEMP_MIN (-400)
        let data = [0x00, 0x00, 0x81, 0x9A, 0x1B];
        assert_eq!(
            Dht22::validate(data),
            Err(Error::OutOfRange {
                field: "temp",
                value: -410
            })
        );
    }

    #[test]
    fn test_validate_temp_above_max() {
        // +80.1 C > TEMP_MAX (800)
        let data = [0x00, 0x00, 0x03, 0x21, 0x24];
        assert_eq!(
            Dht22::validate(data),
            Err(Error::OutOfRange {
                field: "temp",
                value: 801
            })
        );
    }

    #[test]
    fn test_validate_all_ones_triggers_out_of_range() {
        // All 40 bits = 1 => RH = 65535 >> RH_MAX
        let data = [0xFF, 0xFF, 0xFF, 0xFF, 0xFC];
        assert_eq!(
            Dht22::validate(data),
            Err(Error::OutOfRange {
                field: "rh",
                value: 65535
            })
        );
    }

    // ── parse_bits() tests ───────────────────────────────────

    #[test]
    fn test_parse_bits_normal_frame() {
        let data = [0x01, 0xF4, 0x00, 0xFA, 0xEF];
        let pulses = bytes_to_pulses(&data, 1);
        assert_eq!(Dht22::parse_bits(&pulses, 1), Ok(data));
    }

    #[test]
    fn test_parse_bits_phase_reversed() {
        // Anchor in position 2 (reversed phase) — must still decode correctly
        let data = [0x01, 0xF4, 0x00, 0xFA, 0xEF];
        let pulses = bytes_to_pulses_reversed(&data, 1);
        assert_eq!(Dht22::parse_bits(&pulses, 1), Ok(data));
    }

    #[test]
    fn test_parse_bits_all_zeros() {
        let data = [0x00, 0x00, 0x00, 0x00, 0x00];
        let pulses = bytes_to_pulses(&data, 1);
        assert_eq!(Dht22::parse_bits(&pulses, 1), Ok(data));
    }

    #[test]
    fn test_parse_bits_all_ones() {
        let data = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
        let pulses = bytes_to_pulses(&data, 1);
        assert_eq!(Dht22::parse_bits(&pulses, 1), Ok(data));
    }

    #[test]
    fn test_parse_bits_timeout_empty() {
        // No pulses at all → bit_idx stays 0 → Timeout
        assert_eq!(Dht22::parse_bits(&[], 1), Err(Error::Timeout));
    }

    #[test]
    fn test_parse_bits_timeout_partial_frame() {
        // Only 20 valid bits → bit_idx reaches 20, still < 40 → Timeout
        let mut pulses = [PulseCode::default(); 20];
        for p in &mut pulses {
            *p = PulseCode::new(Level::Low, 50, Level::High, 26);
        }
        assert_eq!(Dht22::parse_bits(&pulses, 1), Err(Error::Timeout));
    }

    #[test]
    fn test_parse_bits_skips_start_signal() {
        // Sensor start signal (80 µs low, 80 µs high) should be skipped,
        // only the 40 data bits are extracted.
        let data = [0x01, 0xF4, 0x00, 0xFA, 0xEF];
        let bits = bytes_to_pulses(&data, 1);
        let mut all = [PulseCode::default(); 42];
        all[0] = PulseCode::new(Level::Low, 80, Level::High, 80);
        all[1] = PulseCode::new(Level::Low, 80, Level::High, 80);
        all[2..].copy_from_slice(&bits);
        assert_eq!(Dht22::parse_bits(&all, 1), Ok(data));
    }

    #[test]
    fn test_parse_bits_skips_invalid_pulses() {
        // level1 == level2 → skipped
        let mut pulses = [PulseCode::default(); 40];
        for p in &mut pulses {
            *p = PulseCode::new(Level::Low, 50, Level::Low, 26);
        }
        assert_eq!(Dht22::parse_bits(&pulses, 1), Err(Error::Timeout));
    }

    #[test]
    fn test_parse_bits_skips_zero_length() {
        // len1 == 0 (default PulseCode) → skipped
        assert_eq!(
            Dht22::parse_bits(&[PulseCode::default(); 40], 1),
            Err(Error::Timeout)
        );
    }

    #[test]
    fn test_parse_bits_mixed_zero_one_bits() {
        // 20 zeros followed by 20 ones
        let mut pulses = [PulseCode::default(); 40];
        for (i, p) in pulses.iter_mut().enumerate() {
            let is_one = i >= 20;
            let data_dur = if is_one { 70 } else { 26 };
            *p = PulseCode::new(Level::Low, 50, Level::High, data_dur);
        }
        // Bits 0-19 = 0 → data[0]=0x00, data[1]=0x00
        // Bits 20-23 = 1 → data[2] nibbles: 0000_1111 = 0x0F
        // Bits 24-31 = 1 → data[3] = 0xFF
        // Bits 32-39 = 1 → data[4] = 0xFF
        assert_eq!(
            Dht22::parse_bits(&pulses, 1),
            Ok([0x00, 0x00, 0x0F, 0xFF, 0xFF])
        );
    }

    // ── Bit discrimination boundary tests ────────────────────

    #[test]
    fn test_bit_discrimination_at_threshold_is_zero() {
        // data_dur == 50 (equal to bit_thresh) → '0'
        let mut pulses = [PulseCode::default(); 40];
        for p in &mut pulses {
            *p = PulseCode::new(Level::Low, 50, Level::High, 50);
        }
        assert_eq!(Dht22::parse_bits(&pulses, 1), Ok([0x00; 5]));
    }

    #[test]
    fn test_bit_discrimination_just_above_threshold_is_one() {
        // data_dur == 51 (> bit_thresh) → '1'
        let mut pulses = [PulseCode::default(); 40];
        for p in &mut pulses {
            *p = PulseCode::new(Level::Low, 50, Level::High, 51);
        }
        assert_eq!(Dht22::parse_bits(&pulses, 1), Ok([0xFF; 5]));
    }

    #[test]
    fn test_data_duration_low_boundary() {
        // data_dur == 15 (>= 15) → kept, decoded as '0'
        let mut pulses = [PulseCode::default(); 40];
        for p in &mut pulses {
            *p = PulseCode::new(Level::Low, 50, Level::High, 15);
        }
        assert_eq!(Dht22::parse_bits(&pulses, 1), Ok([0x00; 5]));
    }

    #[test]
    fn test_data_duration_just_below_low_boundary() {
        // data_dur == 14 (< 15) → filtered → Timeout
        let mut pulses = [PulseCode::default(); 40];
        for p in &mut pulses {
            *p = PulseCode::new(Level::Low, 50, Level::High, 14);
        }
        assert_eq!(Dht22::parse_bits(&pulses, 1), Err(Error::Timeout));
    }

    #[test]
    fn test_data_duration_high_boundary() {
        // data_dur == 75 (<= 75) → kept, decoded as '1'
        let mut pulses = [PulseCode::default(); 40];
        for p in &mut pulses {
            *p = PulseCode::new(Level::Low, 50, Level::High, 75);
        }
        assert_eq!(Dht22::parse_bits(&pulses, 1), Ok([0xFF; 5]));
    }

    #[test]
    fn test_data_duration_just_above_high_boundary() {
        // data_dur == 76 (> 75) → filtered → Timeout
        let mut pulses = [PulseCode::default(); 40];
        for p in &mut pulses {
            *p = PulseCode::new(Level::Low, 50, Level::High, 76);
        }
        assert_eq!(Dht22::parse_bits(&pulses, 1), Err(Error::Timeout));
    }

    // ── Anchor tolerance tests ───────────────────────────────

    #[test]
    fn test_anchor_at_low_tolerance_edge() {
        // Anchor = 35 µs (50 - 15, within ±15 µs tolerance)
        let mut pulses = [PulseCode::default(); 40];
        for p in &mut pulses {
            *p = PulseCode::new(Level::Low, 35, Level::High, 26);
        }
        assert_eq!(Dht22::parse_bits(&pulses, 1), Ok([0x00; 5]));
    }

    #[test]
    fn test_anchor_at_high_tolerance_edge() {
        // Anchor = 65 µs (50 + 15, within ±15 µs tolerance)
        let mut pulses = [PulseCode::default(); 40];
        for p in &mut pulses {
            *p = PulseCode::new(Level::Low, 65, Level::High, 70);
        }
        assert_eq!(Dht22::parse_bits(&pulses, 1), Ok([0xFF; 5]));
    }

    #[test]
    fn test_anchor_below_tolerance_skipped() {
        // Anchor = 34 µs (50 - 16, outside ±15 µs tolerance) → skipped → Timeout
        let mut pulses = [PulseCode::default(); 40];
        for p in &mut pulses {
            *p = PulseCode::new(Level::Low, 34, Level::High, 26);
        }
        assert_eq!(Dht22::parse_bits(&pulses, 1), Err(Error::Timeout));
    }

    #[test]
    fn test_anchor_above_tolerance_skipped() {
        // Anchor = 66 µs (50 + 16, outside ±15 µs tolerance) → skipped → Timeout
        let mut pulses = [PulseCode::default(); 40];
        for p in &mut pulses {
            *p = PulseCode::new(Level::Low, 66, Level::High, 70);
        }
        assert_eq!(Dht22::parse_bits(&pulses, 1), Err(Error::Timeout));
    }

    // ── ticks_per_us scaling tests ───────────────────────────

    #[test]
    fn test_parse_bits_with_tp_2() {
        // ticks_per_us = 2 → all durations doubled
        let data = [0x01, 0xF4, 0x00, 0xFA, 0xEF];
        let pulses = bytes_to_pulses(&data, 2);
        assert_eq!(Dht22::parse_bits(&pulses, 2), Ok(data));
    }

    // ── End-to-end parse_pulses via unsafe Dht22 construction ─

    /// Build a Dht22 whose `rx_channel` is zeroed and never used.
    /// Safe only for calling `parse_pulses` / `parse_bits` which
    /// do not access `rx_channel`. The returned value must not be
    /// allowed to run Drop (use `ManuallyDrop`).
    ///
    /// # Safety
    ///
    /// The returned Dht22 has a zeroed rx_channel and MUST NOT be
    /// used for actual I/O. Wrap in `ManuallyDrop` to prevent Drop.
    unsafe fn dht22_no_hw(ticks_per_us: u16) -> core::mem::ManuallyDrop<Dht22> {
        // wrte ticks_per_us at its field offset within the struct.
        // Layout: [rx_channel .. S bytes] [pin: u8] [pad] [ticks_per_us: u16]
        let channel_size = core::mem::size_of::<RmtChannel>();
        let mut raw = core::mem::MaybeUninit::<Dht22>::zeroed();
        let base = raw.as_mut_ptr() as *mut u8;
        // pin field (offset = channel_size, size 1)
        base.add(channel_size).write(0);
        // ticks_per_us field — compute offset with u16 alignment
        let tp_offset = (channel_size + 1 + 1) & !1; // round up past pin byte to align 2
        *(base.add(tp_offset) as *mut u16) = ticks_per_us;
        core::mem::ManuallyDrop::new(raw.assume_init())
    }

    #[test]
    fn test_parse_pulses_integration() {
        // SAFETY: dht22_no_hw() provides a Dht22 with zeroed rx_channel.
        // We only call parse_pulses() which does not touch rx_channel.
        let dht22 = unsafe { dht22_no_hw(1) };
        let data = [0x01, 0xF4, 0x00, 0xFA, 0xEF];
        let pulses = bytes_to_pulses(&data, 1);
        let result = dht22.parse_pulses(&pulses);
        assert_eq!(result, Ok((500, 250)));
    }

    #[test]
    fn test_parse_pulses_negative_temp_integration() {
        let dht22 = unsafe { dht22_no_hw(1) };
        let data = [0x01, 0x31, 0x80, 0x69, 0x1B];
        let pulses = bytes_to_pulses(&data, 1);
        let result = dht22.parse_pulses(&pulses);
        assert_eq!(result, Ok((305, -105)));
    }

    #[test]
    fn test_parse_pulses_checksum_error_integration() {
        let dht22 = unsafe { dht22_no_hw(1) };
        let data = [0x01, 0xF4, 0x00, 0xFA, 0x00];
        let pulses = bytes_to_pulses(&data, 1);
        let result = dht22.parse_pulses(&pulses);
        assert_eq!(
            result,
            Err(Error::Checksum {
                expected: 0xEF,
                actual: 0x00
            })
        );
    }

    #[test]
    fn test_parse_pulses_timeout_integration() {
        let dht22 = unsafe { dht22_no_hw(1) };
        assert_eq!(
            dht22.parse_pulses(&[]),
            Err(Error::Timeout)
        );
    }
}
