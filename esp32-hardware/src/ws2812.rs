//! WS2812 RGB LED 驱动（RMT 异步模式）

use esp_hal::gpio::Level;
use esp_hal::rmt::{Channel as RmtChannel, PulseCode, Tx};
use esp_hal::Async;

const BITS: usize = 24;
const PULSE_COUNT: usize = BITS + 1;

// ── 时序常量（RMT @ 80 MHz, 1 tick = 12.5 ns）─────────────────────────
const T0H: u16 = 28;
const T0L: u16 = 64;
const T1H: u16 = 56;
const T1L: u16 = 36;  // 450ns，WS2812 规格 300-600ns，原来的 48(600ns) 紧贴上限

// ── 颜色 ───────────────────────────────────────────────────────────────

/// RGB 颜色
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// 常用颜色常量
pub mod colors {
    use super::Rgb;

    pub const OFF:   Rgb = Rgb::new(0,   0,   0);
    pub const RED:   Rgb = Rgb::new(64,  0,   0);
    pub const GREEN: Rgb = Rgb::new(0,   64,  0);
    pub const BLUE:  Rgb = Rgb::new(0,   0,   64);
}

// ── LRU 缓存 ────────────────────────────────────────────────────────────

const CACHE_SIZE: usize = 3;

/// (颜色, 脉冲序列) 缓存条目
#[derive(Clone, Copy)]
struct CacheEntry {
    color: Rgb,
    pulses: [PulseCode; PULSE_COUNT],
}

/// 简单的写穿式 LRU 缓存。
///
/// 写命中时移条目到 slot 0，未命中时写入 slot 0 并右移淘汰最久。
struct PulsesCache {
    entries: [CacheEntry; CACHE_SIZE],
    count: usize,
    tick: u64,
    /// 每次命中/写入时递增，追踪条目新鲜度
    freshness: [u64; CACHE_SIZE],
}

impl PulsesCache {
    const fn new() -> Self {
        Self {
            entries: [
                CacheEntry { color: Rgb::new(0, 0, 0), pulses: [PulseCode::new(Level::High, 1, Level::Low, 1); PULSE_COUNT] },
                CacheEntry { color: Rgb::new(0, 0, 0), pulses: [PulseCode::new(Level::High, 1, Level::Low, 1); PULSE_COUNT] },
                CacheEntry { color: Rgb::new(0, 0, 0), pulses: [PulseCode::new(Level::High, 1, Level::Low, 1); PULSE_COUNT] },
            ],
            count: 0,
            tick: 0,
            freshness: [0; CACHE_SIZE],
        }
    }

    /// 查找颜色。命中则返回已编码脉冲（按值拷贝）并刷新 freshness。
    fn lookup(&mut self, color: Rgb) -> Option<[PulseCode; PULSE_COUNT]> {
        for i in 0..self.count {
            if self.entries[i].color == color {
                self.freshness[i] = self.tick;
                self.tick = self.tick.wrapping_add(1);
                return Some(self.entries[i].pulses);
            }
        }
        None
    }

    /// 写入缓存（淘汰最不新鲜的条目）。
    fn insert(&mut self, color: Rgb, pulses: &[PulseCode; PULSE_COUNT]) {
        if self.count < CACHE_SIZE {
            // 还有空位 → 直接追加
            self.entries[self.count].color = color;
            self.entries[self.count].pulses = *pulses;
            self.freshness[self.count] = self.tick;
            self.count += 1;
        } else {
            // 全部满 → 找 freshness 最小的（最久远）淘汰
            let mut oldest = 0;
            let mut oldest_val = self.freshness[0];
            for i in 1..CACHE_SIZE {
                if self.freshness[i] < oldest_val {
                    oldest = i;
                    oldest_val = self.freshness[i];
                }
            }
            self.entries[oldest].color = color;
            self.entries[oldest].pulses = *pulses;
            self.freshness[oldest] = self.tick;
        }
        self.tick = self.tick.wrapping_add(1);
    }
}

// ── WS2812 驱动───────────────────────────────

/// WS2812 RGB LED 驱动（含 LRU 编码缓存）
pub struct Ws2812 {
    channel: RmtChannel<'static, Async, Tx>,
    buffer: [PulseCode; PULSE_COUNT],
    cache: PulsesCache,
}

impl Ws2812 {
    /// 从已配置的 RMT TX 通道创建驱动。
    pub fn new(channel: RmtChannel<'static, Async, Tx>) -> Self {
        Self {
            channel,
            buffer: [PulseCode::new(Level::High, 1, Level::Low, 1); PULSE_COUNT],
            cache: PulsesCache::new(),
        }
    }

    /// 设置 LED 颜色。
    ///
    /// 发送失败时记录日志但不 panic，LED 短暂不亮不影响系统功能。
    pub async fn write(&mut self, color: Rgb) {
        // 缓存命中：从 cache 中直接取出脉冲（按值拷贝），跳过编码
        if let Some(pulses) = self.cache.lookup(color) {
            if let Err(e) = self.channel.transmit(&pulses).await {
                esp_println::println!("[ws] transmit error (cached): {:?}", e);
            }
            return;
        }

        // 缓存未命中：编码、发送、写入缓存
        self.encode(color);
        if let Err(e) = self.channel.transmit(&self.buffer).await {
            esp_println::println!("[ws] transmit error (encoded): {:?}", e);
        } else {
            self.cache.insert(color, &self.buffer);
        }
    }

    fn encode(&mut self, color: Rgb) {
        for (byte_idx, &byte) in [color.g, color.r, color.b].iter().enumerate() {
            for bit in 0..8 {
                let i = byte_idx * 8 + bit;
                let is_one = (byte >> (7 - bit)) & 1 == 1;
                self.buffer[i] = if is_one {
                    PulseCode::new(Level::High, T1H, Level::Low, T1L)
                } else {
                    PulseCode::new(Level::High, T0H, Level::Low, T0L)
                };
            }
        }
        self.buffer[BITS] = PulseCode::end_marker();
    }
}
