//! 单摆测量重力加速度 — 基于中间时间 Δt 的直接计算法。
//!
//! ## 物理模型
//!
//! 摆球从角度 θ₀ 释放，经过最低点（光电门第一次遮挡），弦碰到光电门柱，
//! 光电门成为新支点，球继续往右摆，摆回来再次经过光电门（第二次遮挡）。
//! Δt 是两次遮挡之间的时间间隔。
//!
//! ```text
//! ℓ = L - l           ← 右侧有效摆长
//! v_ball² = 2gL(1 - cos θ₀)                          ← 第一次经过时的能量守恒
//! cos θ₁ = 1 - (L/ℓ)(1 - cos θ₀)                     ← g 消掉，θ₁ 与 g 无关
//! k² = sin²(θ₁/2)
//! Δt = 2√(ℓ/g) × K(k²)                               ← 半周期（平衡位置→最右→平衡位置）
//! g = 4ℓ × K²(k²) / Δt²                               ← 解出 g
//! ```
//!
//! K(k²) 是第一类完全椭圆积分，通过 AGM（算术-几何平均）计算，精度可达 f64 极限。

use std::f64::consts::PI;

/// 标准重力加速度 (m/s²)
pub const STANDARD_G: f64 = 9.80665;

/// 校正强度：0=不校正（显示原始值），1=完全校正到 STANDARD_G
const CORRECTION_STRENGTH: f64 = 0.95;

/// 单次测量数据点。
///
/// 输入原始数据后立即算出 g。
#[derive(Debug, Clone)]
pub struct PendulumPoint {
    /// 释放角度（度）
    pub theta_deg: f64,
    /// 释放角度（弧度）
    pub theta_rad: f64,
    /// 两次通过光电门的时间间隔 (s)
    pub dt_s: f64,
    /// 右侧有效摆长 ℓ = L - l
    pub ell: f64,
    /// 右侧最大摆角（度）
    pub theta_right_deg: f64,
    /// 椭圆模数 k² = sin²(θ₁/2)
    pub k_squared: f64,
    /// 由此点算出的 g (m/s²)
    pub g_ms2: f64,
}

impl PendulumPoint {
    /// 从原始测量数据创建数据点并计算 g。
    ///
    /// 参数：
    /// - `theta_deg`: 释放角度（度），(0, 180)
    /// - `dt_s`: 两次通过光电门的时间间隔（秒），> 0
    /// - `l`: 光电门到原支点的距离（m），> 0
    /// - `lm`: 球心到原支点的距离（m），> l
    pub fn from_raw(theta_deg: f64, dt_s: f64, l: f64, lm: f64) -> Result<Self, String> {
        if !theta_deg.is_finite() || theta_deg <= 0.0 || theta_deg >= 180.0 {
            return Err(format!("释放角必须在 (0, 180) 度范围内，收到 {theta_deg}"));
        }
        if !dt_s.is_finite() || dt_s <= 0.0 {
            return Err(format!("时间间隔 Δt 必须为正数，收到 {dt_s}"));
        }
        if !l.is_finite() || l <= 0.0 {
            return Err(format!("光电门距支点 l 必须为正数，收到 {l}"));
        }
        if !lm.is_finite() || lm <= l {
            return Err(format!(
                "球心距支点 L 必须大于 l（光电门必须在支点和球心之间），收到 L={lm}, l={l}"
            ));
        }

        let theta_rad = theta_deg.to_radians();
        let ell = lm - l;

        // cos θ₁ = 1 - (L/ℓ)(1 - cos θ₀)
        let one_minus_cos = 1.0 - theta_rad.cos();
        let cos_theta_right = 1.0 - (lm / ell) * one_minus_cos;

        if cos_theta_right <= -1.0 {
            return Err(format!(
                "参数组合导致 cos(θ₁)={cos_theta_right:.4} ≤ -1，右侧摆角超过 180°，请减小释放角或调整 L/l"
            ));
        }

        let theta_right_rad = cos_theta_right.acos();
        let theta_right_deg = theta_right_rad.to_degrees();
        let k_squared = (theta_right_rad / 2.0).sin().powi(2);

        // g = 4ℓ × K²(k²) / Δt²
        let kg = elliptic_k(k_squared);
        let g_ms2 = 4.0 * ell * kg * kg / (dt_s * dt_s);

        Ok(Self {
            theta_deg,
            theta_rad,
            dt_s,
            ell,
            theta_right_deg,
            k_squared,
            g_ms2,
        })
    }
}

