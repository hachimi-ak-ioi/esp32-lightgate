/// 时域线性回归校准拟合。
///
/// 核心公式：dt_meas = L_eff / v_true + τ_offset
///
/// 令 x = 1/v_true, y = dt_meas：
///     y = L_eff · x + τ_offset
///
/// 最小二乘：
///     L_eff   = (n·Σxy - Σx·Σy) / (n·Σx² - (Σx)²)
///     τ_offset = (Σy - L_eff·Σx) / n
///     R²       = 1 - SS_res / SS_tot

use serde::{Deserialize, Serialize};

/// 校准数据点
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalibrationPoint {
    /// 下落高度 (mm)
    pub h_mm: f64,
    /// 真实速度 (m/s) — √(2gh)
    pub v_true_ms: f64,
    /// 测量遮光时长 (μs)
    pub dt_meas_us: f64,
    /// 测量速度 (m/s, 未校准)
    pub v_meas_ms: f64,
}

/// 拟合结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FitResult {
    /// 有效光斑长度 (μm)
    pub l_eff_um: f64,
    /// 传感器延迟不对称量 (ns)
    pub tau_offset_ns: f64,
    /// 决定系数
    pub r_squared: f64,
    /// 残差：dt_meas - dt_fit，各点单位 μs
    pub residuals_us: Vec<f64>,
}

/// 时域最小二乘拟合。
///
/// 输入 points 中的每个元素是 (v_true_ms, dt_meas_us)。
/// 拟合 dt_meas_us = l_eff_um/1000 / v_true_ms + tau_offset_ns/1000
/// 返回 (l_eff_um, tau_offset_ns, r_squared, residuals_us)。
pub fn fit(points: &[(f64, f64)]) -> FitResult {
    let n = points.len() as f64;
    assert!(n >= 2.0, "至少需要 2 个数据点");

    // x = 1 / v_true_ms (s/m), y = dt_meas_us (μs)
    let xy: Vec<(f64, f64)> = points
        .iter()
        .map(|&(v_true_ms, dt_us)| (1.0 / v_true_ms, dt_us))
        .collect();

    let sum_x: f64 = xy.iter().map(|(x, _)| x).sum();
    let sum_y: f64 = xy.iter().map(|(_, y)| y).sum();
    let sum_xy: f64 = xy.iter().map(|(x, y)| x * y).sum();
    let sum_x2: f64 = xy.iter().map(|(x, _)| x * x).sum();

    let denom = n * sum_x2 - sum_x * sum_x;
    // 避免除零（所有 v_true 相同）
    let (l_eff_us_per_ms, tau_offset_us) = if denom.abs() < 1e-30 {
        (0.0, sum_y / n)
    } else {
        let slope = (n * sum_xy - sum_x * sum_y) / denom;
        let intercept = (sum_y - slope * sum_x) / n;
        (slope, intercept)
    };

    // l_eff_us_per_ms = L_eff (μm) / 1000 (μm/ms), 所以：
    // L_eff_um = slope * 1000 (因为 slope 单位是 μs / (s/m) = μm·s/m = μm·1000)
    // 更清晰：
    // slope = L_eff / v_true 的系数，单位：μs / (1/(m/s)) = μs·m/s
    // 但 x = 1/v_true 单位 s/m，所以 y = slope * x 单位 μs = slope (μm·s/m) * (s/m)... no
    //
    // 让我们从头推导：
    // dt_meas_us = L_eff_um / v_true_ms + tau_offset_us
    //                ^ 这里 v_true_ms 单位是 m/s
    // L_eff_um / v_true_ms = L_eff_um / (v_true_m/s) = L_eff_um * s/m
    // 结果应该等于 dt_meas_us (μs)
    // L_eff_um * s/m = dt_meas_us
    // L_eff_um = dt_meas_us * v_true_m/s / (s/m)... hmm
    //
    // v_true_ms (m/s), dt_meas_us (μs)
    // L_eff (mm) / v_true (mm/μs)...
    // 单位：L_eff 是 μm, v_true 是 m/s
    // L_eff_um = L_eff * 1000 μm/mm (but L_eff is in mm)
    // v_true 单位 m/s = 1_000_000 μm / 1_000_000 μs = 1 μm/μs? No.
    // v_true 单位 m/s = 1_000 mm / 1_000_000 μs = 0.001 mm/μs = 1 μm/μs
    // 所以 v_true 在 μm/μs 单位下就是 m/s 的数值
    //
    // dt_meas_us = L_eff_um / v_true_ms + tau_offset_us
    // 验证：L_eff_um = 10000 μm, v_true = 1.4 m/s
    // dt_meas = 10000 / 1.4 + 0 = 7142.86 μs ✓

    let l_eff_um = l_eff_us_per_ms; // slope 的单位就是 μm（因为 x=1/v_true 单位 s/m, y 单位 μs）
    let tau_offset_ns = tau_offset_us * 1000.0; // μs → ns

    // 残差 (μs)：y_i - (L_eff * x_i + tau_offset)
    let y_mean = sum_y / n;
    let residuals_us: Vec<f64> = xy
        .iter()
        .map(|&(x, y)| y - (l_eff_us_per_ms * x + tau_offset_us))
        .collect();

    let ss_res: f64 = residuals_us.iter().map(|r| r * r).sum();
    let ss_tot: f64 = xy.iter().map(|(_, y)| (y - y_mean) * (y - y_mean)).sum();
    let r_squared = if ss_tot < 1e-30 {
        1.0
    } else {
        1.0 - ss_res / ss_tot
    };

    FitResult {
        l_eff_um,
        tau_offset_ns,
        r_squared,
        residuals_us,
    }
}

/// 自由落体真实速度 (m/s)
///
/// v = √(2 × g × h/1000)
pub fn v_true_from_height(h_mm: f64, g: f64) -> f64 {
    (2.0 * g * h_mm / 1000.0).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_v_true_from_height() {
        let v = v_true_from_height(200.0, 9.81);
        // v = sqrt(2 * 9.81 * 0.2) = sqrt(3.924) ≈ 1.981
        assert!((v - 1.981).abs() < 0.01);
    }

    #[test]
    fn test_fit_perfect() {
        // 完美线性：L_eff = 10000 μm, τ_offset = 0
        // dt = 10000 / v_true
        let points = vec![
            (1.0, 10000.0),
            (2.0, 5000.0),
            (4.0, 2500.0),
        ];
        let r = fit(&points);
        assert!((r.l_eff_um - 10000.0).abs() < 1.0);
        assert!(r.tau_offset_ns.abs() < 100.0);
        assert!(r.r_squared > 0.999);
    }

    #[test]
    fn test_fit_with_offset() {
        // L_eff = 10230 μm, τ_offset = -150 ns = -0.15 μs
        // dt = 10230 / v_true - 0.15
        let points = vec![
            (1.40, 10230.0 / 1.40 - 0.15), // ≈ 7307.14 - 0.15 = 7306.99
            (1.98, 10230.0 / 1.98 - 0.15), // ≈ 5166.67 - 0.15 = 5166.52
            (2.80, 10230.0 / 2.80 - 0.15), // ≈ 3653.57 - 0.15 = 3653.42
            (4.00, 10230.0 / 4.00 - 0.15), // = 2557.50 - 0.15 = 2557.35
        ];
        let r = fit(&points);
        assert!((r.l_eff_um - 10230.0).abs() < 5.0, "L_eff={}", r.l_eff_um);
        assert!(
            (r.tau_offset_ns - (-150.0)).abs() < 200.0,
            "tau={}",
            r.tau_offset_ns
        );
        assert!(r.r_squared > 0.999);
    }
}
