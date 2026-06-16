use axum::{
    Json, Router,
    extract::Path,
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    extract::State,
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Mutex, broadcast, mpsc};
use tokio::time::timeout;

use crate::calibration::{self, CalibrationPoint, FitResult};
use crate::damping::DampingExperiment;
use crate::explosion::ExplosionExperiment;
use crate::inelastic::InelasticExperiment;
use crate::momentum::MomentumExperiment;
use crate::pendulum::PendulumExperiment;
use crate::mqtt::{DROPPED_EVENTS, MqttCommand, MqttEvent};
use crate::storage::{self, SavedCalibration};

// ── 校准会话（全局共享） ────────────────────────────────────────────────

struct CalSession {
    active_gate: u8,
    points: Vec<CalibrationPoint>,
    /// 每门缓存的原始 dt (dt_us, seq) — dt/state topic 到达时写入
    pending_h_mm: Option<f64>,
    /// 采集缓冲区：handle_sample_capture 暂存于此，confirm 提交，discard 丢弃
    pending_sample: Option<CalibrationPoint>,
    last_fit: Option<FitResult>,
    saved: SavedCalibration,
    esp32_cal: [(i32, i32); 2],
}

impl CalSession {
    fn new() -> Self {
        Self {
            active_gate: 0,
            points: vec![],
            pending_h_mm: None,
            pending_sample: None,
            last_fit: None,
            saved: storage::load(),
            esp32_cal: [(10000, 0), (10000, 0)],
        }
    }
}

// ── 共享状态 ────────────────────────────────────────────────────────────

pub struct AppState {
    pub mqtt_events: broadcast::Sender<MqttEvent>,
    pub cmd_tx: mpsc::Sender<MqttCommand>,
    session: Mutex<CalSession>,
    /// 轻量原子标志：是否有待采集的采样点，避免热路径上获取全局 Mutex
    has_pending: AtomicBool,
    /// 动量守恒实验状态
    pub momentum: Mutex<MomentumExperiment>,
    /// 爆炸分离实验状态
    pub explosion: Mutex<ExplosionExperiment>,
    /// 完全非弹性碰撞实验状态
    pub inelastic: Mutex<InelasticExperiment>,
    /// 阻尼衰减实验状态
    pub damping: Mutex<DampingExperiment>,
    /// 单摆测g实验状态
    pub pendulum: Mutex<PendulumExperiment>,
    /// 最近一次温湿度（MQTT retain 读取后用此缓存推送给新 WS 客户端）
    pub last_temp: Mutex<Option<f64>>,
    pub last_rh: Mutex<Option<f64>>,
}

// ── HTTP 请求体类型 ─────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct ReadySampleReq {
    pub gate: u8,
    pub h_mm: f64,
}

#[derive(Deserialize)]
pub struct PushReq {
    pub gate: u8,
}

#[derive(Deserialize)]
pub struct QueryReq {
    pub gate: Option<u8>,
}

#[derive(Deserialize)]
pub struct LoadRunReq {
    pub path: String,
}

#[derive(Deserialize)]
pub struct MomentumStartReq {
    pub m1_g: f64,
    pub m2_g: f64,
}

#[derive(Deserialize)]
pub struct MomentumSignReq {
    pub which: String,
}

#[derive(Deserialize)]
pub struct MomentumSetSpeedReq {
    pub which: String,
    pub speed_ms: f64,
}

#[derive(Deserialize)]
pub struct ExplosionStartReq {
    pub m1_g: f64,
    pub m2_g: f64,
}

#[derive(Deserialize)]
pub struct ExplosionSignReq {
    pub which: String,
}

#[derive(Deserialize)]
pub struct ExplosionSetSpeedReq {
    pub which: String,
    pub speed_ms: f64,
}

#[derive(Deserialize)]
pub struct InelasticStartReq {
    pub m1_g: f64,
    pub m2_g: f64,
}

#[derive(Deserialize)]
pub struct InelasticSignReq {
    pub which: String,
}

#[derive(Deserialize)]
pub struct InelasticSetSpeedReq {
    pub which: String,
    pub speed_ms: f64,
}

#[derive(Deserialize)]
pub struct DampingStartReq {
    pub m1_g: f64,
}

#[derive(Deserialize)]
pub struct PendulumConfigureReq {
    pub gate: u8,
    pub l_flag: f64,
    pub l_m: f64,
}

#[derive(Deserialize)]
pub struct PendulumReadyReq {
    pub theta_deg: f64,
}

// ── Router ──────────────────────────────────────────────────────────────

pub fn router(event_tx: broadcast::Sender<MqttEvent>, cmd_tx: mpsc::Sender<MqttCommand>) -> Router {
    let state = Arc::new(AppState {
        mqtt_events: event_tx,
        cmd_tx,
        session: Mutex::new(CalSession::new()),
        has_pending: AtomicBool::new(false),
        momentum: Mutex::new(MomentumExperiment::new()),
        explosion: Mutex::new(ExplosionExperiment::new()),
        inelastic: Mutex::new(InelasticExperiment::new()),
        damping: Mutex::new(DampingExperiment::new()),
        pendulum: Mutex::new(PendulumExperiment::new()),
        last_temp: Mutex::new(None),
        last_rh: Mutex::new(None),
    });

    Router::new()
        .route("/", get(index_handler))
        .route("/calibrate", get(calibrate_handler))
        .route("/momentum", get(momentum_handler))
        .route("/explosion", get(explosion_handler))
        .route("/inelastic", get(inelastic_handler))
        .route("/damping", get(damping_handler))
        .route("/pendulum", get(pendulum_handler))
        .route("/ws", get(ws_handler))
        // API — 校准
        .route("/api/cal/ready_sample", post(api_ready_sample))
        .route("/api/cal/confirm", post(api_confirm))
        .route("/api/cal/discard", post(api_discard))
        .route("/api/cal/fit", post(api_fit))
        .route("/api/cal/push", post(api_push))
        .route("/api/cal/query", post(api_query))
        .route("/api/cal/save_local", post(api_save_local))
        .route("/api/cal/export", post(api_export))
        .route("/api/cal/load_run", post(api_load_run))
        .route("/api/cal/reset", post(api_cal_reset))
        // API — 动量守恒实验
        .route("/api/momentum/start", post(api_momentum_start))
        .route("/api/momentum/reset", post(api_momentum_reset))
        .route("/api/momentum/sign", post(api_momentum_sign))
        .route("/api/momentum/set_speed", post(api_momentum_set_speed))
        // API — 爆炸分离实验
        .route("/api/explosion/start", post(api_explosion_start))
        .route("/api/explosion/reset", post(api_explosion_reset))
        .route("/api/explosion/sign", post(api_explosion_sign))
        .route("/api/explosion/set_speed", post(api_explosion_set_speed))
        // API — 完全非弹性碰撞实验
        .route("/api/inelastic/start", post(api_inelastic_start))
        .route("/api/inelastic/reset", post(api_inelastic_reset))
        .route("/api/inelastic/sign", post(api_inelastic_sign))
        .route("/api/inelastic/set_speed", post(api_inelastic_set_speed))
        // API — 阻尼衰减实验
        .route("/api/damping/start", post(api_damping_start))
        .route("/api/damping/stop", post(api_damping_stop))
        .route("/api/damping/reset", post(api_damping_reset))
        .route("/api/damping/flip_sign", post(api_damping_flip_sign))
        // API — 单摆测g实验
        .route("/api/pendulum/configure", post(api_pendulum_configure))
        .route("/api/pendulum/ready_sample", post(api_pendulum_ready_sample))
        .route("/api/pendulum/confirm", post(api_pendulum_confirm))
        .route("/api/pendulum/discard", post(api_pendulum_discard))
        .route("/api/pendulum/fit", post(api_pendulum_fit))
        .route("/api/pendulum/reset", post(api_pendulum_reset))
        // REST API
        .route("/api/runs", get(api_get_runs).post(api_create_run))
        .route("/api/runs/{id}", get(api_get_run))
        .route("/api/calibration", get(api_get_calibration).post(api_update_calibration))
        .route("/api/status", get(api_get_status))
        .nest_service("/static", tower_http::services::ServeDir::new("static"))
        .with_state(state)
}

// ── 静态页面 ────────────────────────────────────────────────────────────

async fn index_handler() -> impl IntoResponse {
    serve_static("index.html").await
}
async fn calibrate_handler() -> impl IntoResponse {
    serve_static("calibrate.html").await
}
async fn momentum_handler() -> impl IntoResponse {
    serve_static("momentum.html").await
}
async fn explosion_handler() -> impl IntoResponse {
    serve_static("explosion.html").await
}
async fn inelastic_handler() -> impl IntoResponse {
    serve_static("inelastic.html").await
}
async fn damping_handler() -> impl IntoResponse {
    serve_static("damping.html").await
}
async fn pendulum_handler() -> impl IntoResponse {
    serve_static("pendulum.html").await
}

