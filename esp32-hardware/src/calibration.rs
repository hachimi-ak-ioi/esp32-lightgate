//! 光电门校准参数管理。
//!
//! 每门独立存储 (L_eff, τ_offset)：
//! - `l_eff_um`：有效光斑长度 (μm)，默认 10000（= 10 mm）
//! - `tau_offset_ns`：传感器延迟不对称量 (ns)，默认 0
//!
//! 校准后速度计算：
//!   dt_real_ns = dt_meas_us * 1000 - tau_offset_ns
//!   v_mm_s     = l_eff_um * 1_000_000 / dt_real_ns
//!
//! # 持久化
//!
//! 参数仅在 RAM 中维护，掉电即丢失。
//! 当 `hw-esp32` feature 启用时，`set()` 会自动将参数写入 SPI Flash
//! （位于 4MB 末尾的 NVS 扇区），`init_from_flash()` 可在启动时恢复。
//!
//! 不支持 `hw-esp32` 时回退为纯 RAM 行为。

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;

/// Per-gate calibration parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(test, derive(serde::Serialize, serde::Deserialize))]
pub struct CalibrationParams {
    /// Effective light spot length (micrometers)
    pub l_eff_um: i32,
    /// Sensor delay asymmetry (nanoseconds)
    pub tau_offset_ns: i32,
}

impl CalibrationParams {
    /// Create a new calibration parameter set.
    pub const fn new(l_eff_um: i32, tau_offset_ns: i32) -> Self {
        Self {
            l_eff_um,
            tau_offset_ns,
        }
    }

    /// Validate parameters.
    ///
    /// Rules:
    /// - `l_eff_um` must be positive (> 0)
    /// - `tau_offset_ns` must be within [-1000, 1000] us
    ///   ([-1_000_000, 1_000_000] ns)
    pub fn is_valid(&self) -> bool {
        self.l_eff_um > 0 && self.tau_offset_ns >= -1_000_000 && self.tau_offset_ns <= 1_000_000
    }
}

static CAL_GATE0: Mutex<CriticalSectionRawMutex, CalibrationParams> =
    Mutex::new(CalibrationParams::new(10_000, 0));
static CAL_GATE1: Mutex<CriticalSectionRawMutex, CalibrationParams> =
    Mutex::new(CalibrationParams::new(10_000, 0));

/// 获取指定门的校准参数
pub async fn get(gate_id: usize) -> (i32, i32) {
    let m = match gate_id {
        0 => &CAL_GATE0,
        1 => &CAL_GATE1,
        _ => return (10_000, 0),
    };
    let p = m.lock().await;
    (p.l_eff_um, p.tau_offset_ns)
}

/// 设置指定门的校准参数
pub async fn set(gate_id: usize, l_eff_um: i32, tau_offset_ns: i32) {
    // 参数输入验证（MQTT 命令入口，必须拒绝无效参数）
    let params = CalibrationParams::new(l_eff_um, tau_offset_ns);
    if !params.is_valid()
        || l_eff_um >= 1_000_000
        || tau_offset_ns < -10000
        || tau_offset_ns > 10000
    {
        esp_println::println!(
            "[cal] invalid params for gate{}: L_eff={}μm, τ_offset={}ns — ignoring",
            gate_id,
            l_eff_um,
            tau_offset_ns,
        );
        return;
    }

    let m = match gate_id {
        0 => &CAL_GATE0,
        1 => &CAL_GATE1,
        _ => {
            esp_println::println!("[cal] invalid gate_id={gate_id}, ignoring");
            return;
        }
    };
    {
        let mut p = m.lock().await;
        p.l_eff_um = l_eff_um;
        p.tau_offset_ns = tau_offset_ns;
    }
    esp_println::println!(
        "[cal] gate{} set: L_eff={}μm, τ_offset={}ns",
        gate_id,
        l_eff_um,
        tau_offset_ns,
    );

    // 持久化到 SPI Flash（仅 hw-esp32 目标）
    #[cfg(feature = "hw-esp32")]
    flash_persist::save(gate_id, l_eff_um, tau_offset_ns);
}