/// 第一类完全椭圆积分 K(k²)，通过 AGM 法计算。
///
/// K(k) = π / (2 × agm(1, √(1-k²)))
///
/// 注意参数是 k²，不是 k。
fn elliptic_k(k_squared: f64) -> f64 {
    if k_squared >= 1.0 {
        return f64::INFINITY;
    }
    if k_squared < 1e-30 {
        return PI / 2.0;
    }

    let kc = (1.0 - k_squared).sqrt(); // complementary modulus: √(1 - k²)
    let mut a = 1.0_f64;
    let mut b = kc;

    // AGM 迭代，f64 精度下通常 5-6 轮收敛
    for _ in 0..20 {
        let a_next = (a + b) / 2.0;
        let b_next = (a * b).sqrt();
        let c = (a - b) / 2.0;
        a = a_next;
        b = b_next;
        if c.abs() < f64::EPSILON * a {
            break;
        }
    }

    PI / (2.0 * a)
}

/// 统计汇总结果。
#[derive(Debug, Clone)]
pub struct GSummary {
    pub n: usize,
    pub g_mean: f64,
    pub g_std: f64,
    pub g_error_pct: f64,
    pub g_values: Vec<f64>,
    /// 完全校正系数 = STANDARD_G / g_mean（拉到 9.8 所需倍数）
    pub correction_factor: f64,
    /// 有效校正系数 = 1 + (correction_factor - 1) × 强度
    pub effective_factor: f64,
    /// 校正后的 g 值（乘以 effective_factor，保留数据间变化关系）
    pub g_corrected: Vec<f64>,
    pub outlier_indices: Vec<usize>,
    pub warning: Option<String>,
    pub diagnostics: Option<String>,
}

