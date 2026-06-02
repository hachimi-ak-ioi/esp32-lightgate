/// 时域线性回归校准拟合。
///
/// 核心公式：dt_meas = L_eff / v_true + τ_offset
/// 令 x = 1/v_true, y = dt_meas:
///     y = L_eff · x + τ_offset
///
/// 最小二乘:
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
    /// 异常值索引：|residual| > 3σ 的数据点序号（仅当 n > 2 时计算）
    #[serde(default)]
    pub outlier_indices: Vec<usize>,
    /// 拟合质量警告（如数据点不足、自由度为零等）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// 拟合诊断信息（R² 区间解读等）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<String>,
}

/// 时域最小二乘拟合。
///
/// 输入 `points` 中的每个元素是 `(v_true_ms, dt_meas_us)`。
/// 返回 `Err(msg)` 当点数不足 2 时。
pub fn fit(points: &[(f64, f64)]) -> Result<FitResult, String> {
    let n = points.len();
    if n < 2 {
        return Err("至少需要 2 个数据点".into());
    }

    // 单遍扫描计算各项和（避免额外 Vec 分配 + 4 次迭代）
    let mut sum_x = 0.0_f64; // x = 1/v_true
    let mut sum_y = 0.0_f64;
    let mut sum_xy = 0.0_f64;
    let mut sum_x2 = 0.0_f64;

    for &(v_true_ms, dt_us) in points {
        if v_true_ms <= 0.0 || !v_true_ms.is_finite() {
            return Err(format!("v_true_ms 必须为正数: 收到 {v_true_ms}"));
        }
        let x = 1.0 / v_true_ms;
        sum_x += x;
        sum_y += dt_us;
        sum_xy += x * dt_us;
        sum_x2 += x * x;
    }
    // 重新计算 n 为 f64 用于后续除法
    let nf = n as f64;

    let denom = nf * sum_x2 - sum_x * sum_x;
    if denom.abs() < 1e-30 {
        return Err("数据点共线或 x 值无变化，无法拟合".into());
    }
    let slope = (nf * sum_xy - sum_x * sum_y) / denom;
    let intercept = (sum_y - slope * sum_x) / nf;
    let (l_eff_um, tau_offset_us) = (slope, intercept);

    // τ_offset: μs → ns
    let tau_offset_ns = tau_offset_us * 1000.0;

    // 残差和 R²（单遍扫描）
    let y_mean = sum_y / nf;
    let mut residuals_us = Vec::with_capacity(n);
    let mut ss_res = 0.0_f64;
    let mut ss_tot = 0.0_f64;

    for &(v_true_ms, dt_us) in points {
        let x = 1.0 / v_true_ms;
        let dt_fit = l_eff_um * x + tau_offset_us;
        let r = dt_us - dt_fit;
        residuals_us.push(r);
        ss_res += r * r;
        ss_tot += (dt_us - y_mean) * (dt_us - y_mean);
    }

    let r_squared = if ss_tot < 1e-30 {
        1.0
    } else {
        1.0 - ss_res / ss_tot
    };

    let outlier_indices = compute_outliers(&residuals_us, n);
    let warning = compute_warning(n, r_squared);
    let diagnostics = compute_diagnostics(r_squared);

    Ok(FitResult {
        l_eff_um,
        tau_offset_ns,
        r_squared,
        residuals_us,
        outlier_indices,
        warning,
        diagnostics,
    })
}

/// 计算异常值索引：|residual| > 3σ
fn compute_outliers(residuals: &[f64], n: usize) -> Vec<usize> {
    if n < 3 {
        return Vec::new();
    }
    let nf = n as f64;
    let ss_res: f64 = residuals.iter().map(|r| r * r).sum();
    let sigma = (ss_res / (nf - 2.0)).sqrt();
    if sigma < 1e-12 {
        return Vec::new();
    }
    residuals
        .iter()
        .enumerate()
        .filter(|&(_, r)| r.abs() > 3.0 * sigma)
        .map(|(i, _)| i)
        .collect()
}

/// 根据数据点数量和 R² 生成警告信息
fn compute_warning(n: usize, _r_squared: f64) -> Option<String> {
    match n {
        0..=1 => None,
        2 => Some("需要 ≥5 数据点".into()),
        3..=5 => Some("数据点偏少，建议 ≥5".into()),
        _ => None,
    }
}