async fn serve_static(filename: &str) -> impl IntoResponse {
    let path = format!("static/{filename}");
    match tokio::fs::read_to_string(&path).await {
        Ok(content) => {
            let mime = if filename.ends_with(".html") {
                "text/html; charset=utf-8"
            } else if filename.ends_with(".css") {
                "text/css; charset=utf-8"
            } else if filename.ends_with(".js") {
                "application/javascript; charset=utf-8"
            } else {
                "text/plain"
            };
            axum::response::Response::builder()
                .header("content-type", mime)
                .body(axum::body::Body::from(content))
                .expect("static response construction should not fail")
        }
        Err(_) => axum::response::Response::builder()
            .status(404)
            .body(axum::body::Body::from("Not Found"))
            .expect("static 404 response should not fail"),
    }
}

// ── HTTP API ────────────────────────────────────────────────────────────

/// 就绪校准采样：设置指定门的下一次采集参数。
///
/// # JSON Body
/// - `gate`: 门编号 (0 或 1)
/// - `h_mm`: 下落高度 (mm, 正数)
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "msg": "Gate 0 ready at h=100mm"}
/// ```
///
/// # Errors
/// - 400: gate 超出范围或 h_mm 无效
async fn api_ready_sample(
    state: State<Arc<AppState>>,
    Json(req): Json<ReadySampleReq>,
) -> impl IntoResponse {
    if req.gate > 1 || req.h_mm <= 0.0 || !req.h_mm.is_finite() {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "ok": false, "msg": "gate 必须为 0 或 1，h_mm 必须为正数"
            })),
        );
    }
    let mut s = state.session.lock().await;
    if s.pending_sample.is_some() {
        tracing::warn!("ready_sample: dropping unconfirmed pending_sample");
    }
    s.active_gate = req.gate;
    s.pending_h_mm = Some(req.h_mm);
    s.pending_sample = None;
    state.has_pending.store(true, Ordering::Release);
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "msg": format!("Gate {} ready at h={}mm", req.gate, req.h_mm)})),
    )
}

/// 确认采集：将暂存的采样点提交到数据点列表。
///
/// # JSON Body
/// 无。
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "count": 5}
/// ```
///
/// # Errors
/// - 400: 没有待确认的采样点
async fn api_confirm(state: State<Arc<AppState>>) -> impl IntoResponse {
    let mut s = state.session.lock().await;
    if let Some(point) = s.pending_sample.take() {
        s.points.push(point);
        s.pending_h_mm = None;
        state.has_pending.store(false, Ordering::Release);
        let count = s.points.len();
        (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({"ok": true, "count": count})),
        )
    } else {
        (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "没有待确认的采样点，请先点击就绪并投掷物体"})),
        )
    }
}

/// 丢弃采集：丢弃暂存的采样点或就绪状态。
///
/// # JSON Body
/// 无。
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "count": 3}
/// ```
///
/// # Errors
/// - 400: 没有可丢弃的采样点
async fn api_discard(state: State<Arc<AppState>>) -> impl IntoResponse {
    let mut s = state.session.lock().await;
    if s.pending_sample.is_some() || s.pending_h_mm.is_some() {
        s.pending_sample = None;
        s.pending_h_mm = None;
        state.has_pending.store(false, Ordering::Release);
        let count = s.points.len();
        (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({"ok": true, "count": count})),
        )
    } else {
        (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "没有可丢弃的采样点"})),
        )
    }
}

/// 执行拟合：根据当前数据点计算有效光缝宽度和偏移量。
///
/// # JSON Body
/// 无。
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "l_eff_um": 10230.0, "tau_offset_ns": -150.0, "r_squared": 0.999, "residuals_us": [0.1, -0.1]}
/// ```
///
/// # Errors
/// - 400: 数据点少于 2 个，或拟合算法失败
async fn api_fit(state: State<Arc<AppState>>) -> impl IntoResponse {
    // M3: 在锁内 clone points，释放锁后计算，避免持锁进行 f64 运算
    let raw = {
        let s = state.session.lock().await;
        if s.points.len() < 2 {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"ok": false, "msg": "至少需要 2 个数据点"})),
            );
        }
        s.points.iter().map(|p| (p.v_true_ms, p.dt_meas_us)).collect::<Vec<_>>()
    };

    match calibration::fit(&raw) {
        Ok(fit) => {
            let mut s = state.session.lock().await;
            s.last_fit = Some(fit);
            let fit = s.last_fit.as_ref().unwrap();
            (
                axum::http::StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "l_eff_um": fit.l_eff_um,
                    "tau_offset_ns": fit.tau_offset_ns,
                    "r_squared": fit.r_squared,
                    "residuals_us": fit.residuals_us,
                })),
            )
        }
        Err(e) => (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": e})),
        ),
    }
}

/// 推送校准：将拟合结果推送到 ESP32 指定门。
///
/// # JSON Body
/// - `gate`: 目标门编号 (0 或 1)
///
/// # Returns (200 OK)
/// - 成功: `{"ok": true, "msg": "Gate 0: L=10000um tau=0ns 已确认"}`
/// - 超时: `{"ok": false, "code": "ACK_TIMEOUT", "msg": "..."}`
///
/// # Errors
/// - 400: gate 无效或尚未执行拟合
/// - 503: MQTT 连接已断开
async fn api_push(
    state: State<Arc<AppState>>,
    Json(req): Json<PushReq>,
) -> impl IntoResponse {
    if req.gate > 1 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "gate 必须为 0 或 1"})),
        );
    }

    let cal = {
        let s = state.session.lock().await;
        s.last_fit.as_ref().map(|fit| (fit.l_eff_um.round() as i32, fit.tau_offset_ns.round() as i32))
    };

    let (l_eff, tau) = match cal {
        Some(v) => v,
        None => return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "请先执行拟合"})),
        ),
    };

    // 先订阅再发命令
    let mut rx = state.mqtt_events.subscribe();
    if state.cmd_tx.send(MqttCommand::SetCalibration {
        gate_id: req.gate, l_eff_um: l_eff, tau_offset_ns: tau,
    }).await.is_err() {
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"ok": false, "msg": "MQTT 连接已断开，无法发送命令"})),
        );
    }

    // 等待 ESP32 ACK（最多 3 秒，使用绝对截止时间）
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match timeout(remaining, rx.recv()).await {
            Ok(Ok(MqttEvent::CalibrationState { gate_id, l_eff_um: ack_l, tau_offset_ns: ack_t, .. })) => {
                if gate_id == req.gate && ack_l == l_eff && ack_t == tau {
                    // 更新 session 中的缓存
                    if (req.gate as usize) < 2 {
                        let mut s = state.session.lock().await;
                        s.esp32_cal[req.gate as usize] = (l_eff, tau);
                    }
                    return (
                        axum::http::StatusCode::OK,
                        Json(serde_json::json!({
                            "ok": true,
                            "msg": format!("Gate {}: L={}μm τ={}ns 已确认", req.gate, l_eff, tau),
                        })),
                    );
                }
                // ACK 不匹配（过期/其他门），忽略
            }
            Ok(Ok(_)) => continue,
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(broadcast::error::RecvError::Closed)) => break,
            Err(_) => break,
        }
    }

    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({
            "ok": false, "code": "ACK_TIMEOUT",
            "msg": "推送超时，ESP32 未返回 ACK，请重试或检查连接",
        })),
    )
}

/// 查询校准：从 ESP32 查询指定门的校准参数。
///
/// # JSON Body
/// - `gate`: 可选，门编号 (不指定则查询所有门)
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "calibration": [{"gate": 0, "l_eff_um": 10000, "tau_offset_ns": 0}]}
/// ```
///
/// # Errors
/// - 503: MQTT 连接已断开
/// - 超时时返回 `{"ok": false, "code": "ACK_TIMEOUT"}`
async fn api_query(
    state: State<Arc<AppState>>,
    Json(req): Json<QueryReq>,
) -> impl IntoResponse {
    let mut rx = state.mqtt_events.subscribe();
    if state.cmd_tx.send(MqttCommand::GetCalibration { gate_id: req.gate }).await.is_err() {
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"ok": false, "msg": "MQTT 连接已断开，无法查询"})),
        );
    }

    let mut matched = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match timeout(remaining, rx.recv()).await {
            Ok(Ok(MqttEvent::CalibrationState { gate_id, l_eff_um, tau_offset_ns })) => {
                if req.gate.map(|g| g == gate_id).unwrap_or(true) {
                    matched.push(serde_json::json!({
                        "gate": gate_id, "l_eff_um": l_eff_um, "tau_offset_ns": tau_offset_ns,
                    }));
                    if req.gate == Some(gate_id) {
                        break;
                    }
                }
            }
            Ok(Ok(_)) => continue,
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(broadcast::error::RecvError::Closed)) => break,
            Err(_) => break,
        }
    }

    if matched.is_empty() {
        (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({"ok": false, "code": "ACK_TIMEOUT", "msg": "查询超时，ESP32 未响应"})),
        )
    } else {
        (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({"ok": true, "calibration": matched})),
        )
    }
}

