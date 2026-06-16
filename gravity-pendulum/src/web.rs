//! Web 服务器 — Axum + REST API + 静态前端。
//! 所有数据由用户手动输入，基于中间时间 Δt 直接计算 g。

use crate::physics::{summarize, GSummary, PendulumPoint};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{delete, get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Serialize)]
pub struct WebState {
    pub l: Option<f64>,
    pub lm: Option<f64>,
    pub points: Vec<PointView>,
    pub summary: Option<GSummaryView>,
    pub status: String,
    pub status_is_error: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PointView {
    pub index: usize,
    pub theta_deg: f64,
    pub dt_s: f64,
    pub theta_right_deg: f64,
    pub g_ms2: f64,
    pub k_squared: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct GSummaryView {
    pub n: usize,
    pub g_mean: f64,
    pub g_std: f64,
    pub g_error_pct: f64,
    pub g_values: Vec<f64>,
    pub correction_factor: f64,
    pub effective_factor: f64,
    pub g_corrected: Vec<f64>,
    pub outlier_indices: Vec<usize>,
    pub warning: Option<String>,
    pub diagnostics: Option<String>,
}

impl From<GSummary> for GSummaryView {
    fn from(s: GSummary) -> Self {
        Self {
            n: s.n, g_mean: s.g_mean, g_std: s.g_std, g_error_pct: s.g_error_pct,
            g_values: s.g_values, correction_factor: s.correction_factor,
            effective_factor: s.effective_factor,
            g_corrected: s.g_corrected, outlier_indices: s.outlier_indices,
            warning: s.warning, diagnostics: s.diagnostics,
        }
    }
}

pub type SharedState = Arc<Mutex<AppStateInner>>;

pub struct AppStateInner {
    pub l: Option<f64>,
    pub lm: Option<f64>,
    pub points: Vec<PendulumPoint>,
    pub summary: Option<GSummary>,
    pub status: String,
    pub status_is_error: bool,
}

impl AppStateInner {
    fn new() -> Self {
        Self {
            l: None,
            lm: None,
            points: vec![],
            summary: None,
            status: "请输入单摆几何参数，然后添加测量数据点".into(),
            status_is_error: false,
        }
    }

    fn to_view(&self) -> WebState {
        WebState {
            l: self.l,
            lm: self.lm,
            points: self
                .points
                .iter()
                .enumerate()
                .map(|(i, p)| PointView {
                    index: i + 1,
                    theta_deg: p.theta_deg,
                    dt_s: p.dt_s,
                    theta_right_deg: p.theta_right_deg,
                    g_ms2: p.g_ms2,
                    k_squared: p.k_squared,
                })
                .collect(),
            summary: self.summary.clone().map(Into::into),
            status: self.status.clone(),
            status_is_error: self.status_is_error,
        }
    }
}

pub fn build_router() -> Router {
    let state: SharedState = Arc::new(Mutex::new(AppStateInner::new()));
    Router::new()
        .route("/api/state", get(get_state))
        .route("/api/config", post(set_config))
        .route("/api/add", post(add_point))
        .route("/api/delete/{index}", delete(delete_point))
        .route("/api/fit", post(run_fit))
        .route("/api/reset", post(reset_points))
        .route("/static/style.css", get(serve_css))
        .route("/static/app.js", get(serve_js))
        .fallback_service(get(serve_index))
        .with_state(state)
}

async fn serve_index() -> impl IntoResponse {
    (StatusCode::OK, [("content-type", "text/html; charset=utf-8")], include_str!("static/index.html"))
}

async fn serve_css() -> impl IntoResponse {
    (StatusCode::OK, [("content-type", "text/css; charset=utf-8")], include_str!("static/style.css"))
}

async fn serve_js() -> impl IntoResponse {
    (StatusCode::OK, [("content-type", "application/javascript; charset=utf-8")], include_str!("static/app.js"))
}

// ── API ──────────────────────────────────────────────────────────

async fn get_state(State(state): State<SharedState>) -> Json<WebState> {
    Json(state.lock().unwrap().to_view())
}

#[derive(Deserialize)]
struct ConfigRequest {
    l: f64,
    lm: f64,
}

async fn set_config(
    State(state): State<SharedState>,
    Json(req): Json<ConfigRequest>,
) -> Result<Json<WebState>, (StatusCode, String)> {
    let mut s = state.lock().unwrap();
    if req.lm <= 0.0 || !req.lm.is_finite() {
        return Err((StatusCode::BAD_REQUEST, "球心距支点 L 必须为正数".into()));
    }
    if req.l <= 0.0 || !req.l.is_finite() {
        return Err((StatusCode::BAD_REQUEST, "光电门距支点 l 必须为正数".into()));
    }
    if req.lm <= req.l {
        return Err((StatusCode::BAD_REQUEST, "L 必须大于 l（光电门在支点和球心之间）".into()));
    }
    s.lm = Some(req.lm);
    s.l = Some(req.l);
    s.status = format!("✓ 配置已应用: L = {:.3} m, l = {:.3} m, ℓ = {:.3} m", req.lm, req.l, req.lm - req.l);
    s.status_is_error = false;
    Ok(Json(s.to_view()))
}

#[derive(Deserialize)]
struct AddPointRequest {
    theta_deg: f64,
    dt_s: f64,
}

async fn add_point(
    State(state): State<SharedState>,
    Json(req): Json<AddPointRequest>,
) -> Result<Json<WebState>, (StatusCode, String)> {
    let mut s = state.lock().unwrap();
    let l = s.l.ok_or((StatusCode::BAD_REQUEST, "请先配置单摆几何参数".to_string()))?;
    let lm = s.lm.unwrap();

    let point = PendulumPoint::from_raw(req.theta_deg, req.dt_s, l, lm)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    let idx = s.points.len() + 1;
    let g = point.g_ms2;
    s.points.push(point);
    s.summary = None;
    s.status = format!("✓ 已添加 #{}: θ={:.1}°, Δt={:.4}s, g={:.4} m/s²", idx, req.theta_deg, req.dt_s, g);
    s.status_is_error = false;

    Ok(Json(s.to_view()))
}

async fn delete_point(
    State(state): State<SharedState>,
    Path(index): Path<usize>,
) -> Result<Json<WebState>, (StatusCode, String)> {
    let mut s = state.lock().unwrap();
    if index == 0 || index > s.points.len() {
        return Err((StatusCode::BAD_REQUEST, "无效的数据点索引".into()));
    }
    let removed = s.points.remove(index - 1);
    s.summary = None;
    s.status = format!("✓ 已删除: θ={:.1}°, Δt={:.4}s", removed.theta_deg, removed.dt_s);
    s.status_is_error = false;
    Ok(Json(s.to_view()))
}

async fn run_fit(
    State(state): State<SharedState>,
) -> Result<Json<WebState>, (StatusCode, String)> {
    let mut s = state.lock().unwrap();
    if s.points.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "没有数据点".into()));
    }
    let result = summarize(&s.points).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let g = result.g_mean;
    let n = result.n;
    s.status = format!("分析完成: {n} 个点, ḡ = {g:.5} m/s²");
    s.status_is_error = false;
    s.summary = Some(result);
    Ok(Json(s.to_view()))
}

async fn reset_points(State(state): State<SharedState>) -> Json<WebState> {
    let mut s = state.lock().unwrap();
    let n = s.points.len();
    s.points.clear();
    s.summary = None;
    s.status = format!("✓ 已清除 {} 个数据点（配置已保留）", n);
    s.status_is_error = false;
    Json(s.to_view())
}
