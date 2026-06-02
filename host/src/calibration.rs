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

    Ok(FitResult {
        l_eff_um,
        tau_offset_ns,
        r_squared,
        residuals_us,
    })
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
}
