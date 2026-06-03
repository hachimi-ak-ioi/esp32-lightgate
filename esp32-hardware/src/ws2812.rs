//! WS2812 RGB LED 驱动（RMT 异步模式）

use esp_hal::Async;
use esp_hal::gpio::Level;
use esp_hal::rmt::{Channel as RmtChannel, PulseCode, Tx};

const BITS: usize = 24;
const PULSE_COUNT: usize = BITS + 1;

// ── 时序常量（RMT @ 80 MHz, 1 tick = 12.5 ns）─────────────────────────
const T0H: u16 = 28;
const T0L: u16 = 64;
const T1H: u16 = 56;
const T1L: u16 = 36; // 450ns，WS2812 规格 300-600ns，原来的 48(600ns) 紧贴上限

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

    pub const OFF: Rgb = Rgb::new(0, 0, 0);
    pub const RED: Rgb = Rgb::new(64, 0, 0);
    pub const GREEN: Rgb = Rgb::new(0, 64, 0);
    pub const BLUE: Rgb = Rgb::new(0, 0, 64);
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
                CacheEntry {
                    color: Rgb::new(0, 0, 0),
                    pulses: [PulseCode::new(Level::High, 1, Level::Low, 1); PULSE_COUNT],
                },
                CacheEntry {
                    color: Rgb::new(0, 0, 0),
                    pulses: [PulseCode::new(Level::High, 1, Level::Low, 1); PULSE_COUNT],
                },
                CacheEntry {
                    color: Rgb::new(0, 0, 0),
                    pulses: [PulseCode::new(Level::High, 1, Level::Low, 1); PULSE_COUNT],
                },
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

// ── Encoding ──────────────────────────────────────────