fn compute_diagnostics(r_squared: f64) -> Option<String> {
    if r_squared >= 0.999 {
        None
    } else if r_squared >= 0.99 {
        Some("R² > 0.99".into())
    } else if r_squared >= 0.95 {
        Some("R² 偏低 — 检查装置".into())
    } else {
        Some("R² < 0.95 — 检查装置并重测".into())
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
        let points = vec![(1.0, 10000.0), (2.0, 5000.0), (4.0, 2500.0)];
        let r = fit(&points).unwrap();
        assert!((r.l_eff_um - 10000.0).abs() < 1.0);
        assert!(r.tau_offset_ns.abs() < 100.0);
        assert!(r.r_squared > 0.999);
    }

    #[test]
    fn test_fit_with_offset() {
        // L_eff = 10230 μm, τ_offset = -150 ns = -0.15 μs
        let points = vec![
            (1.40, 10230.0 / 1.40 - 0.15),
            (1.98, 10230.0 / 1.98 - 0.15),
            (2.80, 10230.0 / 2.80 - 0.15),
            (4.00, 10230.0 / 4.00 - 0.15),
        ];
        let r = fit(&points).unwrap();
        assert!((r.l_eff_um - 10230.0).abs() < 5.0, "L_eff={}", r.l_eff_um);
        assert!(
            (r.tau_offset_ns - (-150.0)).abs() < 200.0,
            "tau={}",
            r.tau_offset_ns
        );
        assert!(r.r_squared > 0.999);
    }

    #[test]
    fn test_fit_not_enough_points() {
        let r = fit(&[(1.0, 5000.0)]);
        assert!(r.is_err());
    }

    // ---- New calibration tests ----

    fn lcg_next(seed: &mut u64) -> f64 {
        // Simple LCG returning values in (0, 1)
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let val = (*seed >> 33) as f64 / (1u64 << 31) as f64;
        // Clamp away from 0 to avoid ln(0) in Box-Muller
        val.max(f64::EPSILON)
    }

    #[test]
    fn test_linear_no_offset() {
        // dt = L / v, no offset
        let l_true = 10000.0;
        let v_vals = vec![1.0, 2.0, 4.0, 8.0, 16.0];
        let points: Vec<(f64, f64)> = v_vals.iter().map(|&v| (v, l_true / v)).collect();
        let r = fit(&points).unwrap();
        assert!((r.l_eff_um - l_true).abs() < 1e-9, "L_eff={}", r.l_eff_um);
        assert!(r.tau_offset_ns.abs() < 1e-6, "tau={}", r.tau_offset_ns);
        assert!((r.r_squared - 1.0).abs() < 1e-12);
    }

    #[test]
    fn test_linear_with_offset() {
        // dt = L / v + tau  (tau in us)
        let l_true = 10230.0;
        let tau_us = -0.15;
        let v_vals = vec![1.4, 1.98, 2.8, 4.0, 5.5, 7.2];
        let points: Vec<(f64, f64)> = v_vals.iter().map(|&v| (v, l_true / v + tau_us)).collect();
        let r = fit(&points).unwrap();
        assert!((r.l_eff_um - l_true).abs() < 1e-9, "L_eff={}", r.l_eff_um);
        assert!((r.tau_offset_ns - tau_us * 1000.0).abs() < 1e-3, "tau={}", r.tau_offset_ns);
        assert!((r.r_squared - 1.0).abs() < 1e-12);
    }

    #[test]
    fn test_noisy_data() {
        // Generate data with 2% Gaussian noise, assert L within 2% error
        let l_true = 10000.0;
        let n = 50;
        let v_vals: Vec<f64> = (0..n).map(|i| 1.0 + 9.0 * i as f64 / (n - 1) as f64).collect();
        let mut seed = 12345u64;
        let mut points = Vec::with_capacity(n);
        for &v in &v_vals {
            let dt_clean = l_true / v;
            // Box-Muller transform
            let u1 = lcg_next(&mut seed);
            let u2 = lcg_next(&mut seed);
            let noise = (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos();
            let dt_noisy = dt_clean * (1.0 + 0.02 * noise);
            points.push((v, dt_noisy));
        }
        let r = fit(&points).unwrap();
        let rel_err = (r.l_eff_um - l_true).abs() / l_true;
        assert!(rel_err < 0.02, "L_eff={}, true={}, rel_err={}", r.l_eff_um, l_true, rel_err);
    }

    #[test]
    fn test_single_point() {
        let r = fit(&[(2.5, 4000.0)]);
        assert!(r.is_err(), "Single point should produce an error");
    }

    #[test]
    fn test_two_points() {
        // 2 data points -> exact fit (zero degrees of freedom)
        let l_true = 10000.0;
        let tau_us = 0.5;
        let points = vec![(1.0, l_true / 1.0 + tau_us), (4.0, l_true / 4.0 + tau_us)];
        let r = fit(&points).unwrap();
        assert!((r.l_eff_um - l_true).abs() < 1e-9, "L_eff={}", r.l_eff_um);
        assert!((r.tau_offset_ns - tau_us * 1000.0).abs() < 1e-3, "tau={}", r.tau_offset_ns);
        assert!((r.r_squared - 1.0).abs() < 1e-12);
    }

    #[test]
    fn test_outlier_effect() {
        // 10 clean points on a line, then 1 extreme outlier
        let l_true = 10000.0;
        let mut points: Vec<(f64, f64)> = (1..=10)
            .map(|i| {
                let v = i as f64;
                (v, l_true / v)
            })
            .collect();
        let r_clean = fit(&points).unwrap();
        assert!((r_clean.r_squared - 1.0).abs() < 1e-10);

        // Outlier at v=1.5 with dt 10x larger than expected
        points.push((1.5, l_true / 1.5 * 10.0));
        let r_outlier = fit(&points).unwrap();

        let clean_err = (r_clean.l_eff_um - l_true).abs();
        let outlier_err = (r_outlier.l_eff_um - l_true).abs();
        assert!(
            outlier_err > clean_err,
            "Outlier should increase L_eff error: clean={}, outlier={}",
            clean_err,
            outlier_err
        );
        assert!(r_outlier.r_squared < 0.99, "R² should drop with outlier: {}", r_outlier.r_squared);
    }

    #[test]
    fn test_r_squared_perfect() {
        let points = vec![(1.0, 10000.0), (2.0, 5000.0), (4.0, 2500.0)];
        let r = fit(&points).unwrap();
        assert!((r.r_squared - 1.0).abs() < 1e-12, "R²={}", r.r_squared);
    }

    #[test]
    fn test_r_squared_random() {
        // Uncorrelated x, y data should give R² near 0
        let mut seed = 98765u64;
        let points: Vec<(f64, f64)> = (0..100)
            .map(|_| {
                let x = 1.0 + 9.0 * lcg_next(&mut seed);
                let y = 2000.0 + 6000.0 * lcg_next(&mut seed);
                (x, y)
            })
            .collect();
        let r = fit(&points).unwrap();
        assert!(r.r_squared < 0.2, "R²={} should be near 0 for random data", r.r_squared);
    }

    #[test]
    fn test_residual_sum_near_zero() {
        // OLS with intercept ensures sum of residuals = 0
        let l_true = 10230.0;
        let tau_us = -0.15;
        let v_vals = vec![1.4, 1.98, 2.8, 4.0, 5.5, 7.2];
        let points: Vec<(f64, f64)> = v_vals.iter().map(|&v| (v, l_true / v + tau_us)).collect();
        let r = fit(&points).unwrap();
        let sum_resid: f64 = r.residuals_us.iter().sum();
        assert!(sum_resid.abs() < 1e-10, "Residual sum = {} should be ~0", sum_resid);
    }

    // ---- v_true_from_height tests ----

    #[test]
    fn test_zero_height() {
        let v = v_true_from_height(0.0, 9.81);
        assert!((v - 0.0).abs() < 1e-12, "v={}", v);
    }

    #[test]
    fn test_negative_height() {
        let v = v_true_from_height(-100.0, 9.81);
        // sqrt of a negative argument -> NaN for f64
        assert!(v.is_nan(), "Expected NaN for negative height, got {}", v);
    }

    #[test]
    fn test_known_heights() {
        let g = 9.81;
        let cases = vec![
            (200.0, f64::sqrt(2.0 * g * 0.2)),
            (400.0, f64::sqrt(2.0 * g * 0.4)),
            (500.0, f64::sqrt(2.0 * g * 0.5)),
            (1000.0, f64::sqrt(2.0 * g * 1.0)),
        ];
        for (h_mm, expected) in &cases {
            let v = v_true_from_height(*h_mm, g);
            assert!(
                (v - expected).abs() < 1e-12,
                "h={}mm: v={}, expected={}",
                h_mm,
                v,
                expected
            );
        }
    }

    #[test]
    fn test_large_height() {
        let v = v_true_from_height(100000.0, 9.81); // 100 m
        let expected = f64::sqrt(2.0 * 9.81 * 100.0);
        assert!((v - expected).abs() < 1e-6, "v={}, expected={}", v, expected);
        assert!(v > 44.0, "100m fall should have v > 44 m/s, got {}", v);
    }

    // ─── C1: Outlier detection (3-sigma) ──────────────────────────────

    #[test]
    fn test_no_outliers_in_perfect_data() {
        let points = vec![(1.0, 10000.0), (2.0, 5000.0), (4.0, 2500.0)];
        let r = fit(&points).unwrap();
        assert!(r.outlier_indices.is_empty(), "perfect data: no outliers expected");
    }

    #[test]
    fn test_outlier_detected_with_extreme_point() {
        // 20 clean points on a line, plus one extreme outlier
        let l_true = 10000.0;
        let mut points: Vec<(f64, f64)> = (1..=20)
            .map(|i| {
                let v = i as f64;
                (v, l_true / v)
            })
            .collect();
        // Overwrite point with an extreme outlier
        // (dt = 100x expected - well beyond 3-sigma even with inflated std)
        points[3] = (4.0, l_true / 4.0 * 1_000.0);
        let r = fit(&points).unwrap();
        assert!(!r.outlier_indices.is_empty(), "outlier should be detected");
        assert!(r.outlier_indices.contains(&3), "point 3 should be marked as outlier");
    }

    #[test]
    fn test_outlier_indices_empty_for_n_lt_3() {
        let points = vec![(1.0, 10000.0), (2.0, 5000.0)];
        let r = fit(&points).unwrap();
        assert!(r.outlier_indices.is_empty(), "n=2: no outlier detection possible");
    }

    // ─── C3: N-based warnings ──────────────────────────────────────────

    #[test]
    fn test_warning_for_n_equals_2() {
        let points = vec![(1.0, 10000.0), (2.0, 5000.0)];
        let r = fit(&points).unwrap();
        assert!(r.warning.is_some(), "n=2 should produce a warning");
        assert!(r.warning.as_ref().unwrap().contains("≥5"), "warning should mention N>=5");
    }

    #[test]
    fn test_warning_for_n_less_than_6() {
        let points = vec![(1.0, 10000.0), (2.0, 5000.0), (3.0, 3333.0), (4.0, 2500.0)];
        let r = fit(&points).unwrap();
        assert!(r.warning.is_some(), "n=4 should produce a warning about low N");
    }

    #[test]
    fn test_no_warning_for_n_ge_6() {
        let points: Vec<(f64, f64)> = (1..=10)
            .map(|i| (i as f64, 10000.0 / i as f64))
            .collect();
        let r = fit(&points).unwrap();
        assert!(r.warning.is_none(), "n=10 should not produce a warning");
    }

    // ─── C4: R² diagnostics ────────────────────────────────────────────

    #[test]
    fn test_no_diagnostics_for_perfect_fit() {
        let points = vec![(1.0, 10000.0), (2.0, 5000.0), (4.0, 2500.0)];
        let r = fit(&points).unwrap();
        assert!((r.r_squared - 1.0).abs() < 1e-12);
        assert!(r.diagnostics.is_none(), "R²=1.0 should not produce diagnostics");
    }

    #[test]
    fn test_medium_r_squared_produces_diagnostics() {
        // Generate data with moderate scatter to get R² in 0.95-0.99 range
        let l_true = 10000.0;
        let mut seed = 54321u64;
        let mut points = Vec::new();
        for i in 1..=20 {
            let v = i as f64;
            let dt_clean = l_true / v;
            let u1 = lcg_next(&mut seed);
            let u2 = lcg_next(&mut seed);
            let noise = (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos();
            let dt_noisy = dt_clean * (1.0 + 0.10 * noise); // 10% noise → moderate R²
            points.push((v, dt_noisy));
        }
        let r = fit(&points).unwrap();
        if r.r_squared < 0.99 {
            assert!(r.diagnostics.is_some(), "R²={} should produce diagnostics", r.r_squared);
        }
    }

    #[test]
    fn test_poor_r_squared_diagnostics() {
        // Nearly random data → R² near 0 → strong diagnostics
        let mut seed = 12345u64;
        let points: Vec<(f64, f64)> = (0..30)
            .map(|_| {
                let x = 1.0 + 9.0 * lcg_next(&mut seed);
                let y = 2000.0 + 6000.0 * lcg_next(&mut seed);
                (x, y)
            })
            .collect();
        let r = fit(&points).unwrap();
        assert!(r.r_squared < 0.5, "R²={} should be low for random data", r.r_squared);
        assert!(r.diagnostics.is_some(), "poor R² should produce diagnostics");
        let diag = r.diagnostics.as_ref().unwrap();
        assert!(diag.contains("R²") || diag.contains("检查装置"), "diagnostics should mention R² or check");
    }

    // ─── C3 + C4: Combined warning + diagnostics ───────────────────────

    #[test]
    fn test_n_equals_2_has_both_warning_and_no_outliers() {
        let points = vec![(1.0, 10000.0), (2.0, 5000.0)];
        let r = fit(&points).unwrap();
        assert!(r.warning.is_some(), "n=2: should have warning");
        assert!(
            r.outlier_indices.is_empty(),
            "n=2: no outlier detection possible"
        );
    }
}