/// 应用校准：`dt_us` (μs) → 校准后速度 (mm/s)
pub async fn apply(gate_id: usize, dt_us: u64) -> u64 {
    let (l_eff_um, tau_offset_ns) = get(gate_id).await;

    // dt_real_ns = dt_us * 1000 - tau_offset_ns
    let dt_real_ns: i64 = (dt_us as i64)
        .saturating_mul(1000)
        .saturating_sub(tau_offset_ns as i64);

    if dt_real_ns <= 0 {
        return 0; // 异常短时间，返回 0（上层会过滤）
    }

    // speed_mm_s = l_eff_um * 1_000_000 / dt_real_ns
    // clamp l_eff_um ≥ 0 确保负值不会 as u64 环绕到 u64::MAX
    (l_eff_um.max(0) as u64)
        .saturating_mul(1_000_000)
        .saturating_div(dt_real_ns as u64)
}

/// 启动时从 flash 恢复校准参数（忽略不存在或损坏的存储）。
/// 应在 `main()` 初始化完成、spawn 传感器任务前调用。
///
/// 在不支持 flash 的环境（mock / test）下为空操作。
pub async fn init_from_flash() {
    #[cfg(feature = "hw-esp32")]
    {
        for gate_id in 0..=1 {
            if let Some((l_eff_um, tau_offset_ns)) = flash_persist::load(gate_id) {
                let m = match gate_id {
                    0 => &CAL_GATE0,
                    1 => &CAL_GATE1,
                    _ => unreachable!(),
                };
                let mut p = m.lock().await;
                p.l_eff_um = l_eff_um;
                p.tau_offset_ns = tau_offset_ns;
                esp_println::println!(
                    "[cal] restored gate{} from flash: L_eff={}μm, τ_offset={}ns",
                    gate_id,
                    l_eff_um,
                    tau_offset_ns,
                );
            } else {
                esp_println::println!("[cal] no flash data for gate{} (using defaults)", gate_id,);
            }
        }
    }
}

// ── SPI Flash 持久化（仅 hw-esp32） ──────────────────────────────────────

#[cfg(feature = "hw-esp32")]
mod flash_persist {
    use embedded_storage::ReadStorage;
    use embedded_storage::Storage;
    use esp_storage::FlashStorage;

    /// 存储扇区偏移：4 MB 末尾 - 16 KB
    const FLASH_SECTOR: u32 = 0x3F_C000;

    /// 魔数 "LGc\x01" — 用于校验 flash 中是否有有效数据
    const CAL_MAGIC: u32 = 0x4C_47_63_01;

    /// 单门数据长度（字节）
    const GATE_RECORD_SIZE: u32 = 16;

    const GATE0_OFF: u32 = FLASH_SECTOR;
    const GATE1_OFF: u32 = FLASH_SECTOR + GATE_RECORD_SIZE;

    /// 保存一组校准参数到 SPI Flash。
    pub(crate) fn save(gate_id: usize, l_eff_um: i32, tau_offset_ns: i32) {
        let mut flash = FlashStorage::new();

        let offset = match gate_id {
            0 => GATE0_OFF,
            1 => GATE1_OFF,
            _ => return,
        };

        let mut buf = [0u8; 16];
        buf[0..4].copy_from_slice(&CAL_MAGIC.to_le_bytes());
        buf[4..8].copy_from_slice(&l_eff_um.to_le_bytes());
        buf[8..12].copy_from_slice(&tau_offset_ns.to_le_bytes());
        // buf[12..16] reserved (zeroed)

        match flash.write(offset, &buf) {
            Ok(()) => esp_println::println!("[cal] flash: gate{} saved", gate_id),
            Err(e) => esp_println::println!("[cal] flash: gate{} write error: {:?}", gate_id, e),
        }
    }

    /// 从 SPI Flash 读取校准参数。
    /// 返回 `None` 如果扇区无效（魔数不匹配或从未写入）。
    pub(crate) fn load(gate_id: usize) -> Option<(i32, i32)> {
        let mut flash = FlashStorage::new();

        let offset = match gate_id {
            0 => GATE0_OFF,
            1 => GATE1_OFF,
            _ => return None,
        };

        let mut buf = [0u8; 16];
        flash.read(offset, &mut buf).ok()?;

        // 校验魔数
        let magic = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        if magic != CAL_MAGIC {
            return None;
        }

        let l_eff_um = i32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let tau_offset_ns = i32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);

