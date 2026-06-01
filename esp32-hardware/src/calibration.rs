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
//! 参数掉电丢失，默认值对应无校准状态。

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;

struct CalParams {
    l_eff_um: i32,
    tau_offset_ns: i32,
}

static CAL_GATE0: Mutex<CriticalSectionRawMutex, CalParams> = Mutex::new(CalParams {
    l_eff_um: 10_000,
    tau_offset_ns: 0,
});
static CAL_GATE1: Mutex<CriticalSectionRawMutex, CalParams> = Mutex::new(CalParams {
    l_eff_um: 10_000,
    tau_offset_ns: 0,
});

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
    let m = match gate_id {
        0 => &CAL_GATE0,
        1 => &CAL_GATE1,
        _ => {
            esp_println::println!("[cal] invalid gate_id={gate_id}, ignoring");
            return;
        }
    };
    let mut p = m.lock().await;
    p.l_eff_um = l_eff_um;
    p.tau_offset_ns = tau_offset_ns;
    esp_println::println!(
        "[cal] gate{} set: L_eff={}μm, τ_offset={}ns",
        gate_id,
        l_eff_um,
        tau_offset_ns,
    );
}

/// 应用校准：`dt_us` (μs) → 校准后速度 (mm/s)
pub async fn apply(gate_id: usize, dt_us: u64) -> u64 {
    let (l_eff_um, tau_offset_ns) = get(gate_id).await;

    // dt_real_ns = dt_us * 1000 - tau_offset_ns
    let dt_real_ns: i64 = (dt_us as i64).saturating_mul(1000).saturating_sub(tau_offset_ns as i64);

    if dt_real_ns <= 0 {
        return 0; // 异常短时间，返回 0（上层会过滤）
    }

    // speed_mm_s = l_eff_um * 1_000_000 / dt_real_ns
    // clamp l_eff_um ≥ 0 确保负值不会 as u64 环绕到 u64::MAX
    (l_eff_um.max(0) as u64)
        .saturating_mul(1_000_000)
        .saturating_div(dt_real_ns as u64)
}

#[cfg(test)]
mod tests {
    // no_std 环境无内置测试，仅作编译期类型检查占位
}
