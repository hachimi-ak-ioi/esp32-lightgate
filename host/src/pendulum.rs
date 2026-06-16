//! 单摆测量重力加速度实验。
//!
//! ## 物理模型
//!
//! 对每次释放（角度 $\theta_0$，测得最低点速度 $v_{meas}$）：
//!
//! $$v_{corrected} = v_{meas} \cdot \frac{L}{l}$$
//!
//! $$X = \frac{2L(1 - \cos\theta_0)}{v_{corrected}^2}, \quad
//!   Y = \frac{4L^2(\sin\theta_0 - \theta_0\cos\theta_0)}{v_{corrected}^2}$$
//!
//! 线性回归模型：$X = \frac{k}{m}Y + \frac{1}{g}$
//!
//! 斜率 = $k/m$（有效摩擦系数 / 质量比），截距 = $1/g$，输出 $g = 1 / 截距$。
//!
//! ## 实验流程
//!
//! 设遮光条距支点 l、球心距支点 L → 调释放角 θ₀ → 就绪 → 释放摆球
//! → 光闸捕获 v₁ → 计算 (X, Y) → 确认 → 加入数据集
//! → 重复多角度 → 线性拟合 → 输出 g
//!
//! ## 架构
//!
//! 遵循 calibration 模式（逐点采集 + 拟合），而非 experiment 模式（连续流）。
//! 每次释放是一次独立操作，用户手动设置角度。

use serde::Serialize;

/// 单次测量数据点
#[derive(Debug, Clone, Serialize)]
pub struct PendulumPoint {
    /// 释放角度（度）
    pub theta_deg: f64,
    /// 释放角度（弧度），内部计算
    pub theta_rad: f64,
    /// 光闸测得速度 (m/s)
    pub v_meas_ms: f64,
    /// 遮光时长 (μs)，用于调试
    pub dt_us: u64,
    /// 球心修正速度: v_meas × L / l_flag
    pub v_corrected_ms: f64,
    /// X = 2L(1 - cos θ₀) / v²  (L = 球心距支点)
    pub x: f64,
    /// Y = 4L²(sin θ₀ - θ₀ cos θ₀) / v²
    pub y: f64,
}

/// 线性拟合结果：$X = slope \cdot Y + intercept$
/// 其中 $intercept = 1/g$
#[derive(Debug, Clone, Serialize)]
pub struct PendulumFitResult {
    /// 斜率: k/m（有效摩擦系数 / 质量比）
    pub slope: f64,
    /// 截距: 1/g
    pub intercept: f64,
    /// $g = 1/intercept$ (m/s²)
    pub g_ms2: f64,
    /// 与标准 g=9.80665 的相对误差 (%)
    pub g_error_pct: f64,
    /// 拟合决定系数
    pub r_squared: f64,
    /// 各数据点残差 (X - X_fit)
    pub residuals: Vec<f64>,
    /// 异常值索引：|residual| > 3σ
    #[serde(default)]
    pub outlier_indices: Vec<usize>,
    /// 警告信息（如数据点偏少）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// 诊断信息
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<String>,
}

/// 实验状态快照，序列化为 JSON 推送至 WebSocket
#[derive(Debug, Clone, Serialize)]
pub struct PendulumState {
    #[serde(rename = "type")]
    pub msg_type: String,
    /// "idle" | "ready" | "captured"
    pub phase: String,
    /// 使用的光闸号 (0 或 1)
    pub gate: u8,
    /// 遮光条到支点的距离 (m) — 光闸实际测量位置
    pub l_flag: f64,
    /// 摆球球心到支点的距离 (m)
    pub l_m: f64,
    /// 已确认的数据点列表
    pub points: Vec<PendulumPoint>,
    /// 待捕获的释放角度（度），仅在 ready/captured 阶段有效
    pub pending_theta_deg: Option<f64>,
    /// 已捕获但未确认的数据点，仅在 captured 阶段有效
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_point: Option<PendulumPoint>,
    /// 上次拟合结果
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_fit: Option<PendulumFitResult>,
    /// 日志行
    #[serde(default)]
    pub log: Vec<String>,
}