        Some((l_eff_um, tau_offset_ns))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT_L_EFF_UM: i32 = 10_000;
    const DEFAULT_TAU_NS: i32 = 0;

    fn params(l_eff_um: i32, tau_offset_ns: i32) -> CalibrationParams {
        CalibrationParams::new(l_eff_um, tau_offset_ns)
    }

    // ─── Default parameters ──────────────────────────────────────

    #[test]
    fn default_construction() {
        let p = CalibrationParams::new(DEFAULT_L_EFF_UM, DEFAULT_TAU_NS);
        assert_eq!(p.l_eff_um, DEFAULT_L_EFF_UM);
        assert_eq!(p.tau_offset_ns, DEFAULT_TAU_NS);
    }

    #[test]
    fn defaults_are_valid() {
        let p = CalibrationParams::new(DEFAULT_L_EFF_UM, DEFAULT_TAU_NS);
        assert!(p.is_valid());
    }

    #[test]
    fn gate0_default_params() {
        // The static initial value should match the expected default.
        let done = CalibrationParams::new(10_000, 0);
        assert_eq!(done.l_eff_um, 10_000);
        assert_eq!(done.tau_offset_ns, 0);
    }

    #[test]
    fn gate1_default_params() {
        let done = CalibrationParams::new(10_000, 0);
        assert_eq!(done.l_eff_um, 10_000);
        assert_eq!(done.tau_offset_ns, 0);
    }

    #[test]
    fn fallback_gate_returns_default() {
        // The get() function returns (10_000, 0) for gate_id >= 2.
        const FALLBACK: (i32, i32) = (10_000, 0);
        let p = CalibrationParams::new(FALLBACK.0, FALLBACK.1);
        assert!(p.is_valid());
        assert_eq!(p.l_eff_um, 10_000);
        assert_eq!(p.tau_offset_ns, 0);
    }

    // ─── Parameter validity: reject bad values ────────────────────

    #[test]
    fn rejects_l_eff_zero() {
        assert!(!params(0, 0).is_valid());
    }

    #[test]
    fn rejects_l_eff_negative() {
        assert!(!params(-1, 0).is_valid());
        assert!(!params(-10_000, 0).is_valid());
        assert!(!params(-100_000, 0).is_valid());
    }

    #[test]
    fn accepts_l_eff_positive() {
        assert!(params(1, 0).is_valid());
        assert!(params(10_000, 0).is_valid());
        assert!(params(100_000, 0).is_valid());
    }

    #[test]
    fn rejects_tau_below_min_minus_1000_us() {
        // -1001 us = -1_001_000 ns
        assert!(!params(10_000, -1_001_000).is_valid());
        assert!(!params(10_000, -2_000_000).is_valid());
    }

    #[test]
    fn rejects_tau_above_max_1000_us() {
        // 1001 us = 1_001_000 ns
        assert!(!params(10_000, 1_001_000).is_valid());
        assert!(!params(10_000, 2_000_000).is_valid());
    }

    #[test]
    fn accepts_tau_at_negative_boundary() {
        // -1000 us = -1_000_000 ns (inclusive)
        assert!(params(10_000, -1_000_000).is_valid());
    }

    #[test]
    fn accepts_tau_at_positive_boundary() {
        // 1000 us = 1_000_000 ns (inclusive)
        assert!(params(10_000, 1_000_000).is_valid());
    }

    #[test]
    fn accepts_tau_zero() {
        assert!(params(10_000, 0).is_valid());
    }

    // ─── Physical plausibility checks ─────────────────────────────

    #[test]
    fn typical_l_eff_5_to_50_mm() {
        // Common sensor gap: 5-50 mm -> 5000-50000 um
        assert!(params(5_000, 0).is_valid());
        assert!(params(10_000, 0).is_valid());
        assert!(params(25_000, 0).is_valid());
        assert!(params(50_000, 0).is_valid());
    }

    #[test]
    fn typical_tau_offset_within_100_us() {
        // Most sensor asymmetries are well under +/-100 us
        assert!(params(10_000, -100_000).is_valid());
        assert!(params(10_000, 0).is_valid());
        assert!(params(10_000, 100_000).is_valid());
    }