/// 本地保存：将当前拟合结果、数据点和校准参数持久化到磁盘。
///
/// # JSON Body
/// 无。
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "msg": "已保存 (run: 2026-06-03T12:00:00_gate0.json)"}
/// ```
///
/// # Errors
/// - 400: 尚未执行拟合
/// - 500: 保存到磁盘失败
async fn api_save_local(state: State<Arc<AppState>>) -> impl IntoResponse {
    // 克隆必要数据后在锁外做 I/O
    let cal_data = {
        let s = state.session.lock().await;
        s.last_fit.as_ref().map(|last_fit| {
            let mut cal = s.saved.clone();
            cal.gates.insert(
                s.active_gate,
                storage::GateParams {
                    l_eff_um: last_fit.l_eff_um.round() as i32,
                    tau_offset_ns: last_fit.tau_offset_ns.round() as i32,
                },
            );
            cal.last_updated = chrono::Local::now()
                .format("%Y-%m-%dT%H:%M:%S")
                .to_string();
            let pts = s.points.clone();
            (s.active_gate, cal, pts, last_fit.clone())
        })
    };

    match cal_data {
        Some((gate, cal, pts, fit)) => {
            let saved_run = storage::save_run(gate, &pts, &fit);
            let saved_cal = storage::save(&cal);
            let mut s = state.session.lock().await;
            match (&saved_run, &saved_cal) {
                (Ok(fname), Ok(())) | (Ok(fname), Err(_)) => {
                    s.saved = cal;
                    (axum::http::StatusCode::OK,
                     Json(serde_json::json!({"ok": true, "msg": format!("已保存 (run: {fname})")})))
                }
                (Err(e), Ok(())) | (Err(e), Err(_)) => {
                    (axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                     Json(serde_json::json!({"ok": false, "msg": format!("保存失败: {e}")})))
                }
            }
        }
        None => (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "请先执行拟合"})),
        ),
    }
}

/// 导出运行：将当前校准数据点保存为 JSON 运行文件。
///
/// # JSON Body
/// 无。
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "msg": "run_2026-06-03_gate0.json"}
/// ```
///
/// # Errors
/// - 400: 尚未执行拟合
/// - 500: 文件写入失败
async fn api_export(state: State<Arc<AppState>>) -> impl IntoResponse {
    let saved = {
        let s = state.session.lock().await;
        s.last_fit.as_ref().map(|fit| {
            (s.active_gate, s.points.clone(), fit.clone())
        })
    };

    match saved {
        Some((gate, pts, fit)) => {
            match storage::save_run(gate, &pts, &fit) {
                Ok(filename) => (
                    axum::http::StatusCode::OK,
                    Json(serde_json::json!({"ok": true, "msg": filename})),
                ),
                Err(e) => (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"ok": false, "msg": format!("导出失败: {e}")})),
                ),
            }
        }
        None => (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "请先执行拟合"})),
        ),
    }
}

/// 加载运行：从磁盘加载历史运行记录到当前校准会话。
///
/// # JSON Body
/// - `path`: 运行记录文件名
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "gate": 0, "points": [...], "result": {...}}
/// ```
///
/// # Errors
/// - 404: 未找到指定运行记录
async fn api_load_run(
    state: State<Arc<AppState>>,
    Json(req): Json<LoadRunReq>,
) -> impl IntoResponse {
    match storage::load_run(&req.path) {
        Some(run) => {
            let mut s = state.session.lock().await;
            // 加载前清除所有待捕获状态，防止残留数据污染
            s.pending_h_mm = None;
            s.pending_sample = None;
            state.has_pending.store(false, Ordering::Release);
            s.points = run.data_points;
            s.last_fit = Some(run.result);
            s.active_gate = run.gate;
            (
                axum::http::StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "gate": run.gate,
                    "points": s.points,
                    "result": s.last_fit,
                })),
            )
        }
        None => (
            axum::http::StatusCode::NOT_FOUND,
            Json(serde_json::json!({"ok": false, "msg": "未找到该运行记录"})),
        ),
    }
}

/// 重置所有校准：清除 session 数据、回复默认参数、通知 ESP32 双门复位。
///
/// POST /api/cal/reset
///
/// # JSON Body
/// 无。
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "msg": "校准已重置: Gate0/1 → L=10000μm τ=0ns"}
/// ```
async fn api_cal_reset(
    state: State<Arc<AppState>>,
) -> impl IntoResponse {
    // 1. 重置 session 状态
    {
        let mut s = state.session.lock().await;
        s.points.clear();
        s.pending_h_mm = None;
        s.pending_sample = None;
        s.last_fit = None;
        s.active_gate = 0;
        s.esp32_cal = [(10000, 0), (10000, 0)];
        // 重置本地存档
        s.saved = storage::SavedCalibration::default();
    }
    state.has_pending.store(false, Ordering::Release);

    // 2. 写入默认校准到磁盘
    let saved = storage::SavedCalibration::default();
    let _ = storage::save(&saved);

    // 3. 推送默认参数到两个 ESP32 门
    let mut acks = 0u8;
    for gate_id in 0..=1u8 {
        let mut rx = state.mqtt_events.subscribe();
        if state.cmd_tx.send(MqttCommand::SetCalibration {
            gate_id,
            l_eff_um: 10000,
            tau_offset_ns: 0,
        }).await.is_err() {
            tracing::warn!("cal reset: MQTT cmd channel closed for gate {gate_id}");
            continue;
        }

        // 等待 ACK（每门最多 2 秒）
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match timeout(remaining, rx.recv()).await {
                Ok(Ok(MqttEvent::CalibrationState {
                    gate_id: ack_gate,
                    l_eff_um: 10000,
                    tau_offset_ns: 0,
                })) if ack_gate == gate_id => {
                    acks += 1;
                    break;
                }
                Ok(Ok(_)) => continue,
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => break,
            }
        }
    }

    let msg = if acks == 2 {
        "校准已重置: Gate0/1 → L=10000μm τ=0ns (ESP32 已确认)".to_string()
    } else if acks == 1 {
        format!("校准已重置: 1/2 门已确认 ({acks}/2 ACK)")
    } else {
        "校准已重置: 本地参数已恢复默认 (ESP32 未响应)".to_string()
    };

    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "msg": msg})),
    )
}

// ── 动量守恒实验 API ────────────────────────────────────────────────────

/// 启动动量守恒实验。
///
/// # JSON Body
/// - `m1_g`: 滑块 1 质量 (克，正数)
/// - `m2_g`: 滑块 2 质量 (克，正数)
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "momentum_state", "phase": "running", ...}}
/// ```
///
/// # Errors
/// - 400: 质量参数无效
async fn api_momentum_start(
    state: State<Arc<AppState>>,
    Json(req): Json<MomentumStartReq>,
) -> impl IntoResponse {
    if req.m1_g <= 0.0 || req.m2_g <= 0.0 || !req.m1_g.is_finite() || !req.m2_g.is_finite() {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "质量必须为正数"})),
        );
    }
    let mstate = state.momentum.lock().await.start(req.m1_g, req.m2_g);
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "state": mstate.to_json_value()})),
    )
}

/// 重置动量守恒实验到空闲状态。
///
/// # JSON Body
/// 无。
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "momentum_state", "phase": "idle", ...}}
/// ```
async fn api_momentum_reset(state: State<Arc<AppState>>) -> impl IntoResponse {
    let mstate = state.momentum.lock().await.reset();
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "state": mstate.to_json_value()})),
    )
}

/// 切换动量实验指定速度槽位的方向符号。
///
/// # JSON Body
/// - `which`: 速度槽位标识 ("v1", "v1p", "v2", "v2p")
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "momentum_state", ...}}
/// ```
///
/// # Errors
/// - 400: which 参数过长或无效
async fn api_momentum_sign(
    state: State<Arc<AppState>>,
    Json(req): Json<MomentumSignReq>,
) -> impl IntoResponse {
    if req.which.len() > 16 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "which 参数过长"})),
        );
    }
    let mstate = state.momentum.lock().await.toggle_sign(&req.which);
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "state": mstate.to_json_value()})),
    )
}

/// 手动设置动量实验指定槽位的速度值（用于手动输入场景）。
///
/// # JSON Body
/// - `which`: 速度槽位标识 ("v1", "v1p", "v2", "v2p")
/// - `speed_ms`: 速度值 (m/s, 正数)
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "momentum_state", ...}}
/// ```
///
/// # Errors
/// - 400: 参数无效
async fn api_momentum_set_speed(
    state: State<Arc<AppState>>,
    Json(req): Json<MomentumSetSpeedReq>,
) -> impl IntoResponse {
    if !req.speed_ms.is_finite() || req.speed_ms <= 0.0 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "速度必须为正数"})),
        );
    }
    if req.which.len() > 16 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "which 参数过长"})),
        );
    }
    let mstate = state.momentum.lock().await.set_speed(&req.which, req.speed_ms);
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "state": mstate.to_json_value()})),
    )
}

// ── 爆炸分离实验 API ────────────────────────────────────────────────────