/// 单摆实验状态机
pub struct PendulumExperiment {
    phase: String,
    gate: u8,
    l_flag: f64,
    l_m: f64,
    points: Vec<PendulumPoint>,
    pending_theta_deg: Option<f64>,
    pending_point: Option<PendulumPoint>,
    last_fit: Option<PendulumFitResult>,
    log: Vec<String>,
}

impl PendulumExperiment {
    pub fn new() -> Self {
        Self {
            phase: "idle".into(),
            gate: 0,
            l_flag: 1.0,
            l_m: 1.0,
            points: vec![],
            pending_theta_deg: None,
            pending_point: None,
            last_fit: None,
            log: vec![],
        }
    }

    /// 设置光闸、遮光条位置和球心距离
    pub fn configure(&mut self, gate: u8, l_flag: f64, l_m: f64) -> Result<PendulumState, String> {
        if gate > 1 {
            return Err("光闸号必须为 0 或 1".into());
        }
        if l_flag <= 0.0 || !l_flag.is_finite() {
            return Err("遮光条距支点 l 必须为正数".into());
        }
        if l_m <= 0.0 || !l_m.is_finite() {
            return Err("球心距支点 L 必须为正数".into());
        }
        if self.phase != "idle" {
            return Err("请先重置实验再修改配置".into());
        }
        self.gate = gate;
        self.l_flag = l_flag;
        self.l_m = l_m;
        self.add_log(format!("配置: Gate{gate}, 遮光条 l={l_flag:.3}m, 球心距支点 L={l_m:.3}m"));
        Ok(self.state())
    }

    /// 进入就绪状态，准备捕获下一次光闸事件
    pub fn ready_sample(&mut self, theta_deg: f64) -> Result<PendulumState, String> {
        if !theta_deg.is_finite() || theta_deg <= 0.0 || theta_deg > 90.0 {
            return Err("释放角必须在 (0, 90] 度范围内".into());
        }
        self.pending_theta_deg = Some(theta_deg);
        self.pending_point = None;
        self.phase = "ready".into();
        self.add_log(format!("就绪: θ₀={theta_deg}°, 等待摆球通过"));
        Ok(self.state())
    }

    /// 接收速度事件，仅 "ready" 阶段且 gate_id 匹配时捕获。
    /// 返回 `Some(state)` 当成功捕获时，否则为 `None`。
    pub fn feed_speed(&mut self, gate_id: u8, speed_ms: f64, dt_us: u64) -> Option<PendulumState> {
        if gate_id != self.gate {
            return None;
        }
        if self.phase != "ready" {
            return None;
        }
        if !speed_ms.is_finite() || speed_ms <= 0.0 {
            return None;
        }

        let theta_deg = self.pending_theta_deg?;
        let theta_rad = theta_deg.to_radians();

        // 球心速度修正: v_ball = v_flag × L / l_flag
        let v_corrected_ms = speed_ms * self.l_m / self.l_flag;
        let v2 = v_corrected_ms * v_corrected_ms;

        // 计算 X, Y (L = 球心距支点)
        let cos_t = theta_rad.cos();
        let sin_t = theta_rad.sin();
        let x = 2.0 * self.l_m * (1.0 - cos_t) / v2;
        let y = 4.0 * self.l_m * self.l_m * (sin_t - theta_rad * cos_t) / v2;

        let point = PendulumPoint {
            theta_deg,
            theta_rad,
            v_meas_ms: speed_ms,
            dt_us,
            v_corrected_ms,
            x,
            y,
        };

        self.pending_point = Some(point.clone());
        self.phase = "captured".into();
        self.add_log(format!(
            "捕获: θ={theta_deg}° v={speed_ms:.3}→{:.3}m/s, X={x:.6}, Y={y:.6}",
            v_corrected_ms,
        ));

        Some(self.state())
    }

    /// 确认数据点，将其加入数据集
    pub fn confirm(&mut self) -> Result<PendulumState, String> {
        if self.phase != "captured" {
            return Err("没有待确认的数据点".into());
        }
        let point = self.pending_point.take().ok_or("内部错误: pending_point 为 None")?;
        self.points.push(point);
        self.pending_theta_deg = None;
        self.phase = "idle".into();
        self.add_log(format!("已确认: 共 {} 个数据点", self.points.len()));
        Ok(self.state())
    }