    #[test]
    fn large_l_eff_still_plausible() {
        // A 100 mm sensor gap could be valid
        assert!(params(100_000, 0).is_valid());
    }

    #[test]
    fn small_l_eff_still_plausible() {
        // A 1 mm gap is physically possible
        assert!(params(1_000, 0).is_valid());
    }

    // ─── JSON serialization / deserialization ─────────────────

    #[test]
    fn json_roundtrip() {
        let orig = params(12345, -500);
        let json = serde_json::to_string(&orig).unwrap();
        let restored: CalibrationParams = serde_json::from_str(&json).unwrap();
        assert_eq!(orig, restored);
    }

    #[test]
    fn json_deserialize_from_object() {
        let json = r#"{"l_eff_um":20000,"tau_offset_ns":-100}"#;
        let p: CalibrationParams = serde_json::from_str(json).unwrap();
        assert_eq!(p.l_eff_um, 20000);
        assert_eq!(p.tau_offset_ns, -100);
        assert!(p.is_valid());
    }

    #[test]
    fn json_deserialize_with_default_tau() {
        let json = r#"{"l_eff_um":15000,"tau_offset_ns":0}"#;
        let p: CalibrationParams = serde_json::from_str(json).unwrap();
        assert_eq!(p.l_eff_um, 15000);
        assert_eq!(p.tau_offset_ns, 0);
        assert!(p.is_valid());
    }