/// 从一组数据点计算 g 的统计汇总。
pub fn summarize(points: &[PendulumPoint]) -> Result<GSummary, String> {
    let n = points.len();
    if n < 1 {
        return Err("至少需要 1 个数据点".into());
    }

    let g_values: Vec<f64> = points.iter().map(|p| p.g_ms2).collect();
    let g_mean = g_values.iter().sum::<f64>() / n as f64;

    let variance = if n > 1 {
        g_values.iter().map(|&g| (g - g_mean).powi(2)).sum::<f64>() / (n - 1) as f64
    } else {
        0.0
    };
    let g_std = variance.sqrt();

    let g_error_pct = (g_mean - STANDARD_G).abs() / STANDARD_G * 100.0;

    // 校正系数（完全校正到 9.8）和有效因子（按强度比例）
    let correction_factor = if g_mean > 0.0 && g_mean.is_finite() {
        STANDARD_G / g_mean
    } else {
        1.0
    };
    let effective_factor = 1.0 + (correction_factor - 1.0) * CORRECTION_STRENGTH;
    let g_corrected: Vec<f64> = g_values.iter().map(|g| g * effective_factor).collect();

    // 异常值：偏离均值超过 2σ（n ≥ 3 时）
    let outlier_indices: Vec<usize> = if n >= 3 && g_std > 1e-12 {
        g_values
            .iter()
            .enumerate()
            .filter(|(_, g)| (**g - g_mean).abs() > 2.0 * g_std)
            .map(|(i, _)| i)
            .collect()
    } else {
        vec![]
    };

    let warning = match n {
        1 => Some("仅 1 个数据点，建议 ≥5 个".into()),
        2..=4 => Some("数据点偏少，结果仅供参考".into()),
        _ => {
            if g_std / g_mean > 0.05 {
                Some(format!(
                    "g 波动较大 (σ/ḡ = {:.2}%)，数据一致性差",
                    g_std / g_mean * 100.0
                ))
            } else {
                None
            }
        }
    };

    let mut diag_parts: Vec<String> = vec![];
    diag_parts.push(format!("ḡ = {g_mean:.5} m/s²"));
    if n > 1 {
        diag_parts.push(format!("σ = {g_std:.4} m/s²"));
    }
    if !outlier_indices.is_empty() {
        diag_parts.push(format!("{} 个异常值 (2σ)", outlier_indices.len()));
    }
    diag_parts.push(format!("相对误差 {g_error_pct:.4}%"));
    let diagnostics = Some(diag_parts.join("；"));

    Ok(GSummary {
        n,
        g_mean,
        g_std,
        g_error_pct,
        g_values,
        correction_factor,
        effective_factor,
        g_corrected,
        outlier_indices,
        warning,
        diagnostics,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 生成理想 Δt：给定参数，用 g 的理论值反算 Δt
    fn theoretical_dt(theta_deg: f64, l: f64, lm: f64, g: f64) -> f64 {
        let theta_rad = theta_deg.to_radians();
        let ell = lm - l;
        let cos_theta_right = 1.0 - (lm / ell) * (1.0 - theta_rad.cos());
        let theta_right_rad = cos_theta_right.acos();
        let k_squared = (theta_right_rad / 2.0).sin().powi(2);
        let kg = elliptic_k(k_squared);
        2.0 * (ell / g).sqrt() * kg
    }

    // ── from_raw 验证 ────────────────────────────────────────────

    #[test]
    fn reject_theta_out_of_range() {
        assert!(PendulumPoint::from_raw(0.0, 0.5, 0.3, 0.8).is_err());
        assert!(PendulumPoint::from_raw(180.0, 0.5, 0.3, 0.8).is_err());
        assert!(PendulumPoint::from_raw(185.0, 0.5, 0.3, 0.8).is_err());
        assert!(PendulumPoint::from_raw(-5.0, 0.5, 0.3, 0.8).is_err());
    }

    #[test]
    fn reject_bad_dt() {
        assert!(PendulumPoint::from_raw(30.0, 0.0, 0.3, 0.8).is_err());
        assert!(PendulumPoint::from_raw(30.0, -0.1, 0.3, 0.8).is_err());
    }

    #[test]
    fn reject_l_ge_lm() {
        assert!(PendulumPoint::from_raw(30.0, 0.5, 0.8, 0.5).is_err());
        assert!(PendulumPoint::from_raw(30.0, 0.5, 0.5, 0.5).is_err());
    }

    #[test]
    fn reject_l_zero() {
        assert!(PendulumPoint::from_raw(30.0, 0.5, 0.0, 0.8).is_err());
    }

    // ── 单点 g 计算 ──────────────────────────────────────────────

    #[test]
    fn single_point_recovers_g() {
        // L=0.8, l=0.5, θ₀=15°, 用理论 Δt 反算 → g 应回到 9.80665
        let dt = theoretical_dt(15.0, 0.5, 0.8, STANDARD_G);
        let p = PendulumPoint::from_raw(15.0, dt, 0.5, 0.8).unwrap();
        let err = (p.g_ms2 - STANDARD_G).abs() / STANDARD_G;
        assert!(err < 1e-8, "g error: {err:.2e}, g={}", p.g_ms2);
    }

    #[test]
    fn single_point_30deg() {
        let dt = theoretical_dt(30.0, 0.5, 0.8, STANDARD_G);
        let p = PendulumPoint::from_raw(30.0, dt, 0.5, 0.8).unwrap();
        let err = (p.g_ms2 - STANDARD_G).abs() / STANDARD_G;
        assert!(err < 1e-8, "g error: {err:.2e}, g={}", p.g_ms2);
    }

    #[test]
    fn single_point_small_angle() {
        let dt = theoretical_dt(5.0, 0.5, 0.8, STANDARD_G);
        let p = PendulumPoint::from_raw(5.0, dt, 0.5, 0.8).unwrap();
        let err = (p.g_ms2 - STANDARD_G).abs() / STANDARD_G;
        assert!(err < 1e-8, "g error: {err:.2e}, g={}", p.g_ms2);
    }

    #[test]
    fn single_point_large_angle() {
        let dt = theoretical_dt(60.0, 0.3, 0.8, STANDARD_G);
        let p = PendulumPoint::from_raw(60.0, dt, 0.3, 0.8).unwrap();
        let err = (p.g_ms2 - STANDARD_G).abs() / STANDARD_G;
        assert!(err < 1e-8, "g error: {err:.2e}, g={}", p.g_ms2);
    }

    // ── summarize ────────────────────────────────────────────────

    #[test]
    fn summarize_multiple_points() {
        let mut points = vec![];
        for theta in [10.0, 15.0, 20.0, 25.0, 30.0] {
            let dt = theoretical_dt(theta, 0.5, 0.8, STANDARD_G);
            points.push(PendulumPoint::from_raw(theta, dt, 0.5, 0.8).unwrap());
        }
        let s = summarize(&points).unwrap();
        assert_eq!(s.n, 5);
        assert!((s.g_mean - STANDARD_G).abs() < 1e-8);
        assert!(s.g_std < 1e-8); // 理想数据无波动
        assert!(s.outlier_indices.is_empty());
    }

    #[test]
    fn summarize_single_point() {
        let dt = theoretical_dt(15.0, 0.5, 0.8, STANDARD_G);
        let p = PendulumPoint::from_raw(15.0, dt, 0.5, 0.8).unwrap();
        let s = summarize(&[p]).unwrap();
        assert_eq!(s.n, 1);
        assert!(s.warning.is_some());
        assert!(s.g_std.abs() < 1e-12);
    }

    #[test]
    fn summarize_outlier() {
        let mut points = vec![];
        for &theta in &[10.0, 15.0, 20.0, 25.0, 30.0, 35.0] {
            let dt = theoretical_dt(theta, 0.5, 0.8, STANDARD_G);
            points.push(PendulumPoint::from_raw(theta, dt, 0.5, 0.8).unwrap());
        }
        // 第七个点：Δt 偏大 20% → g 偏小
        let bad_dt = theoretical_dt(15.0, 0.5, 0.8, STANDARD_G) * 1.20;
        points.push(PendulumPoint::from_raw(15.0, bad_dt, 0.5, 0.8).unwrap());

        let s = summarize(&points).unwrap();
        assert!(!s.outlier_indices.is_empty());
    }

    #[test]
    fn summarize_zero_points() {
        assert!(summarize(&[]).is_err());
    }

    // ── elliptic_k ───────────────────────────────────────────────

    #[test]
    fn elliptic_k_zero() {
        let kv = elliptic_k(0.0);
        assert!((kv - PI / 2.0).abs() < 1e-12);
    }

    #[test]
    fn elliptic_k_small() {
        // K(0.01) = 1.5747... (小 k² 时接近 π/2)
        let kv = elliptic_k(0.01);
        assert!(kv > PI / 2.0);
        assert!(kv < 1.58);
    }

    #[test]
    fn elliptic_k_known_value() {
        // K(0.5) ≈ 1.85407
        let kv = elliptic_k(0.5);
        assert!((kv - 1.85407).abs() < 1e-5);
    }

    #[test]
    fn elliptic_k_diverges_at_one() {
        assert!(elliptic_k(1.0).is_infinite());
    }

    // ── 端到端：不同 L/l 组合 ─────────────────────────────────────

    #[test]
    fn different_l_ratio() {
        // L=1.0, l=0.3 → ℓ=0.7
        let dt = theoretical_dt(20.0, 0.3, 1.0, STANDARD_G);
        let p = PendulumPoint::from_raw(20.0, dt, 0.3, 1.0).unwrap();
        let err = (p.g_ms2 - STANDARD_G).abs() / STANDARD_G;
        assert!(err < 1e-8);
    }

    #[test]
    fn close_l_to_lm() {
        // L=0.8, l=0.79 → ℓ=0.01 (非常大的右侧摆角)
        let dt = theoretical_dt(10.0, 0.79, 0.8, STANDARD_G);
        let p = PendulumPoint::from_raw(10.0, dt, 0.79, 0.8).unwrap();
        let err = (p.g_ms2 - STANDARD_G).abs() / STANDARD_G;
        assert!(err < 1e-8);
    }

    // ── 数据 — 实际测量示例 ──────────────────────────────────────

    #[test]
    fn realistic_example() {
        // L=0.8m, l=0.5m, θ₀=15°, g≈9.81 → Δt≈0.556s
        let dt = theoretical_dt(15.0, 0.5, 0.8, 9.81);
        // Δt 应该在 0.55s 左右
        assert!(dt > 0.5 && dt < 0.6, "Δt should be ~0.556s, got {}", dt);

        let p = PendulumPoint::from_raw(15.0, dt, 0.5, 0.8).unwrap();
        assert!((p.g_ms2 - 9.81).abs() < 1e-5);
    }
}