    /// 丢弃当前捕获的数据点
    pub fn discard(&mut self) -> Result<PendulumState, String> {
        if self.phase != "captured" {
            return Err("没有待丢弃的数据点".into());
        }
        let theta = self.pending_theta_deg.take().unwrap_or(0.0);
        self.pending_point = None;
        self.phase = "idle".into();
        self.add_log(format!("已丢弃: theta={theta} deg"));
        Ok(self.state())
    }

    /// 执行线性拟合: $X = slope \cdot Y + intercept$
    pub fn fit(&mut self) -> Result<PendulumFitResult, String> {
        let n = self.points.len();
        if n < 2 {
            return Err("至少需要 2 个数据点才能拟合".into());
        }

        // 累积量（单遍扫描）
        let mut sum_y = 0.0_f64;
        let mut sum_x = 0.0_f64;
        let mut sum_yy = 0.0_f64;
        let mut sum_xy = 0.0_f64;

        for p in &self.points {
            sum_y += p.y;
            sum_x += p.x;
            sum_yy += p.y * p.y;
            sum_xy += p.x * p.y;
        }

        let nf = n as f64;

        // slope = (n*sum_xy - sum_x*sum_y) / (n*sum_yy - sum_y*sum_y)
        let denom = nf * sum_yy - sum_y * sum_y;
        if denom.abs() < 1e-30 {
            return Err("数据点 Y 值无变化，无法拟合（请使用不同释放角度）".into());
        }
        let slope = (nf * sum_xy - sum_x * sum_y) / denom;
        let intercept = (sum_x - slope * sum_y) / nf;

        // g = 1 / intercept
        if intercept <= 0.0 {
            return Err(format!(
                "截距 ({intercept:.6e}) 为非正，无法计算 g"
            ).into());
        }
        let g_ms2 = 1.0 / intercept;
        let g_error_pct = ((g_ms2 - 9.80665) / 9.80665 * 100.0).abs();

        // 残差和 R²（二次扫描）
        let mut residuals = Vec::with_capacity(n);
        let x_mean = sum_x / nf;
        let mut ss_res = 0.0_f64;
        let mut ss_tot = 0.0_f64;
        for p in &self.points {
            let x_fit = slope * p.y + intercept;
            let r = p.x - x_fit;
            residuals.push(r);
            ss_res += r * r;
            ss_tot += (p.x - x_mean) * (p.x - x_mean);
        }

        let r_squared = if ss_tot < 1e-30 {
            1.0
        } else {
            1.0 - ss_res / ss_tot
        };

        // 异常值检测：|residual| > 3σ (n >= 3)
        let outlier_indices = if n >= 3 {
            let sigma = (ss_res / (nf - 2.0)).sqrt();
            if sigma > 1e-12 {
                residuals
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.abs() > 3.0 * sigma)
                    .map(|(i, _)| i)
                    .collect()
            } else {
                vec![]
            }
        } else {
            vec![]
        };

        let warning = match n {
            2 => Some("建议 ≥5 个数据点以提高拟合精度".into()),
            3..=4 => Some("数据点偏少，结果仅供参考".into()),
            _ => {
                if r_squared < 0.98 {
                    Some(format!("拟合 R^2={:.4} 偏低，数据可能存在异常", r_squared))
                } else {
                    None
                }
            }
        };

        let mut diagnostics_parts: Vec<String> = vec![];
        if r_squared > 0.9999 {
            diagnostics_parts.push("拟合优度极高 (R^2>0.9999)".into());
        } else if r_squared > 0.999 {
            diagnostics_parts.push("拟合优度优良 (R^2>0.999)".into());
        } else if r_squared > 0.99 {
            diagnostics_parts.push("拟合优度良好 (R^2>0.99)".into());
        } else {
            diagnostics_parts.push(format!("拟合优度一般 (R^2={:.4})", r_squared));
        }
        if !outlier_indices.is_empty() {
            diagnostics_parts.push(format!("检测到 {} 个异常值", outlier_indices.len()));
        }
        diagnostics_parts.push(format!(
            "g={:.5} m/s², 相对误差 {:.4}%",
            g_ms2, g_error_pct,
        ));
        let diagnostics = Some(diagnostics_parts.join("；"));