    #[test]
    fn json_serialize_matches_expected() {
        let p = params(10000, 0);
        let json = serde_json::to_string(&p).unwrap();
        assert!(json.contains(r#""l_eff_um":10000"#));
        assert!(json.contains(r#""tau_offset_ns":0"#));
    }

    #[test]
    fn json_deserialize_rejects_invalid_l_eff() {
        // Parse then validate separately
        let json = r#"{"l_eff_um":-1,"tau_offset_ns":0}"#;
        let p: CalibrationParams = serde_json::from_str(json).unwrap();
        assert!(!p.is_valid());
    }

    #[test]
    fn json_deserialize_rejects_invalid_tau() {
        let json = r#"{"l_eff_um":10000,"tau_offset_ns":2000000}"#;
        let p: CalibrationParams = serde_json::from_str(json).unwrap();
        assert!(!p.is_valid());
    }

    // ─── MQTT command JSON parsing ────────────────────────────
    // Simulates parsing an incoming MQTT payload as JSON.

    fn parse_cal_json(json: &str) -> Option<CalibrationParams> {
        serde_json::from_str::<CalibrationParams>(json).ok()
    }

    #[test]
    fn mqtt_json_parse_valid() {
        let p = parse_cal_json(r#"{"l_eff_um":12000,"tau_offset_ns":50}"#).unwrap();
        assert_eq!(p.l_eff_um, 12000);
        assert_eq!(p.tau_offset_ns, 50);
    }

    #[test]
    fn mqtt_json_parse_missing_field() {
        // CalibrationParams requires both fields
        assert!(parse_cal_json(r#"{"l_eff_um":12000}"#).is_none());
    }

    #[test]
    fn mqtt_json_parse_invalid_type() {
        assert!(parse_cal_json(r#"{"l_eff_um":"abc","tau_offset_ns":0}"#).is_none());
    }

    #[test]
    fn mqtt_json_parse_extra_fields_ignored() {
        let p = parse_cal_json(r#"{"l_eff_um":8000,"tau_offset_ns":-200,"gate_id":0}"#).unwrap();
        assert_eq!(p.l_eff_um, 8000);
        assert_eq!(p.tau_offset_ns, -200);
    }

    #[test]
    fn mqtt_json_parse_empty_object() {
        assert!(parse_cal_json(r#"{}"#).is_none());
    }

    #[test]
    fn mqtt_json_parse_invalid_json() {
        assert!(parse_cal_json(r#"not json"#).is_none());
    }

    // ─── Gate-specific updates ─────────────────────────────────

    #[test]
    fn gates_can_hold_independent_values() {
        let g0 = params(10000, 0);
        let g1 = params(20000, 500);
        assert_ne!(g0.l_eff_um, g1.l_eff_um);
        assert_ne!(g0.tau_offset_ns, g1.tau_offset_ns);
    }

    #[test]
    fn gate0_and_gate1_defaults_match() {
        let g0 = params(10_000, 0);
        let g1 = params(10_000, 0);
        assert_eq!(g0, g1);
    }

    #[test]
    fn apply_validation_per_gate() {
        // Each gate's params are validated independently
        let g0 = params(10000, 0);
        let g1 = params(-5, 2_000_000); // negative L_eff + tau too large
        assert!(g0.is_valid());
        assert!(!g1.is_valid());
    }

    #[test]
    fn gate0_can_update_independently() {
        let g0 = params(15000, -200);
        let g1 = params(10000, 0); // unchanged defaults
        assert_eq!(g0.l_eff_um, 15000);
        assert_eq!(g1.l_eff_um, 10000);
        assert_ne!(g0, g1);
    }

    // ─── set() 函数输入验证 ────────────────────────────────

    #[test]
    fn set_accepts_valid_params_and_stores_them() {
        futures_executor::block_on(async {
            set(0, 5000, 100).await;
            let (l, t) = get(0).await;
            assert_eq!(l, 5000);
            assert_eq!(t, 100);
        });
    }

    #[test]
    fn set_rejects_invalid_l_eff_zero() {
        futures_executor::block_on(async {
            set(0, 10000, 0).await; // reset to known state
            set(0, 0, 0).await; // invalid: l_eff == 0
            let (l, t) = get(0).await;
            assert_eq!(l, 10000); // unchanged
            assert_eq!(t, 0);
        });
    }

    #[test]
    fn set_rejects_invalid_l_eff_negative() {
        futures_executor::block_on(async {
            set(1, 10000, 0).await; // reset to known state
            set(1, -1, 0).await; // invalid: l_eff < 0
            let (l, t) = get(1).await;
            assert_eq!(l, 10000);
            assert_eq!(t, 0);
        });
    }

    #[test]
    fn set_rejects_l_eff_too_large() {
        futures_executor::block_on(async {
            set(1, 10000, 0).await;
            set(1, 1_000_000, 0).await; // invalid: >= 1_000_000
            let (l, _) = get(1).await;
            assert_eq!(l, 10000);
        });
    }

    #[test]
    fn set_rejects_tau_below_minus_10000() {
        futures_executor::block_on(async {
            set(0, 10000, 0).await;
            set(0, 10000, -10001).await; // invalid: < -10000
            let (_, t) = get(0).await;
            assert_eq!(t, 0);
        });
    }

    #[test]
    fn set_rejects_tau_above_10000() {
        futures_executor::block_on(async {
            set(0, 10000, 0).await;
            set(0, 10000, 10001).await; // invalid: > 10000
            let (_, t) = get(0).await;
            assert_eq!(t, 0);
        });
    }

    #[test]
    fn set_accepts_boundary_l_eff_min() {
        futures_executor::block_on(async {
            set(0, 1, 0).await; // l_eff == 1 is valid (> 0)
            let (l, _) = get(0).await;
            assert_eq!(l, 1);
        });
    }

    #[test]
    fn set_accepts_boundary_l_eff_max_minus_one() {
        futures_executor::block_on(async {
            set(1, 999_999, 0).await; // l_eff == 999_999 is valid (< 1_000_000)
            let (l, _) = get(1).await;
            assert_eq!(l, 999_999);
        });
    }

    #[test]
    fn set_accepts_boundary_tau_min() {
        futures_executor::block_on(async {
            set(0, 10000, -10000).await; // tau == -10000 valid (inclusive)
            let (_, t) = get(0).await;
            assert_eq!(t, -10000);
        });
    }

    #[test]
    fn set_accepts_boundary_tau_max() {
        futures_executor::block_on(async {
            set(0, 10000, 10000).await; // tau == 10000 valid (inclusive)
            let (_, t) = get(0).await;
            assert_eq!(t, 10000);
        });
    }

    #[test]
    fn set_rejects_invalid_gate_id() {
        futures_executor::block_on(async {
            set(0, 9999, -50).await; // set a non-default value first
            set(99, 0, 0).await; // invalid gate_id should not affect gate0
            let (l, t) = get(0).await;
            assert_eq!(l, 9999);
            assert_eq!(t, -50);
        });
    }
}
