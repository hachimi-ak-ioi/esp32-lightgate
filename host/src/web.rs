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
use crate::mqtt::{MqttCommand, MqttEvent};
use crate::storage::{self, SavedCalibration};

// ── 校准会话（全局共享） ────────────────────────────────────────────────

struct CalSession {
    active_gate: u8,
    points: Vec<CalibrationPoint>,
    pending_h_mm: Option<f64>,
    last_raw_dt: [(u64, u64); 2],   // (dt_us, sequence) — 避免 stale cache 污染
    last_raw_seq: u64,               // 单调递增序列号，每个 ready_sample 自增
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
            last_raw_dt: [(0, 0), (0, 0)],
            last_raw_seq: 0,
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

// ── Router ──────────────────────────────────────────────────────────────

pub fn router(event_tx: broadcast::Sender<MqttEvent>, cmd_tx: mpsc::Sender<MqttCommand>) -> Router {
    let state = Arc::new(AppState {
        mqtt_events: event_tx,
        cmd_tx,
        session: Mutex::new(CalSession::new()),
        has_pending: AtomicBool::new(false),
    });

    Router::new()
        .route("/", get(index_handler))
        .route("/calibrate", get(calibrate_handler))
        .route("/ws", get(ws_handler))
        // API
        .route("/api/cal/ready_sample", post(api_ready_sample))
        .route("/api/cal/confirm", post(api_confirm))
        .route("/api/cal/discard", post(api_discard))
        .route("/api/cal/fit", post(api_fit))
        .route("/api/cal/push", post(api_push))
        .route("/api/cal/query", post(api_query))
        .route("/api/cal/save_local", post(api_save_local))
        .route("/api/cal/export", post(api_export))
        .route("/api/cal/load_run", post(api_load_run))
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
    s.active_gate = req.gate;
    s.pending_h_mm = Some(req.h_mm);
    // 清除原始 dt 缓存，递增序列号，确保只使用就绪后到达的 dt/state 数据
    if (req.gate as usize) < s.last_raw_dt.len() {
        s.last_raw_dt[req.gate as usize] = (0, 0);
    }
    s.last_raw_seq += 1;
    state.has_pending.store(true, Ordering::Release);
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({"ok": true, "msg": format!("Gate {} ready at h={}mm", req.gate, req.h_mm)})),
    )
}

async fn api_confirm(state: State<Arc<AppState>>) -> impl IntoResponse {
    let mut s = state.session.lock().await;
    if s.pending_h_mm.take().is_some() {
        state.has_pending.store(false, Ordering::Release);
        let count = s.points.len();
        (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({"ok": true, "count": count})),
        )
    } else {
        (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "msg": "没有待确认的采样点"})),
        )
    }
}

async fn api_discard(state: State<Arc<AppState>>) -> impl IntoResponse {
    let mut s = state.session.lock().await;
    if s.pending_h_mm.is_some() {
        s.points.pop();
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
    let _ = state
        .cmd_tx
        .send(MqttCommand::SetCalibration {
            gate_id: req.gate,
            l_eff_um: l_eff,
            tau_offset_ns: tau,
        })
        .await;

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
    let _ = state
        .cmd_tx
        .send(MqttCommand::GetCalibration { gate_id: req.gate })
        .await;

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
            let filename = storage::save_run(gate, &pts, &fit);
            storage::save(&cal);
            // C1: 保存后回写 s.saved，确保下次 clone 拿到最新值
            let mut s = state.session.lock().await;
            s.saved = cal;
            (
                axum::http::StatusCode::OK,
                Json(serde_json::json!({"ok": true, "msg": format!("已保存 (run: {filename})")})),
            )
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
            let filename = storage::save_run(gate, &pts, &fit);
            (
                axum::http::StatusCode::OK,
                Json(serde_json::json!({"ok": true, "msg": filename})),
            )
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
            // H2: 加载前清除待捕获状态，防止残留 MQTT 事件污染新数据
            s.pending_h_mm = None;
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
    let _ = state
        .cmd_tx
        .send(MqttCommand::GetCalibration { gate_id: None })
        .await;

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
                                // dt 事件（speed_ms=0, dt_us>0）：更新缓存（带序列号防陈旧）
                                if *speed_ms < 0.01 && *dt_us > 0 {
                                    let mut s = state.session.lock().await;
                                    if (*gate_id as usize) < s.last_raw_dt.len() {
                                        s.last_raw_dt[*gate_id as usize] = (*dt_us, s.last_raw_seq);
                                    }
                                }
                                // speed 事件 + 有等待采集：捕获数据点
                                if *speed_ms > 0.01 && state.has_pending.load(Ordering::Acquire) {
                                    handle_sample_capture(
                                        *gate_id, *speed_ms, &state.session, &state.has_pending, &mut ws_tx,
                                    ).await;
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
        // C2: 先检查 gate 匹配再 consume，防止锁死
        if s.pending_h_mm.is_none() || gate_id != s.active_gate {
            return;
        }
        let h_mm = s.pending_h_mm.take().unwrap();

        // 优先使用 MQTT dt/state 主题的原始 dt 值，避免用校准后速度反算
        let dt_meas_us = if (gate_id as usize) < s.last_raw_dt.len() {
            let (dt, seq) = s.last_raw_dt[gate_id as usize];
            if dt > 0 && seq == s.last_raw_seq {
                dt as f64
            } else {
                0.0
            }
        } else {
            0.0
        };

        // 如果 dt 尚未到达（ESP32 先发 speed/state 再发 dt/state），
        // 则放弃本次捕获、恢复 pending_h_mm，等待下次 speed 事件重试
        if dt_meas_us < 0.001 {
            s.pending_h_mm = Some(h_mm);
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
        s.points.push(point);

        serde_json::json!({
            "type": "sample_captured",
            "h_mm": h_mm,
            "v_meas_ms": speed_ms,
            "v_true_ms": v_true_ms,
            "dt_us": dt_meas_us,
            "count": s.points.len(),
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