        let result = PendulumFitResult {
            slope,
            intercept,
            g_ms2,
            g_error_pct,
            r_squared,
            residuals,
            outlier_indices,
            warning,
            diagnostics,
        };

        self.last_fit = Some(result.clone());
        self.add_log(format!(
            "拟合完成: g={:.5} m/s² (误差 {:.4}%), k/m={:.6}, R^2={:.6}",
            g_ms2, g_error_pct, slope, r_squared,
        ));

        Ok(self.last_fit.clone().unwrap())
    }

    /// 重置实验，清除所有数据和拟合结果
    pub fn reset(&mut self) -> PendulumState {
        self.points.clear();
        self.pending_theta_deg = None;
        self.pending_point = None;
        self.last_fit = None;
        self.phase = "idle".into();
        self.log.clear();
        self.add_log("已重置".into());
        self.state()
    }

    /// 构建当前状态快照
    pub fn state(&self) -> PendulumState {
        PendulumState {
            msg_type: "pendulum_state".into(),
            phase: self.phase.clone(),
            gate: self.gate,
            l_flag: self.l_flag,
            l_m: self.l_m,
            points: self.points.clone(),
            pending_theta_deg: self.pending_theta_deg,
            pending_point: self.pending_point.clone(),
            last_fit: self.last_fit.clone(),
            log: self.log.clone(),
        }
    }

    /// 序列化为 JSON，用于 WebSocket 推送
    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::to_value(self.state()).unwrap_or_else(|e| {
            serde_json::json!({"type": "pendulum_state", "error": format!("serialize: {e}")})
        })
    }

    fn add_log(&mut self, text: String) {
        self.log.push(text);
        if self.log.len() > 200 {
            self.log.remove(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── 构造辅助 ───────────────────────────────────────────────────

    fn standard_g() -> f64 {
        9.80665
    }

    // ── 基础功能测试 ──────────────────────────────────────────────

    #[test]
    fn new_experiment_starts_idle() {
        let exp = PendulumExperiment::new();
        let s = exp.state();
        assert_eq!(s.phase, "idle");
        assert_eq!(s.l_m, 1.0);
        
        assert!(s.points.is_empty());
        assert!(s.pending_point.is_none());
    }

    #[test]
    fn configure_valid_params() {
        let mut exp = PendulumExperiment::new();
        assert!(exp.configure(0, 1.5, 1.5).is_ok());
        let s = exp.state();
        assert_eq!(s.l_m, 1.5);
        
    }

    #[test]
    fn configure_rejects_negative_l() {
        let mut exp = PendulumExperiment::new();
        assert!(exp.configure(0, -1.0, -1.0).is_err());
    }

    #[test]
    fn configure_rejects_zero_l() {
        let mut exp = PendulumExperiment::new();
        assert!(exp.configure(0, 0.0, 0.0).is_err());
    }

    #[test]
    fn configure_rejects_nan_l() {
        let mut exp = PendulumExperiment::new();
        assert!(exp.configure(0, f64::NAN, f64::NAN).is_err());
    }

    // ── ready / feed_speed / confirm / discard ─────────────────────

    #[test]
    fn ready_sample_valid_angle() {
        let mut exp = PendulumExperiment::new();
        assert!(exp.ready_sample(30.0).is_ok());
        let s = exp.state();
        assert_eq!(s.phase, "ready");
        assert_eq!(s.pending_theta_deg, Some(30.0));
    }

    #[test]
    fn ready_sample_rejects_invalid_angles() {
        let mut exp = PendulumExperiment::new();
        assert!(exp.ready_sample(0.0).is_err());
        assert!(exp.ready_sample(-5.0).is_err());
        assert!(exp.ready_sample(95.0).is_err());
        assert!(exp.ready_sample(f64::NAN).is_err());
    }

    #[test]
    fn feed_speed_captures_in_ready_phase() {
        let mut exp = PendulumExperiment::new();
        exp.ready_sample(15.0).unwrap();

        let result = exp.feed_speed(0, 1.5, 5678);
        assert!(result.is_some());

        let s = result.unwrap();
        assert_eq!(s.phase, "captured");
        assert!(s.pending_point.is_some());
        let p = s.pending_point.as_ref().unwrap();
        assert_eq!(p.theta_deg, 15.0);
        assert_eq!(p.v_meas_ms, 1.5);
        assert_eq!(p.dt_us, 5678);
        assert!((p.v_corrected_ms - 1.5).abs() < 1e-9); // l_flag==l_m → corrected==measured
    }

    #[test]
    fn feed_speed_ignored_when_not_ready() {
        let mut exp = PendulumExperiment::new();
        assert!(exp.feed_speed(0, 1.5, 5678).is_none());
    }

    #[test]
    fn feed_speed_ignores_zero_speed() {
        let mut exp = PendulumExperiment::new();
        exp.ready_sample(30.0).unwrap();
        assert!(exp.feed_speed(0, 0.0, 1000).is_none());
    }

    #[test]
    fn confirm_moves_point_to_list() {
        let mut exp = PendulumExperiment::new();
        exp.ready_sample(20.0).unwrap();
        exp.feed_speed(0, 1.2, 5000);

        assert!(exp.confirm().is_ok());
        let s = exp.state();
        assert_eq!(s.phase, "idle");
        assert_eq!(s.points.len(), 1);
        assert_eq!(s.points[0].theta_deg, 20.0);
        assert!(s.pending_point.is_none());
    }

    #[test]
    fn confirm_rejects_when_not_captured() {
        let mut exp = PendulumExperiment::new();
        assert!(exp.confirm().is_err());
    }

    #[test]
    fn discard_clears_pending() {
        let mut exp = PendulumExperiment::new();
        exp.ready_sample(25.0).unwrap();
        exp.feed_speed(0, 1.1, 6000);

        assert!(exp.discard().is_ok());
        let s = exp.state();
        assert_eq!(s.phase, "idle");
        assert!(s.pending_point.is_none());
        assert!(s.pending_theta_deg.is_none());
    }

    // ── 拟合测试 ──────────────────────────────────────────────────

    /// 生成完美无噪声的数据点用于测试拟合
    fn add_theoretical_point(exp: &mut PendulumExperiment, theta_deg: f64, g: f64) {
        // COM speed for ideal pendulum: v_cm = sqrt(2g * L_com * (1-cos θ))
        let l_com = exp.state().l_m;
        let v_cm = (2.0 * g * l_com * (1.0 - theta_deg.to_radians().cos())).sqrt();
        // Gate measures at flag distance l_flag; v_flag = v_cm * l_flag / l_com
        let v_meas = v_cm * exp.state().l_flag / l_com;
        let _ = exp.ready_sample(theta_deg).unwrap();
        let _ = exp.feed_speed(0, v_meas, 0);
        let _ = exp.confirm().unwrap();
    }

    #[test]
    fn fit_recovers_g_from_clean_data() {
        let g_expected = standard_g();
        let mut exp = PendulumExperiment::new();
        exp.configure(0, 0.5, 0.5).unwrap();

        let angles = [5.0, 10.0, 15.0, 20.0, 25.0, 30.0];
        for &theta in &angles {
            add_theoretical_point(&mut exp, theta, g_expected);
        }

        let result = exp.fit().unwrap();
        // k/m should be ~0 for clean data (no friction in ideal case)
        assert!(result.slope.abs() < 0.01, "slope should be ~0 (no friction)");
        // intercept should be ~ 1/g
        let expected_intercept = 1.0 / g_expected;
        let intercept_error = (result.intercept - expected_intercept).abs() / expected_intercept;
        assert!(intercept_error < 0.01, "intercept error too large: {intercept_error:.6}");

        // g should be close to 9.80665
        let g_error = (result.g_ms2 - g_expected).abs() / g_expected;
        assert!(g_error < 0.02, "g error too large: {g_error:.6}, g={}", result.g_ms2);

        assert!(result.r_squared > 0.999, "R^2 should be high: {}", result.r_squared);
    }

    #[test]
    fn fit_rejects_insufficient_points() {
        let mut exp = PendulumExperiment::new();
        exp.configure(0, 0.5, 0.5).unwrap();
        add_theoretical_point(&mut exp, 15.0, standard_g());

        assert!(exp.fit().is_err());
    }

    #[test]
    fn fit_with_exact_two_points() {
        // 2 个点: 应该能拟合但给出 warning
        let mut exp = PendulumExperiment::new();
        exp.configure(0, 0.5, 0.5).unwrap();
        add_theoretical_point(&mut exp, 10.0, standard_g());
        add_theoretical_point(&mut exp, 30.0, standard_g());

        let result = exp.fit().unwrap();
        assert!(result.warning.is_some());
        assert!(result.r_squared > 0.999);
    }

    #[test]
    fn reset_clears_everything() {
        let mut exp = PendulumExperiment::new();
        exp.configure(0, 0.5, 0.5).unwrap();
        add_theoretical_point(&mut exp, 15.0, standard_g());
        exp.fit().ok();

        exp.reset();
        let s = exp.state();
        assert_eq!(s.phase, "idle");
        assert!(s.points.is_empty());
        assert!(s.last_fit.is_none());
        assert!(s.pending_point.is_none());
    }

    #[test]
    fn velocity_correction_is_correct() {
        let mut exp = PendulumExperiment::new();
        exp.configure(0, 0.8, 1.0).unwrap(); // l_flag=0.8m, L=1.0m
        exp.ready_sample(10.0).unwrap();
        let s = exp.feed_speed(0, 1.0, 1000).unwrap(); // v_meas=1.0 m/s
        let p = s.pending_point.as_ref().unwrap();
        // v_corrected = 1.0 * 1.0 / 0.8 = 1.25
        assert!((p.v_corrected_ms - 1.25).abs() < 1e-9);
    }

    #[test]
    fn x_y_monotonic_with_angle() {
        // X and Y should both increase with angle (for fixed L)
        let mut exp = PendulumExperiment::new();
        exp.configure(0, 0.5, 0.5).unwrap();

        let mut x_vals = vec![];
        let mut y_vals = vec![];
        for theta in [5.0f64, 10.0, 15.0, 20.0] {
            let g = standard_g();
            let l_com = exp.state().l_m;
            let v_cm = (2.0 * g * l_com * (1.0 - theta.to_radians().cos())).sqrt();
            let v_meas = v_cm * exp.state().l_flag / l_com;

            // Calculate X, Y manually and verify
            // X = 2L(1-cos θ)/v², Y = 4L²(sin θ - θ cos θ)/v²
            // where L = l_com (pivot→COM), v = v_cm
            let t = theta.to_radians();
            let v2 = v_cm * v_cm;
            let x_exp = 2.0 * l_com * (1.0 - t.cos()) / v2;
            let y_exp = 4.0 * l_com * l_com * (t.sin() - t * t.cos()) / v2;
            x_vals.push(x_exp);
            y_vals.push(y_exp);

            // Also verify via feed_speed
            let _ = exp.ready_sample(theta).unwrap();
            let s = exp.feed_speed(0, v_meas, 0).unwrap();
            let p = s.pending_point.as_ref().unwrap();
            assert!((p.x - x_exp).abs() < 1e-12, "X mismatch at theta={theta} deg");
            assert!((p.y - y_exp).abs() < 1e-12, "Y mismatch at theta={theta} deg");
            let _ = exp.confirm().unwrap();
        }

        // Verify Y monotonically increasing with angle; X should be ~constant (=1/g) for ideal data
        let x_ref = x_vals[0];
        for i in 0..x_vals.len() {
            assert!((x_vals[i] - x_ref).abs() < 1e-12, "X should be constant for ideal data, got diff at index {i}");
        }
        for i in 1..y_vals.len() {
            assert!(y_vals[i] > y_vals[i - 1], "Y not monotonic at index {i}");
        }
    }

    #[test]
    fn to_json_value_format() {
        let mut exp = PendulumExperiment::new();
        exp.ready_sample(30.0).unwrap();
        exp.feed_speed(0, 1.5, 5678);

        let json = exp.to_json_value();
        assert_eq!(json["type"], "pendulum_state");
        assert_eq!(json["phase"], "captured");
        assert!(json["pending_point"].is_object());
    }
}