/// Encode an RGB color into WS2812 pulse codes (GRB order, MSB-first).
///
/// Populates `buffer[0..24]` with the 24 data pulses and `buffer[24]` with
/// an end marker.
fn encode_pulses(color: Rgb, buffer: &mut [PulseCode; PULSE_COUNT]) {
    for (byte_idx, &byte) in [color.g, color.r, color.b].iter().enumerate() {
        for bit in 0..8 {
            let i = byte_idx * 8 + bit;
            let is_one = (byte >> (7 - bit)) & 1 == 1;
            buffer[i] = if is_one {
                PulseCode::new(Level::High, T1H, Level::Low, T1L)
            } else {
                PulseCode::new(Level::High, T0H, Level::Low, T0L)
            };
        }
    }
    buffer[BITS] = PulseCode::end_marker();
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
        encode_pulses(color, &mut self.buffer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── helper predicates ───────────────────────────

    fn is_zero_bit(p: PulseCode) -> bool {
        p == PulseCode::new(Level::High, T0H, Level::Low, T0L)
    }

    fn is_one_bit(p: PulseCode) -> bool {
        p == PulseCode::new(Level::High, T1H, Level::Low, T1L)
    }

    // ── encoding tests ──────────────────────────────

    /// (0,0,0) -> all 24 data bits are zero-bit pulses
    #[test]
    fn encode_black_all_zero_bits() {
        let mut buf = [PulseCode::default(); PULSE_COUNT];
        encode_pulses(Rgb::new(0, 0, 0), &mut buf);
        for i in 0..BITS {
            assert!(is_zero_bit(buf[i]), "bit {i} should be zero-pulse");
        }
        assert_eq!(buf[BITS], PulseCode::end_marker());
    }

    /// (255,255,255) -> all 24 data bits are one-bit pulses
    #[test]
    fn encode_white_all_one_bits() {
        let mut buf = [PulseCode::default(); PULSE_COUNT];
        encode_pulses(Rgb::new(255, 255, 255), &mut buf);
        for i in 0..BITS {
            assert!(is_one_bit(buf[i]), "bit {i} should be one-pulse");
        }
        assert_eq!(buf[BITS], PulseCode::end_marker());
    }

    /// (255,0,0) -> GRB order: G=0 (8 zeros), R=255 (8 ones), B=0 (8 zeros)
    #[test]
    fn encode_red_grb_order() {
        let mut buf = [PulseCode::default(); PULSE_COUNT];
        encode_pulses(Rgb::new(255, 0, 0), &mut buf);
        for i in 0..8 {
            assert!(is_zero_bit(buf[i]), "G byte bit {i} should be zero");
        }
        for i in 8..16 {
            assert!(is_one_bit(buf[i]), "R byte bit {i} should be one");
        }
        for i in 16..BITS {
            assert!(is_zero_bit(buf[i]), "B byte bit {i} should be zero");
        }
    }

    /// (0,255,0) -> GRB order: G=255, R=0, B=0
    #[test]
    fn encode_green_grb_order() {
        let mut buf = [PulseCode::default(); PULSE_COUNT];
        encode_pulses(Rgb::new(0, 255, 0), &mut buf);
        for i in 0..8 {
            assert!(is_one_bit(buf[i]), "G byte bit {i} should be one");
        }
        for i in 8..BITS {
            assert!(is_zero_bit(buf[i]), "R/B byte bit {i} should be zero");
        }
    }

    /// (0,0,255) -> GRB order: G=0, R=0, B=255
    #[test]
    fn encode_blue_grb_order() {
        let mut buf = [PulseCode::default(); PULSE_COUNT];
        encode_pulses(Rgb::new(0, 0, 255), &mut buf);
        for i in 0..16 {
            assert!(is_zero_bit(buf[i]), "G/R byte bit {i} should be zero");
        }
        for i in 16..BITS {
            assert!(is_one_bit(buf[i]), "B byte bit {i} should be one");
        }
    }

    /// (128,128,128) -> each byte 0b10000000 -> MSB first: one, then seven zeros
    #[test]
    fn encode_mid_gray_msb_first() {
        let mut buf = [PulseCode::default(); PULSE_COUNT];
        encode_pulses(Rgb::new(128, 128, 128), &mut buf);
        for byte_start in [0usize, 8, 16] {
            assert!(
                is_one_bit(buf[byte_start]),
                "byte offset {byte_start} MSB should be one"
            );
            for bit in 1..8 {
                assert!(
                    is_zero_bit(buf[byte_start + bit]),
                    "byte offset {byte_start} bit {bit} should be zero"
                );
            }
        }
    }

    /// (1,0,0) -> single-channel: R=1 gives LSB set at bit 15
    #[test]
    fn encode_single_channel_min() {
        let mut buf = [PulseCode::default(); PULSE_COUNT];
        encode_pulses(Rgb::new(1, 0, 0), &mut buf);
        // G=0: all zero
        for i in 0..8 {
            assert!(is_zero_bit(buf[i]), "G byte bit {i} should be zero");
        }
        // R=1: 7 zeros then a one at LSB (bit 15)
        for i in 8..15 {
            assert!(is_zero_bit(buf[i]), "R byte bit {i} should be zero");
        }
        assert!(is_one_bit(buf[15]), "R byte LSB (bit 15) should be one");
        // B=0: all zero
        for i in 16..BITS {
            assert!(is_zero_bit(buf[i]), "B byte bit {i} should be zero");
        }
    }

    /// End marker is always at index 24
    #[test]
    fn encode_end_marker_position() {
        let colors = [
            Rgb::new(0, 0, 0),
            Rgb::new(255, 255, 255),
            Rgb::new(128, 64, 32),
        ];
        for &c in &colors {
            let mut buf = [PulseCode::default(); PULSE_COUNT];
            encode_pulses(c, &mut buf);
            assert_eq!(buf[BITS], PulseCode::end_marker(), "end marker for {:?}", c);
        }
    }

    /// Every encode call produces exactly PULSE_COUNT pulses (24 data + 1 end)
    #[test]
    fn encode_pulse_count() {
        let mut buf = [PulseCode::default(); PULSE_COUNT];
        encode_pulses(Rgb::new(1, 2, 3), &mut buf);
        assert_eq!(buf.len(), PULSE_COUNT);
    }

    // ── LRU cache tests ─────────────────────────────

    #[test]
    fn cache_new_is_empty() {
        let cache = PulsesCache::new();
        assert_eq!(cache.count, 0);
    }

    #[test]
    fn cache_miss_returns_none() {
        let mut cache = PulsesCache::new();
        assert!(cache.lookup(Rgb::new(255, 0, 0)).is_none());
    }

    #[test]
    fn cache_insert_and_hit() {
        let mut cache = PulsesCache::new();
        let color = Rgb::new(100, 150, 200);
        let pulses = [PulseCode::new(Level::High, 10, Level::Low, 20); PULSE_COUNT];
        cache.insert(color, &pulses);
        assert_eq!(cache.count, 1);

        let retrieved = cache.lookup(color);
        assert!(retrieved.is_some(), "should hit after insert");
        assert_eq!(retrieved.unwrap(), pulses);
    }

    #[test]
    fn cache_hit_returns_correct_value_by_color() {
        let mut cache = PulsesCache::new();
        let c1 = Rgb::new(10, 20, 30);
        let c2 = Rgb::new(40, 50, 60);
        let p1 = [PulseCode::new(Level::High, 1, Level::Low, 2); PULSE_COUNT];
        let p2 = [PulseCode::new(Level::High, 3, Level::Low, 4); PULSE_COUNT];

        cache.insert(c1, &p1);
        cache.insert(c2, &p2);

        assert_eq!(cache.lookup(c1), Some(p1));
        assert_eq!(cache.lookup(c2), Some(p2));
    }

    #[test]
    fn cache_miss_after_insert_returns_none_for_unknown() {
        let mut cache = PulsesCache::new();
        let pulses = [PulseCode::default(); PULSE_COUNT];
        cache.insert(Rgb::new(1, 2, 3), &pulses);
        assert!(cache.lookup(Rgb::new(4, 5, 6)).is_none());
    }

    #[test]
    fn cache_fills_to_capacity() {
        let mut cache = PulsesCache::new();
        let colors = [Rgb::new(1, 0, 0), Rgb::new(0, 1, 0), Rgb::new(0, 0, 1)];
        let pulses = [PulseCode::new(Level::High, 99, Level::Low, 99); PULSE_COUNT];

        for &c in &colors {
            cache.insert(c, &pulses);
        }
        assert_eq!(cache.count, CACHE_SIZE);

        for &c in &colors {
            assert!(cache.lookup(c).is_some(), "{:?} should be in cache", c);
        }
    }

    #[test]
    fn cache_evicts_oldest_when_full() {
        let mut cache = PulsesCache::new();
        let pulses = [PulseCode::new(Level::High, 42, Level::Low, 42); PULSE_COUNT];

        let a = Rgb::new(1, 0, 0);
        let b = Rgb::new(0, 1, 0);
        let c = Rgb::new(0, 0, 1);
        let d = Rgb::new(1, 1, 0);

        cache.insert(a, &pulses);
        cache.insert(b, &pulses);
        cache.insert(c, &pulses);
        // cache: [A(t=0), B(t=1), C(t=2)], tick = 3

        cache.insert(d, &pulses);
        // D evicts A (freshness 0 = oldest)
        assert_eq!(cache.count, CACHE_SIZE);

        assert!(cache.lookup(d).is_some(), "D should be in cache");
        assert!(cache.lookup(b).is_some(), "B should still be in cache");
        assert!(cache.lookup(c).is_some(), "C should still be in cache");
        assert!(cache.lookup(a).is_none(), "A should be evicted (oldest)");
    }

    #[test]
    fn cache_lru_refresh_prevents_eviction() {
        let mut cache = PulsesCache::new();
        let pulses = [PulseCode::new(Level::High, 42, Level::Low, 42); PULSE_COUNT];

        let a = Rgb::new(1, 0, 0);
        let b = Rgb::new(0, 1, 0);
        let c = Rgb::new(0, 0, 1);
        let d = Rgb::new(1, 1, 0);

        cache.insert(a, &pulses); // freshness[0] = 0, tick -> 1
        cache.insert(b, &pulses); // freshness[1] = 1, tick -> 2
        cache.insert(c, &pulses); // freshness[2] = 2, tick -> 3
        // entries: [A, B, C], freshness: [0, 1, 2]

        // Lookup A -> refreshes A's freshness to 3, tick -> 4
        assert!(cache.lookup(a).is_some());

        // Insert D -> should evict B (freshness 1), not A (freshness 3)
        cache.insert(d, &pulses);

        assert!(cache.lookup(a).is_some(), "A should survive (refreshed)");
        assert!(cache.lookup(c).is_some(), "C should survive");
        assert!(cache.lookup(d).is_some(), "D should be in cache");
        assert!(
            cache.lookup(b).is_none(),
            "B should be evicted (oldest not refreshed)"
        );
    }

    /// Insert more than CACHE_SIZE distinct colors; only the freshest CACHE_SIZE survive.
    #[test]
    fn cache_capacity_enforced() {
        let mut cache = PulsesCache::new();
        let pulses = [PulseCode::new(Level::High, 1, Level::Low, 1); PULSE_COUNT];

        // Insert 7 distinct colors: each one past the 3rd evicts the oldest
        let colors = [
            Rgb::new(1, 0, 0), // 0: evicted by D
            Rgb::new(0, 1, 0), // 1: evicted by E
            Rgb::new(0, 0, 1), // 2: evicted by F
            Rgb::new(1, 1, 0), // 3: evicted by G
            Rgb::new(1, 0, 1), // 4: still in cache
            Rgb::new(0, 1, 1), // 5: still in cache
            Rgb::new(2, 2, 2), // 6: still in cache
        ];

        for &c in &colors {
            cache.insert(c, &pulses);
        }

        // Last 3 inserted survive
        assert!(
            cache.lookup(colors[6]).is_some(),
            "color 6 (last) should survive"
        );
        assert!(cache.lookup(colors[5]).is_some(), "color 5 should survive");
        assert!(cache.lookup(colors[4]).is_some(), "color 4 should survive");

        // Everything older is evicted
        assert!(
            cache.lookup(colors[3]).is_none(),
            "color 3 should be evicted"
        );
        assert!(
            cache.lookup(colors[2]).is_none(),
            "color 2 should be evicted"
        );
        assert!(
            cache.lookup(colors[1]).is_none(),
            "color 1 should be evicted"
        );
        assert!(
            cache.lookup(colors[0]).is_none(),
            "color 0 should be evicted"
        );
    }

    /// Same color inserted, evicted, then re-inserted is findable again.
    #[test]
    fn cache_reinsert_after_eviction() {
        let mut cache = PulsesCache::new();
        let pulses = [PulseCode::new(Level::High, 5, Level::Low, 5); PULSE_COUNT];

        let a = Rgb::new(1, 0, 0);
        let b = Rgb::new(0, 1, 0);
        let c = Rgb::new(0, 0, 1);

        cache.insert(a, &pulses);
        cache.insert(b, &pulses);
        cache.insert(c, &pulses);
        cache.insert(Rgb::new(9, 9, 9), &pulses); // evicts A

        assert!(cache.lookup(a).is_none(), "A should be evicted");

        cache.insert(a, &pulses); // re-insert
        assert!(
            cache.lookup(a).is_some(),
            "A should be findable after re-insert"
        );
    }

    /// tick counter wraps around without panicking
    #[test]
    fn cache_tick_wrapping_no_crash() {
        let mut cache = PulsesCache::new();
        let pulses = [PulseCode::new(Level::High, 10, Level::Low, 10); PULSE_COUNT];

        // Drive tick to near wraparound
        cache.tick = u64::MAX - 1;
        cache.count = CACHE_SIZE;
        cache.entries = [
            CacheEntry {
                color: Rgb::new(1, 0, 0),
                pulses,
            },
            CacheEntry {
                color: Rgb::new(0, 1, 0),
                pulses,
            },
            CacheEntry {
                color: Rgb::new(0, 0, 1),
                pulses,
            },
        ];
        cache.freshness = [u64::MAX - 1, u64::MAX, 0];

        // These inserts wrap tick without panicking
        cache.insert(Rgb::new(9, 9, 9), &pulses);
        cache.insert(Rgb::new(8, 8, 8), &pulses);
        assert_eq!(cache.count, CACHE_SIZE);
    }

    /// lookup returns pulse values by copy (not reference), so mutations don't affect cache
    #[test]
    fn cache_lookup_returns_copy() {
        let mut cache = PulsesCache::new();
        let color = Rgb::new(10, 20, 30);
        let mut pulses = [PulseCode::new(Level::High, 7, Level::Low, 8); PULSE_COUNT];
        cache.insert(color, &pulses);

        // Mutate the local copy
        pulses[0] = PulseCode::new(Level::High, 99, Level::Low, 99);

        // Cache still holds the original
        let retrieved = cache.lookup(color).unwrap();
        assert_eq!(retrieved[0], PulseCode::new(Level::High, 7, Level::Low, 8));
    }

    /// lookups for colors that are not at index 0 still match correctly
    #[test]
    fn cache_lookup_middle_entry() {
        let mut cache = PulsesCache::new();
        let pulses = [PulseCode::default(); PULSE_COUNT];
        let a = Rgb::new(10, 20, 30);
        let b = Rgb::new(40, 50, 60);
        cache.insert(a, &pulses);
        cache.insert(b, &pulses);
        assert!(cache.lookup(a).is_some(), "should find A (entry 0)");
        assert!(cache.lookup(b).is_some(), "should find B (entry 1)");
    }
}