/// 启动爆炸分离实验。
///
/// # JSON Body
/// - `m1_g`: 滑块 1 质量 (克，正数)
/// - `m2_g`: 滑块 2 质量 (克，正数)
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "explosion_state", "phase": "running", ...}}
/// ```
///
/// # Errors
/// - 400: 质量参数无效
async fn api_explosion_start(
    state: State<Arc<AppState>>,
    Json(req): Json<ExplosionStartReq>,
) -> impl IntoResponse {
    if req.m1_g <= 0.0 || req.m2_g <= 0.0 || !req.m1_g.is_finite() || !req.m2_g.is_finite() {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "质量必须为正数"})),
        );
    }
    let estate = state.explosion.lock().await.start(req.m1_g, req.m2_g);
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "state": estate.to_json_value()})),
    )
}

/// 重置爆炸分离实验到空闲状态。
///
/// # JSON Body
/// 无。
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "explosion_state", "phase": "idle", ...}}
/// ```
async fn api_explosion_reset(state: State<Arc<AppState>>) -> impl IntoResponse {
    let estate = state.explosion.lock().await.reset();
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "state": estate.to_json_value()})),
    )
}

/// 切换爆炸分离实验指定速度槽位的方向符号。
///
/// # JSON Body
/// - `which`: 速度槽位标识
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "explosion_state", ...}}
/// ```
///
/// # Errors
/// - 400: which 参数过长或无效
async fn api_explosion_sign(
    state: State<Arc<AppState>>,
    Json(req): Json<ExplosionSignReq>,
) -> impl IntoResponse {
    if req.which.len() > 16 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "which 参数过长"})),
        );
    }
    let estate = state.explosion.lock().await.toggle_sign(&req.which);
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "state": estate.to_json_value()})),
    )
}

/// 手动设置爆炸分离实验指定槽位的速度值。
///
/// # JSON Body
/// - `which`: 速度槽位标识
/// - `speed_ms`: 速度值 (m/s, 正数)
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "explosion_state", ...}}
/// ```
///
/// # Errors
/// - 400: 参数无效
async fn api_explosion_set_speed(
    state: State<Arc<AppState>>,
    Json(req): Json<ExplosionSetSpeedReq>,
) -> impl IntoResponse {
    if !req.speed_ms.is_finite() || req.speed_ms <= 0.0 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "速度必须为正数"})),
        );
    }
    if req.which.len() > 16 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "which 参数过长"})),
        );
    }
    let estate = state.explosion.lock().await.set_speed(&req.which, req.speed_ms);
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "state": estate.to_json_value()})),
    )
}

// ── 完全非弹性碰撞实验 API ──────────────────────────────────────────────

/// 启动完全非弹性碰撞实验。
///
/// # JSON Body
/// - `m1_g`: 滑块 1 质量 (克，正数)
/// - `m2_g`: 滑块 2 质量 (克，正数)
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "inelastic_state", "phase": "running", ...}}
/// ```
///
/// # Errors
/// - 400: 质量参数无效
async fn api_inelastic_start(
    state: State<Arc<AppState>>,
    Json(req): Json<InelasticStartReq>,
) -> impl IntoResponse {
    if req.m1_g <= 0.0 || req.m2_g <= 0.0 || !req.m1_g.is_finite() || !req.m2_g.is_finite() {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "质量必须为正数"})),
        );
    }
    let istate = state.inelastic.lock().await.start(req.m1_g, req.m2_g);
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "state": istate.to_json_value()})),
    )
}

/// 重置完全非弹性碰撞实验到空闲状态。
///
/// # JSON Body
/// 无。
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "inelastic_state", "phase": "idle", ...}}
/// ```
async fn api_inelastic_reset(state: State<Arc<AppState>>) -> impl IntoResponse {
    let istate = state.inelastic.lock().await.reset();
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "state": istate.to_json_value()})),
    )
}

/// 切换完全非弹性碰撞实验指定速度槽位的方向符号。
///
/// # JSON Body
/// - `which`: 速度槽位标识
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "inelastic_state", ...}}
/// ```
///
/// # Errors
/// - 400: which 参数过长或无效
async fn api_inelastic_sign(
    state: State<Arc<AppState>>,
    Json(req): Json<InelasticSignReq>,
) -> impl IntoResponse {
    if req.which.len() > 16 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "which 参数过长"})),
        );
    }
    let istate = state.inelastic.lock().await.toggle_sign(&req.which);
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "state": istate.to_json_value()})),
    )
}

/// 手动设置完全非弹性碰撞实验指定槽位的速度值。
///
/// # JSON Body
/// - `which`: 速度槽位标识
/// - `speed_ms`: 速度值 (m/s, 正数)
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "inelastic_state", ...}}
/// ```
///
/// # Errors
/// - 400: 参数无效
async fn api_inelastic_set_speed(
    state: State<Arc<AppState>>,
    Json(req): Json<InelasticSetSpeedReq>,
) -> impl IntoResponse {
    if !req.speed_ms.is_finite() || req.speed_ms <= 0.0 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "速度必须为正数"})),
        );
    }
    if req.which.len() > 16 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "which 参数过长"})),
        );
    }
    let istate = state.inelastic.lock().await.set_speed(&req.which, req.speed_ms);
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "state": istate.to_json_value()})),
    )
}

// ── 阻尼衰减实验 API ──────────────────────────────────────────────────────

/// 启动阻尼衰减实验。
///
/// # JSON Body
/// - `m1_g`: 滑块质量 (克，正数)
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "damping_state", "phase": "running", ...}}
/// ```
///
/// # Errors
/// - 400: 质量参数无效
async fn api_damping_start(
    state: State<Arc<AppState>>,
    Json(req): Json<DampingStartReq>,
) -> impl IntoResponse {
    if req.m1_g <= 0.0 || !req.m1_g.is_finite() {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "质量必须为正数"})),
        );
    }
    let mut exp = state.damping.lock().await;
    match exp.start(req.m1_g) {
        Ok(dstate) => {
            let json = dstate.to_json_value();
            (
                axum::http::StatusCode::OK,
                Json(serde_json::json!({"ok": true, "state": json})),
            )
        }
        Err(e) => (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": e})),
        ),
    }
}

/// 停止阻尼衰减实验的数据采集。
///
/// # JSON Body
/// 无。
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "damping_state", ...}}
/// ```
///
/// # Errors
/// - 400: 实验未在运行
async fn api_damping_stop(state: State<Arc<AppState>>) -> impl IntoResponse {
    let mut exp = state.damping.lock().await;
    match exp.stop() {
        Ok(dstate) => {
            let json = dstate.to_json_value();
            (
                axum::http::StatusCode::OK,
                Json(serde_json::json!({"ok": true, "state": json})),
            )
        }
        Err(e) => (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": e})),
        ),
    }
}

/// 重置阻尼衰减实验到空闲状态。
///
/// # JSON Body
/// 无。
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "damping_state", "phase": "idle", ...}}
/// ```
async fn api_damping_reset(state: State<Arc<AppState>>) -> impl IntoResponse {
    let mut guard = state.damping.lock().await;
    let dstate = guard.reset();
    let json = dstate.to_json_value();
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "state": json})),
    )
}

/// 翻转阻尼衰减实验的振幅方向符号。
///
/// # JSON Body
/// 无。
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "state": {"type": "damping_state", ...}}
/// ```
///
/// # Errors
/// - 400: 实验未在运行
async fn api_damping_flip_sign(state: State<Arc<AppState>>) -> impl IntoResponse {
    let mut exp = state.damping.lock().await;
    match exp.flip_sign() {
        Ok(dstate) => {
            let json = dstate.to_json_value();
            (
                axum::http::StatusCode::OK,
                Json(serde_json::json!({"ok": true, "state": json})),
            )
        }
        Err(e) => (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": e})),
        ),
    }
}

// ── 单摆测g实验 API ───────────────────────────────────────────────────────

/// 设置摆长和球半径。
///
/// POST /api/pendulum/configure
async fn api_pendulum_configure(
    state: State<Arc<AppState>>,
    Json(req): Json<PendulumConfigureReq>,
) -> impl IntoResponse {
    let mut exp = state.pendulum.lock().await;
    match exp.configure(req.gate, req.l_flag, req.l_m) {
        Ok(pstate) => (
            StatusCode::OK,
            Json(serde_json::json!({"ok": true, "state": pstate})),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": e})),
        ),
    }
}

/// 设置释放角度，进入就绪状态等待捕获。
///
/// POST /api/pendulum/ready_sample
async fn api_pendulum_ready_sample(
    state: State<Arc<AppState>>,
    Json(req): Json<PendulumReadyReq>,
) -> impl IntoResponse {
    let mut exp = state.pendulum.lock().await;
    match exp.ready_sample(req.theta_deg) {
        Ok(pstate) => (
            StatusCode::OK,
            Json(serde_json::json!({"ok": true, "state": pstate})),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": e})),
        ),
    }
}

/// 确认当前捕获的数据点，将其加入数据集。
///
/// POST /api/pendulum/confirm
async fn api_pendulum_confirm(state: State<Arc<AppState>>) -> impl IntoResponse {
    let mut exp = state.pendulum.lock().await;
    match exp.confirm() {
        Ok(pstate) => (
            StatusCode::OK,
            Json(serde_json::json!({"ok": true, "state": pstate})),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": e})),
        ),
    }
}

