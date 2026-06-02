use axum::{
    Json, Router,
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    extract::State,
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
use crate::momentum::MomentumExperiment;
use crate::mqtt::{MqttCommand, MqttEvent};
use crate::storage::{self, SavedCalibration};

// ── 校准会话（全局共享） ────────────────────────────────────────────────

struct CalSession {
    active_gate: u8,
    points: Vec<CalibrationPoint>,
    pending_h_mm: Option<f64>,
    /// 采集缓冲区：handle_sample_capture 暂存于此，confirm 提交，discard 丢弃
    pending_sample: Option<CalibrationPoint>,
    /// 每门缓存的原始 dt (dt_us, seq) — dt/state topic 到达时写入
    last_raw_dt: [(u64, u64); 2],
    /// 每门独立单调递增序列号（per-gate），每个 ready_sample 自增
    last_raw_seq: [u64; 2],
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
            last_raw_dt: [(0, 0), (0, 0)],
            last_raw_seq: [0, 0],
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

// ── Router ──────────────────────────────────────────────────────────────

pub fn router(event_tx: broadcast::Sender<MqttEvent>, cmd_tx: mpsc::Sender<MqttCommand>) -> Router {
    let state = Arc::new(AppState {
        mqtt_events: event_tx,
        cmd_tx,
        session: Mutex::new(CalSession::new()),
        has_pending: AtomicBool::new(false),
        momentum: Mutex::new(MomentumExperiment::new()),
    });

    Router::new()
        .route("/", get(index_handler))
        .route("/calibrate", get(calibrate_handler))
        .route("/momentum", get(momentum_handler))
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
        // API — 动量守恒实验
        .route("/api/momentum/start", post(api_momentum_start))
        .route("/api/momentum/reset", post(api_momentum_reset))
        .route("/api/momentum/sign", post(api_momentum_sign))
        .route("/api/momentum/set_speed", post(api_momentum_set_speed))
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
    // 清除原始 dt 缓存，递增 per-gate 序列号
    let g = req.gate as usize;
    if g < 2 {
        s.last_raw_dt[g] = (0, 0);
        s.last_raw_seq[g] += 1;
    }
    state.has_pending.store(true, Ordering::Release);
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "msg": format!("Gate {} ready at h={}mm", req.gate, req.h_mm)})),
    )
}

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
            s.last_raw_dt = [(0, 0), (0, 0)];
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

// ── 动量守恒实验 API ────────────────────────────────────────────────────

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

async fn api_momentum_reset(state: State<Arc<AppState>>) -> impl IntoResponse {
    let mstate = state.momentum.lock().await.reset();
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "state": mstate.to_json_value()})),
    )
}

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

// ── WebSocket（仅推送，server → client） ────────────────────────────────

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
        serde_json::json!({
            "type": "init",
            "saved_calibration": s.saved,
            "esp32_cal": {
                "0": {"l_eff_um": s.esp32_cal[0].0, "tau_offset_ns": s.esp32_cal[0].1},
                "1": {"l_eff_um": s.esp32_cal[1].0, "tau_offset_ns": s.esp32_cal[1].1},
            },
            "runs": runs,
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
                    _ => {}
                }
            }

            event = event_rx.recv() => {
                match event {
                    Ok(e) => {
                        // 先处理状态更新（不持有 ws_tx 锁）
                        match &e {
                            MqttEvent::Speed { gate_id, speed_ms, dt_us } => {
                                let g = *gate_id as usize;
                                let has_pending = state.has_pending.load(Ordering::Acquire);
                                // dt 事件 (旧格式): 仅 speed==0 时缓存
                                // 组合格式 (新): speed>0 且 dt>0 同时到达，直接写入缓存并触发捕获
                                if *dt_us > 0 && g < 2 {
                                    let mut s = state.session.lock().await;
                                    if !has_pending || *gate_id == s.active_gate {
                                        s.last_raw_dt[g] = (*dt_us, s.last_raw_seq[g]);
                                    }
                                }
                                // speed 事件 + 有等待采集：捕获数据点（handle_sample_capture 内部二次校验锁后状态）
                                if *speed_ms > 0.0 && has_pending {
                                    handle_sample_capture(
                                        *gate_id, *speed_ms, &state.session, &state.has_pending, &mut ws_tx,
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
                                }
                            }
                            MqttEvent::CalibrationState { gate_id, l_eff_um, tau_offset_ns } => {
                                let mut s = state.session.lock().await;
                                if (*gate_id as usize) < s.esp32_cal.len() {
                                    s.esp32_cal[*gate_id as usize] = (*l_eff_um, *tau_offset_ns);
                                }
                            }
                            _ => {}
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
    session: &Mutex<CalSession>,
    has_pending: &AtomicBool,
    ws_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
) {
    let json = {
        let mut s = session.lock().await;
        // C2: 先检查 gate 匹配再 consume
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
        let g = gate_id as usize;
        let current_seq = if g < 2 { s.last_raw_seq[g] } else { 0 };
        let h_mm = s.pending_h_mm.as_ref().copied().unwrap();

        // 优先使用 MQTT dt/state 主题的原始 dt 值
        let dt_meas_us = if g < 2 {
            let (dt, seq) = s.last_raw_dt[g];
            if dt > 0 && seq == current_seq {
                dt as f64
            } else {
                0.0
            }
        } else {
            0.0
        };

        // dt 尚未到达：清除缓存并等待，防止跨测量污染
        if dt_meas_us < 0.001 {
            if g < 2 {
                s.last_raw_dt[g] = (0, 0);
            }
            has_pending.store(true, Ordering::Release);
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