/// 丢弃当前捕获的数据点。
///
/// POST /api/pendulum/discard
async fn api_pendulum_discard(state: State<Arc<AppState>>) -> impl IntoResponse {
    let mut exp = state.pendulum.lock().await;
    match exp.discard() {
        Ok(pstate) => (
            StatusCode::OK,
            Json(serde_json::json!({"ok": true, "state": pstate})),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": e})),
        ),
    }
}

/// 执行线性拟合，计算 g 值。
///
/// POST /api/pendulum/fit
async fn api_pendulum_fit(state: State<Arc<AppState>>) -> impl IntoResponse {
    let mut exp = state.pendulum.lock().await;
    match exp.fit() {
        Ok(fit) => (
            StatusCode::OK,
            Json(serde_json::json!({"ok": true, "fit": fit, "state": exp.state()})),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": e})),
        ),
    }
}

/// 重置实验，清除所有数据。
///
/// POST /api/pendulum/reset
async fn api_pendulum_reset(state: State<Arc<AppState>>) -> impl IntoResponse {
    let mut exp = state.pendulum.lock().await;
    let pstate = exp.reset();
    (
        StatusCode::OK,
        Json(serde_json::json!({"ok": true, "state": pstate})),
    )
}

// ── REST API ────────────────────────────────────────────────────────────────

/// 获取所有保存的运行记录列表。
///
/// GET /api/runs
///
/// # Returns (200 OK)
/// ```json
/// {"runs": ["run1.json", "run2.json"]}
/// ```
async fn api_get_runs() -> impl IntoResponse {
    let runs = storage::list_runs();
    (StatusCode::OK, Json(serde_json::json!({"runs": runs})))
}

/// 获取指定运行记录的详细信息。
///
/// GET /api/runs/{id}
///
/// # Returns (200 OK)
/// ```json
/// {"gate": 0, "data_points": [...], "result": {...}}
/// ```
///
/// # Errors
/// - 404: 未找到指定运行记录
async fn api_get_run(
    Path(id): Path<String>,
) -> impl IntoResponse {
    match storage::load_run(&id) {
        Some(run) => (StatusCode::OK, Json(serde_json::json!(run))),
        None => (StatusCode::NOT_FOUND, Json(serde_json::json!({"error": "not found"}))),
    }
}

/// 创建新的运行记录（基于当前校准会话的拟合结果）。
///
/// POST /api/runs
///
/// # JSON Body
/// 无。
///
/// # Returns (201 Created)
/// ```json
/// {"ok": true, "filename": "run_2026-06-03_gate0.json"}
/// ```
///
/// # Errors
/// - 400: 尚未执行拟合
/// - 500: 保存失败
async fn api_create_run(
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    let data = {
        let s = state.session.lock().await;
        s.last_fit.as_ref().map(|fit| (s.active_gate, s.points.clone(), fit.clone()))
    };
    match data {
        Some((gate, points, fit)) => match storage::save_run(gate, &points, &fit) {
            Ok(filename) => (StatusCode::CREATED, Json(serde_json::json!({"ok": true, "filename": filename}))),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"ok": false, "msg": e}))),
        },
        None => (StatusCode::BAD_REQUEST, Json(serde_json::json!({"ok": false, "msg": "请先执行拟合"}))),
    }
}

/// 获取当前保存的校准参数。
///
/// GET /api/calibration
///
/// # Returns (200 OK)
/// ```json
/// {"version": 1, "gates": {"0": {"l_eff_um": 10000, "tau_offset_ns": 0}, ...}, "last_updated": "..."}
/// ```
async fn api_get_calibration(
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    let s = state.session.lock().await;
    (StatusCode::OK, Json(serde_json::json!(s.saved)))
}

/// 更新校准参数并持久化到磁盘。
///
/// POST /api/calibration
///
/// # JSON Body
/// ```json
/// {"gates": {"0": {"l_eff_um": 12345, "tau_offset_ns": 50}}}
/// ```
///
/// # Returns (200 OK)
/// 返回更新后的完整校准对象。
///
/// # Errors
/// - 500: 保存到磁盘失败
async fn api_update_calibration(
    State(state): State<Arc<AppState>>,
    Json(req): Json<serde_json::Value>,
) -> impl IntoResponse {
    // 在锁内修改并克隆数据，锁外执行 I/O，避免持锁时阻塞
    let saved = {
        let mut s = state.session.lock().await;
        if let Some(gates) = req.get("gates").and_then(|v| v.as_object()) {
            for (key, val) in gates {
                if let (Ok(gate_id), Some(params)) = (key.parse::<u8>(), val.as_object()) {
                    if let (Some(l_eff), Some(tau)) = (
                        params.get("l_eff_um").and_then(|v| v.as_i64()),
                        params.get("tau_offset_ns").and_then(|v| v.as_i64()),
                    ) {
                        s.saved.gates.insert(gate_id, storage::GateParams {
                            l_eff_um: l_eff as i32,
                            tau_offset_ns: tau as i32,
                        });
                    }
                }
            }
        }
        s.saved.clone()
    };

    match storage::save(&saved) {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!(saved))),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": format!("保存校准失败: {e}")})),
        ),
    }
}

/// 获取系统状态概览。
///
/// GET /api/status
///
/// # Returns (200 OK)
/// ```json
/// {"ok": true, "runs_count": 5, "points_count": 12, "dropped_events": 0}
/// ```
async fn api_get_status(
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    let runs = storage::list_runs();
    let points_count = {
        let s = state.session.lock().await;
        s.points.len()
    };
    (StatusCode::OK, Json(serde_json::json!({
        "ok": true,
        "runs_count": runs.len(),
        "points_count": points_count,
        "dropped_events": DROPPED_EVENTS.load(Ordering::Relaxed),
    })))
}

// ── WebSocket（仅推送，server → client） ────────────────────────────────

/// WebSocket 消息格式文档
///
/// 所有消息均为 JSON 文本帧，以下为完整消息类型列表：
///
/// ### 1. `init` (连接时 server → client, 仅一次)
/// ```json
/// {
///   "type": "init",
///   "saved_calibration": { "version": 1, "gates": {...}, "last_updated": "..." },
///   "esp32_cal": { "0": { "l_eff_um": 10000, "tau_offset_ns": 0 }, "1": {...} },
///   "runs": ["run1.json", ...]
/// }
/// ```
///
/// ### 2. `live_speed` (实时速度)
/// ```json
/// { "type": "live_speed", "gate": 0, "speed_ms": 1.234, "dt_us": 500 }
/// ```
///
/// ### 3. `temp` (温度)
/// ```json
/// { "type": "temp", "c": 25.5 }
/// ```
///
/// ### 4. `rh` (湿度)
/// ```json
/// { "type": "rh", "pct": 60.0 }
/// ```
///
/// ### 5. `esp32_ack` (ESP32 校准确认)
/// ```json
/// { "type": "esp32_ack", "gate": 0, "l_eff_um": 10000, "tau_offset_ns": 0 }
/// ```
///
/// ### 6. `sample_captured` (校准样本捕获)
/// ```json
/// { "type": "sample_captured", "h_mm": 100.0, "v_meas_ms": 1.234, "v_true_ms": 1.401, "dt_us": 500, "count": 3 }
/// ```
///
/// ### 7. `momentum_state` (动量守恒实验状态)
/// ```json
/// { "type": "momentum_state", "phase": "idle|running|complete", "m1_kg": 0.15, "m2_kg": 0.15, ... }
/// ```
///
/// ### 8. `explosion_state` (爆炸分离实验状态)
/// ```json
/// { "type": "explosion_state", "phase": "idle|running|complete", ... }
/// ```
///
/// ### 9. `inelastic_state` (完全非弹性碰撞实验状态)
/// ```json
/// { "type": "inelastic_state", "phase": "idle|running|complete", ... }
/// ```
///
/// ### 10. `damping_state` (阻尼衰减实验状态)
/// ```json
/// { "type": "damping_state", "phase": "idle|running|complete", ... }
/// ```
///
/// ### 11. 心跳
/// - Client → Server: `{ "type": "ping" }`
/// - Server → Client: 自动回复 WebSocket Ping 帧的 Pong
async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, state))
}

async fn handle_ws(socket: WebSocket, state: Arc<AppState>) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut event_rx = state.mqtt_events.subscribe();

    // 发送初始状态（先在锁外收集 runs，再在锁内构建 JSON，释放后再发送）
    let runs = storage::list_runs();
    let init_msg = {
        let s = state.session.lock().await;
        let temp_c = *state.last_temp.lock().await;
        let rh_pct = *state.last_rh.lock().await;
        serde_json::json!({
            "type": "init",
            "saved_calibration": s.saved,
            "esp32_cal": {
                "0": {"l_eff_um": s.esp32_cal[0].0, "tau_offset_ns": s.esp32_cal[0].1},
                "1": {"l_eff_um": s.esp32_cal[1].0, "tau_offset_ns": s.esp32_cal[1].1},
            },
            "runs": runs,
            "temp_c": temp_c,
            "rh_pct": rh_pct,
        }).to_string()
    };
    let _ = ws_tx.send(Message::Text(init_msg.into())).await;

    // 连接时自动查询 ESP32 校准状态
    if state.cmd_tx.send(MqttCommand::GetCalibration { gate_id: None }).await.is_err() {
        tracing::warn!("MQTT cmd channel closed, cannot query calibration on connect");
    }

    loop {
        tokio::select! {
            msg = ws_rx.next() => {
                match msg {
                    Some(Ok(Message::Close(_))) | None => {
                        tracing::info!("WebSocket closed");
                        break;
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = ws_tx.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Text(text))) if text.contains(r#""ping""#) => {
                        let _ = ws_tx.send(Message::Text(r#"{"type":"pong"}"#.into())).await;
                    }
                    _ => {}
                }
            }

            event = event_rx.recv() => {
                match event {
                    Ok(e) => {
                        // 先处理状态更新（不持有 ws_tx 锁）
                        match &e {
                            MqttEvent::Speed { gate_id, speed_ms, dt_us } => {
                                let has_pending = state.has_pending.load(Ordering::Acquire);
                                // speed 事件带 dt（组合格式）且有待采集：捕获数据点
                                if *speed_ms > 0.0 && has_pending {
                                    handle_sample_capture(
                                        *gate_id, *speed_ms, *dt_us, &state.session, &state.has_pending, &mut ws_tx,
                                    ).await;
                                }
                                // ── 动量守恒实验：feed speed（独立于校准采集） ──
                                if *speed_ms > 0.0 {
                                    let (pairing_opt, mstate) = state.momentum.lock().await.feed_speed(*gate_id, *speed_ms);
                                    if let Some(pe) = &pairing_opt {
                                        tracing::info!(
                                            "momentum pairing: gate={} slot={:?} avg={:.3} raw=[{:.3}, {:.3}]",
                                            pe.gate, pe.which, pe.avg_speed, pe.raw[0], pe.raw[1],
                                        );
                                    }
                                    let momentum_json = mstate.to_json_value().to_string();
                                    let _ = ws_tx.send(Message::Text(momentum_json.into())).await;

                                    // ── 爆炸分离实验：feed speed（独立于动量实验） ──
                                    let (paired, estate) = state.explosion.lock().await.feed_speed(*gate_id, *speed_ms);
                                    if paired {
                                        tracing::info!("explosion pairing: gate={}", gate_id);
                                    }
                                    let explosion_json = estate.to_json_value().to_string();
                                    let _ = ws_tx.send(Message::Text(explosion_json.into())).await;

                                    // ── 完全非弹性碰撞实验：feed speed ──
                                    let (paired, istate) = state.inelastic.lock().await.feed_speed(*gate_id, *speed_ms);
                                    if paired {
                                        tracing::info!("inelastic pairing: gate={}", gate_id);
                                    }
                                    let inelastic_json = istate.to_json_value().to_string();
                                    let _ = ws_tx.send(Message::Text(inelastic_json.into())).await;

                                    // ── 阻尼衰减实验：feed speed ──
                                    let mut guard = state.damping.lock().await;
                                    let (paired, dstate) = guard.feed_speed(*gate_id, *speed_ms);
                                    if paired {
                                        tracing::info!("damping pairing: gate={}", gate_id);
                                    }
                                    let damping_json = dstate.to_json_value().to_string();
                                    let _ = ws_tx.send(Message::Text(damping_json.into())).await;
                                    drop(guard);

                                    // ── 单摆测g实验：feed speed (仅 "ready" 阶段捕获) ──
                                    {
                                        let mut guard = state.pendulum.lock().await;
                                        if let Some(pstate) = guard.feed_speed(*gate_id, *speed_ms, *dt_us) {
                                            let json = serde_json::to_value(pstate).unwrap_or_default().to_string();
                                            drop(guard);
                                            let _ = ws_tx.send(Message::Text(json.into())).await;
                                        }
                                    }
                                }
                            }
                            MqttEvent::CalibrationState { gate_id, l_eff_um, tau_offset_ns } => {
                                let mut s = state.session.lock().await;
                                if (*gate_id as usize) < s.esp32_cal.len() {
                                    s.esp32_cal[*gate_id as usize] = (*l_eff_um, *tau_offset_ns);
                                }
                            }
                            MqttEvent::Temperature { temp_c } => {
                                *state.last_temp.lock().await = Some(*temp_c);
                            }
                            MqttEvent::Humidity { rh_pct } => {
                                *state.last_rh.lock().await = Some(*rh_pct);
                            }
                        }
                        // 广播事件到 WebSocket
                        let json = mqtt_event_to_json(&e);
                        let _ = ws_tx.send(Message::Text(json.into())).await;
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!("MQTT event lagged by {n} messages");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

/// 采集模式：收到速度事件且正在等待时，自动捕获数据点
async fn handle_sample_capture(
    gate_id: u8,
    speed_ms: f64,
    dt_us: u64,
    session: &Mutex<CalSession>,
    has_pending: &AtomicBool,
    ws_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
) {
    let json = {
        let mut s = session.lock().await;
        if s.pending_h_mm.is_none() {
            return;
        }
        if gate_id != s.active_gate {
            tracing::debug!(
                "capture skipped: gate={} != active_gate={}",
                gate_id, s.active_gate
            );
            return;
        }
        let h_mm = s.pending_h_mm.as_ref().copied().unwrap();
        let dt_meas_us = dt_us as f64;

        // dt 无效（旧格式或不合理）: 保留 has_pending，等下次事件重试
        if dt_meas_us < 0.001 {
            return;
        }

        // C3: has_pending 在锁内设置，避免竞争
        has_pending.store(false, Ordering::Release);

        let v_true_ms = calibration::v_true_from_height(h_mm, 9.81);
        let point = CalibrationPoint {
            h_mm,
            v_true_ms,
            dt_meas_us,
            v_meas_ms: speed_ms,
        };
        // 暂存到 pending_sample，等待用户 confirm/discard
        s.pending_sample = Some(point.clone());

        serde_json::json!({
            "type": "sample_captured",
            "h_mm": h_mm,
            "v_meas_ms": speed_ms,
            "v_true_ms": v_true_ms,
            "dt_us": dt_meas_us,
            "count": s.points.len() + 1,  // +1 因为 pending_sample 还未提交
        }).to_string()
    };
    // 锁已释放，发送 WebSocket 消息
    let _ = ws_tx.send(Message::Text(json.into())).await;
}

fn mqtt_event_to_json(e: &MqttEvent) -> String {
    match e {
        MqttEvent::Speed { gate_id, speed_ms, dt_us } => {
            // H4: 确保 speed_ms 有限，防 json!() 对 NaN/Inf panic
            let speed_ms = if speed_ms.is_finite() { *speed_ms } else { 0.0 };
            serde_json::json!({
                "type": "live_speed",
                "gate": gate_id,
                "speed_ms": speed_ms,
                "dt_us": dt_us,
            }).to_string()
        }
        MqttEvent::Temperature { temp_c } => serde_json::json!({
            "type": "temp", "c": temp_c,
        }).to_string(),
        MqttEvent::Humidity { rh_pct } => serde_json::json!({
            "type": "rh", "pct": rh_pct,
        }).to_string(),
        MqttEvent::CalibrationState { gate_id, l_eff_um, tau_offset_ns } => serde_json::json!({
            "type": "esp32_ack",
            "gate": gate_id,
            "l_eff_um": l_eff_um,
            "tau_offset_ns": tau_offset_ns,
        }).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use futures_util::StreamExt;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    /// Guard that changes CWD to a temp dir and restores it on drop (even panic).
    struct TempCwdGuard {
        orig: std::path::PathBuf,
        _dir: tempfile::TempDir,
    }

    impl TempCwdGuard {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir creation");
            let orig = std::env::current_dir().expect("current_dir");
            std::env::set_current_dir(dir.path()).expect("set_current_dir");
            std::fs::create_dir_all("data/runs").expect("create data/runs");
            Self { orig, _dir: dir }
        }
    }

    impl Drop for TempCwdGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.orig);
        }
    }

    /// Guard that changes CWD to a temp dir with a `static/` subdir
    /// and restores CWD on drop.  The TempDir lives inside the guard
    /// so the directory is not deleted until the guard is dropped.
    struct StaticTestGuard {
        orig: std::path::PathBuf,
        _dir: tempfile::TempDir,
    }

    impl StaticTestGuard {
        fn new(filename: &str, content: &str) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let orig = std::env::current_dir().expect("current_dir");
            std::env::set_current_dir(dir.path()).expect("set_current_dir");
            std::fs::create_dir("static").expect("create static dir");
            std::fs::write(format!("static/{}", filename), content)
                .expect("write static file");
            Self { orig, _dir: dir }
        }
    }

    impl Drop for StaticTestGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.orig);
        }
    }

    /// Lock CWD_LOCK recovering from poison (ignore poison, the guard
    /// above ensures CWD is restored even on panic).
    fn lock_cwd() -> std::sync::MutexGuard<'static, ()> {
        storage::CWD_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ── Test helpers ──

    fn test_router() -> (Router, broadcast::Sender<MqttEvent>) {
        let (event_tx, _) = broadcast::channel(32);
        let (cmd_tx, _) = mpsc::channel(32);
        let app = router(event_tx.clone(), cmd_tx);
        (app, event_tx)
    }

    fn test_router_with_cmd(
    ) -> (
        Router,
        broadcast::Sender<MqttEvent>,
        mpsc::Sender<MqttCommand>,
    ) {
        let (event_tx, _) = broadcast::channel(32);
        let (cmd_tx, _) = mpsc::channel(32);
        let app = router(event_tx.clone(), cmd_tx.clone());
        (app, event_tx, cmd_tx)
    }

    /// Build a router + event_tx + shared Arc<AppState> for WS lifecycle tests.
    fn test_router_with_state(
    ) -> (
        Router,
        Arc<AppState>,
        broadcast::Sender<MqttEvent>,
    ) {
        let (event_tx, _) = broadcast::channel(32);
        let (cmd_tx, _) = mpsc::channel(32);
        let state = Arc::new(AppState {
            mqtt_events: event_tx.clone(),
            cmd_tx,
            session: Mutex::new(CalSession::new()),
            has_pending: AtomicBool::new(false),
            momentum: Mutex::new(crate::momentum::MomentumExperiment::new()),
            explosion: Mutex::new(crate::explosion::ExplosionExperiment::new()),
            inelastic: Mutex::new(crate::inelastic::InelasticExperiment::new()),
            damping: Mutex::new(crate::damping::DampingExperiment::new()),
            pendulum: Mutex::new(crate::pendulum::PendulumExperiment::new()),
            last_temp: Mutex::new(None),
            last_rh: Mutex::new(None),
        });
        let app = Router::new()
            .route("/ws", get(ws_handler))
            .with_state(state.clone());
        (app, state, event_tx)
    }

    async fn body_json(response: axum::response::Response) -> serde_json::Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    // ── GET /api/runs returns JSON array of runs ──

    #[tokio::test]
    async fn test_get_runs_returns_json_array() {
        let (app, _) = test_router();
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/runs")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let json = body_json(res).await;
        assert!(json.get("runs").is_some(), "body must contain 'runs' key");
        assert!(json["runs"].is_array(), "'runs' must be a JSON array");
    }

    // ── GET /api/runs/:id returns single run (200) or 404 ──

    #[tokio::test]
    async fn test_get_run_by_id_returns_404_for_nonexistent() {
        let (app, _) = test_router();
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/runs/nonexistent.json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_get_run_by_id_returns_200_for_valid_id() {
        let _guard = lock_cwd();
        let _cwd = TempCwdGuard::new();

        let fit = crate::calibration::FitResult {
            l_eff_um: 10000.0,
            tau_offset_ns: 0.0,
            r_squared: 0.999,
            residuals_us: vec![0.0],
            outlier_indices: vec![],
            warning: None,
            diagnostics: None,
        };
        let fname = storage::save_run(0, &[], &fit).unwrap();

        let (app, _) = test_router();
        let uri = format!("/api/runs/{}", fname);
        let res = app
            .oneshot(
                Request::builder()
                    .uri(&uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    // ── POST /api/runs creates new run ──

    #[tokio::test]
    async fn test_create_run_requires_fit_first() {
        let (app, _) = test_router();
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/runs")
                    .method("POST")
                    .header("content-type", "application/json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        // Without a prior fit, the endpoint should reject
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_create_run_saves_run() {
        let _guard = lock_cwd();
        let _cwd = TempCwdGuard::new();
        let (_app, event_tx, cmd_tx) = test_router_with_cmd();

        // We need a stateful app with fit data. Build one manually.
        let state = Arc::new(AppState {
            mqtt_events: event_tx,
            cmd_tx,
            session: Mutex::new(CalSession {
                active_gate: 0,
                points: vec![],
                pending_h_mm: None,
                pending_sample: None,
                last_fit: Some(crate::calibration::FitResult {
                    l_eff_um: 10230.0,
                    tau_offset_ns: -150.0,
                    r_squared: 0.9999,
                    residuals_us: vec![0.1, -0.1],
                    outlier_indices: vec![],
                    warning: None,
                    diagnostics: None,
                }),
                saved: storage::SavedCalibration::default(),
                esp32_cal: [(10000, 0), (10000, 0)],
            }),
            has_pending: AtomicBool::new(false),
            momentum: Mutex::new(crate::momentum::MomentumExperiment::new()),
            explosion: Mutex::new(crate::explosion::ExplosionExperiment::new()),
            inelastic: Mutex::new(crate::inelastic::InelasticExperiment::new()),
            damping: Mutex::new(crate::damping::DampingExperiment::new()),
            pendulum: Mutex::new(crate::pendulum::PendulumExperiment::new()),
            last_temp: Mutex::new(None),
            last_rh: Mutex::new(None),
        });

        let app = Router::new()
            .route("/api/runs", get(api_get_runs).post(api_create_run))
            .with_state(state);

        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/runs")
                    .method("POST")
                    .header("content-type", "application/json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
        let json = body_json(res).await;
        assert_eq!(json["ok"], true);
    }

    // ── GET /api/calibration returns calibration params ──

    #[tokio::test]
    async fn test_get_calibration_returns_default() {
        let (app, _) = test_router();
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/calibration")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let json = body_json(res).await;
        assert_eq!(json["version"], 1);
        assert!(json["gates"].is_object());
        assert!(json["gates"]["0"]["l_eff_um"].as_i64().is_some());
    }

    // ── POST /api/calibration updates calibration ──

    #[tokio::test]
    async fn test_update_calibration() {
        let (app, _) = test_router();
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/calibration")
                    .method("POST")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({"gates": {"0": {"l_eff_um": 12345, "tau_offset_ns": 50}}})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let json = body_json(res).await;
        assert_eq!(json["gates"]["0"]["l_eff_um"], 12345);
        assert_eq!(json["gates"]["0"]["tau_offset_ns"], 50);
    }

    // ── GET /api/status returns system status ──

    #[tokio::test]
    async fn test_get_status_returns_ok() {
        let (app, _) = test_router();
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let json = body_json(res).await;
        assert_eq!(json["ok"], serde_json::Value::Bool(true));
        assert!(json.get("runs_count").is_some());
        assert!(json.get("points_count").is_some());
    }

    // ── GET /nonexistent returns 404 ──

    #[tokio::test]
    async fn test_nonexistent_returns_404() {
        let (app, _) = test_router();
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/nonexistent")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    // ── Static files: GET / returns 200 with HTML content type ──

    #[tokio::test]
    async fn test_static_index_html() {
        let _guard = lock_cwd();
        let _cwd = StaticTestGuard::new("index.html", "<html></html>");
        let (app, _) = test_router();
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let ct = res
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            ct.contains("text/html"),
            "expected text/html, got: {}",
            ct
        );
    }

    // ── Static files: GET /static/app.js returns 200 with JS content type ──

    #[tokio::test]
    async fn test_static_app_js() {
        let _guard = lock_cwd();
        let _cwd = StaticTestGuard::new("app.js", "console.log('test');");
        let (app, _) = test_router();
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/static/app.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let ct = res
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            ct.contains("javascript")
                || ct.contains("application/octet-stream"),
            "expected javascript content type, got: {}",
            ct
        );
    }

    // ── WebSocket upgrade: GET /ws upgrades to WebSocket ──

    #[tokio::test]
    async fn test_ws_upgrade() {
        let (app, _) = test_router();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let url = format!("ws://{}/ws", addr);
        let (mut _ws, response) =
            tokio_tungstenite::connect_async(&url)
                .await
                .expect("WS connect should succeed");
        assert_eq!(
            response.status(),
            StatusCode::SWITCHING_PROTOCOLS,
            "expected 101 Switching Protocols, got {}",
            response.status()
        );
        let _ = _ws.close(None).await;
    }

    // ── WebSocket: connects and receives initial state ──

    #[tokio::test]
    async fn test_ws_connect_receives_init() {
        let (app, _event_tx, _cmd_tx) = test_router_with_cmd();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        // Give the server a moment to start
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let url = format!("ws://{}/ws", addr);
        let (mut ws_stream, _) =
            tokio_tungstenite::connect_async(&url)
                .await
                .expect("WS connect should succeed");

        // The first message should be "init" with saved_calibration and runs
        let msg = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            ws_stream.next(),
        )
        .await
        .expect("timeout waiting for init")
        .expect("stream ended before init")
        .expect("websocket error on init");

        match msg {
            tokio_tungstenite::tungstenite::Message::Text(text) => {
                let json: serde_json::Value =
                    serde_json::from_str(&text).expect("init must be valid JSON");
                assert_eq!(json["type"], "init");
                assert!(
                    json.get("saved_calibration").is_some(),
                    "init must contain saved_calibration"
                );
                assert!(
                    json.get("runs").is_some(),
                    "init must contain runs"
                );
                assert!(
                    json.get("esp32_cal").is_some(),
                    "init must contain esp32_cal"
                );
            }
            other => panic!("expected Text message, got: {:?}", other),
        }

        let _ = ws_stream.close(None).await;
    }

    // ── WebSocket: broadcasts speed events to client ──

    #[tokio::test]
    async fn test_ws_broadcasts_speed_event() {
        let (app, event_tx, _cmd_tx) = test_router_with_cmd();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let url = format!("ws://{}/ws", addr);
        let (mut ws_stream, _) =
            tokio_tungstenite::connect_async(&url)
                .await
                .expect("WS connect should succeed");

        // Drain the init message
        let _init = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            ws_stream.next(),
        )
        .await
        .expect("timeout waiting for init")
        .expect("stream ended")
        .expect("error on init");

        // Send a temperature event (no special handling = clean verification)
        event_tx
            .send(MqttEvent::Temperature { temp_c: 25.5 })
            .expect("event_tx send should succeed");

        // Expect the event to arrive
        let msg = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            ws_stream.next(),
        )
        .await
        .expect("timeout waiting for broadcast")
        .expect("stream ended before broadcast")
        .expect("error on broadcast message");

        match msg {
            tokio_tungstenite::tungstenite::Message::Text(text) => {
                let json: serde_json::Value =
                    serde_json::from_str(&text).expect("broadcast must be valid JSON");
                assert_eq!(json["type"], "temp");
                assert!(
                    (json["c"].as_f64().unwrap() - 25.5).abs() < 0.01,
                    "expected temp_c 25.5, got {}",
                    json["c"]
                );
            }
            other => panic!("expected Text message, got: {:?}", other),
        }

        // Also test a speed event
        event_tx
            .send(MqttEvent::Speed {
                gate_id: 1,
                speed_ms: 2.34,
                dt_us: 500,
            })
            .expect("event_tx send should succeed");

        let msg = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            ws_stream.next(),
        )
        .await
        .expect("timeout waiting for speed broadcast")
        .expect("stream ended before speed broadcast")
        .expect("error on speed broadcast message");

        match msg {
            tokio_tungstenite::tungstenite::Message::Text(text) => {
                let json: serde_json::Value =
                    serde_json::from_str(&text).expect("speed broadcast must be valid JSON");
                // Could be live_speed or momentum_state depending on timing
                // At minimum verify it parses as valid JSON
                assert!(json.get("type").is_some());
            }
            other => panic!("expected Text message, got: {:?}", other),
        }

        let _ = ws_stream.close(None).await;
    }

    // ── WebSocket: client disconnect handled gracefully ──

    #[tokio::test]
    async fn test_ws_client_disconnect_handled() {
        let (app, _event_tx, _cmd_tx) = test_router_with_cmd();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let url = format!("ws://{}/ws", addr);
        let (mut ws_stream, _) =
            tokio_tungstenite::connect_async(&url)
                .await
                .expect("WS connect should succeed");

        // Drain init
        let _init = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            ws_stream.next(),
        )
        .await
        .expect("timeout waiting for init");

        // Gracefully close from client side
        ws_stream
            .close(None)
            .await
            .expect("ws close should succeed");

        // The server handler should break out of its loop cleanly.
        // Brief pause to let the server task unwind.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // No assertion beyond "no panic on the server" — if the
        // axum::serve future didn't panic, the disconnect was handled.
    }

    // ── WebSocket: momentum experiment lifecycle via MQTT events ──

    /// Helper: read exactly `n` WS Text messages, parse as JSON, return them.
    async fn read_n_ws_text(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        n: usize,
    ) -> Vec<serde_json::Value> {
        let mut result = Vec::with_capacity(n);
        for _ in 0..n {
            let msg = tokio::time::timeout(std::time::Duration::from_secs(3), ws.next())
                .await
                .expect("timeout waiting for WS message")
                .expect("WS stream ended")
                .expect("WS error");
            match msg {
                tokio_tungstenite::tungstenite::Message::Text(text) => {
                    result.push(serde_json::from_str(&text).expect("WS message must be valid JSON"));
                }
                other => panic!("expected Text message, got: {:?}", other),
            }
        }
        result
    }

    /// Helper: feed a speed event via MQTT and consume the resulting 5 WS messages.
    /// Returns the first `momentum_state` message found in the batch.
    async fn feed_speed_and_get_momentum_state(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        event_tx: &broadcast::Sender<MqttEvent>,
        gate_id: u8,
        speed_ms: f64,
    ) -> serde_json::Value {
        event_tx
            .send(MqttEvent::Speed { gate_id, speed_ms, dt_us: 500 })
            .expect("MQTT send should succeed");

        // Each speed event generates 5 WS messages:
        //   1. momentum_state
        //   2. explosion_state
        //   3. inelastic_state
        //   4. damping_state
        //   5. live_speed (from mqtt_event_to_json)
        let msgs = read_n_ws_text(ws, 5).await;

        // Find the momentum_state message
        for msg in &msgs {
            if msg.get("type").and_then(|t| t.as_str()) == Some("momentum_state") {
                return msg.clone();
            }
        }
        panic!("no momentum_state found among {len} messages: {msgs:#?}", len = msgs.len());
    }

    #[tokio::test]
    async fn test_ws_momentum_start_speed_running() {
        let _guard = lock_cwd();
        let _cwd = TempCwdGuard::new();

        let (app, state, event_tx) = test_router_with_state();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let url = format!("ws://{}/ws", addr);
        let (mut ws_stream, _) =
            tokio_tungstenite::connect_async(&url)
                .await
                .expect("WS connect should succeed");

        // Drain init message
        let _init = read_n_ws_text(&mut ws_stream, 1).await;

        // (a) Start momentum experiment -> verify Running phase
        {
            let mstate = state.momentum.lock().await.start(150.0, 150.0);
            assert_eq!(mstate.phase, crate::experiment::Phase::Running);
        }

        // Feed gate 0, event 1 (no pair yet, stored as pending)
        // The momentum_state should show phase=running and v1=None
        let mstate = feed_speed_and_get_momentum_state(&mut ws_stream, &event_tx, 0, 1.0).await;
        assert_eq!(mstate["phase"], "running");
        assert_eq!(mstate["v1"], serde_json::Value::Null);

        // Feed gate 0, event 2 (pairs, fills V1)
        let mstate = feed_speed_and_get_momentum_state(&mut ws_stream, &event_tx, 0, 1.0).await;
        assert_eq!(mstate["phase"], "running");
        assert!(
            (mstate["v1"].as_f64().unwrap() - 1.0).abs() < 0.01,
            "expected v1 ≈ 1.0, got {:?}",
            mstate["v1"]
        );

        let _ = ws_stream.close(None).await;
    }

    #[tokio::test]
    async fn test_ws_momentum_complete_reset() {
        let _guard = lock_cwd();
        let _cwd = TempCwdGuard::new();

        let (app, state, event_tx) = test_router_with_state();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let url = format!("ws://{}/ws", addr);
        let (mut ws_stream, _) =
            tokio_tungstenite::connect_async(&url)
                .await
                .expect("WS connect should succeed");

        // Drain init
        let _init = read_n_ws_text(&mut ws_stream, 1).await;

        // Start experiment
        {
            state.momentum.lock().await.start(150.0, 150.0);
        }

        // (b) Feed 8 events to fill all 4 slots (2 per gate, 2 per slot)
        // Gate 0: V1
        let _ = feed_speed_and_get_momentum_state(&mut ws_stream, &event_tx, 0, 1.0).await; // pending
        let _ = feed_speed_and_get_momentum_state(&mut ws_stream, &event_tx, 0, 1.0).await; // v1 = 1.0
        // Gate 0: V1P
        let _ = feed_speed_and_get_momentum_state(&mut ws_stream, &event_tx, 0, 2.0).await; // pending
        let _ = feed_speed_and_get_momentum_state(&mut ws_stream, &event_tx, 0, 2.0).await; // v1p = 2.0
        // Gate 1: V2
        let _ = feed_speed_and_get_momentum_state(&mut ws_stream, &event_tx, 1, 1.5).await; // pending
        let _ = feed_speed_and_get_momentum_state(&mut ws_stream, &event_tx, 1, 1.5).await; // v2 = 1.5
        // Gate 1: V2P
        let _ = feed_speed_and_get_momentum_state(&mut ws_stream, &event_tx, 1, 2.5).await; // pending
        let mstate = feed_speed_and_get_momentum_state(&mut ws_stream, &event_tx, 1, 2.5).await; // v2p = 2.5 -> Complete!

        // Verify phase is Complete
        assert_eq!(
            mstate["phase"], "complete",
            "expected complete phase after all slots filled, got {:?}",
            mstate["phase"]
        );

        // (c) Reset experiment via state -> verify Idle
        {
            state.momentum.lock().await.reset();
        }

        // Reset is done via direct state access, no WS message is sent.
        // Verify by checking state directly.
        let mstate_direct = state.momentum.lock().await.state();
        assert_eq!(mstate_direct.phase, crate::experiment::Phase::Idle);

        let _ = ws_stream.close(None).await;
    }
}
