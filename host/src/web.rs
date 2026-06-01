use axum::{
    Json, Router,
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    extract::State,
    response::IntoResponse,
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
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

// ── HTTP 响应类型 ───────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct ApiResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
}

// ── Router ──────────────────────────────────────────────────────────────

pub fn router(event_tx: broadcast::Sender<MqttEvent>, cmd_tx: mpsc::Sender<MqttCommand>) -> Router {
    let state = Arc::new(AppState {
        mqtt_events: event_tx,
        cmd_tx,
        session: Mutex::new(CalSession::new()),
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
                .unwrap()
        }
        Err(_) => axum::response::Response::builder()
            .status(404)
            .body(axum::body::Body::from("Not Found"))
            .unwrap(),
    }
}

// ── HTTP API ────────────────────────────────────────────────────────────

async fn api_ready_sample(
    state: State<Arc<AppState>>,
    Json(req): Json<ReadySampleReq>,
) -> Json<ApiResponse> {
    let mut s = state.session.lock().await;
    s.active_gate = req.gate;
    s.pending_h_mm = Some(req.h_mm);
    Json(ApiResponse {
        ok: true,
        msg: Some(format!("Gate {} ready at h={}mm", req.gate, req.h_mm)),
    })
}

async fn api_confirm(state: State<Arc<AppState>>) -> impl IntoResponse {
    let mut s = state.session.lock().await;
    if s.pending_h_mm.take().is_some() {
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
    let mut s = state.session.lock().await;
    if s.points.len() < 2 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "ok": false,
                "msg": "至少需要 2 个数据点"
            })),
        );
    }

    let raw: Vec<(f64, f64)> = s
        .points
        .iter()
        .map(|p| (p.v_true_ms, p.dt_meas_us))
        .collect();
    let result = calibration::fit(&raw);
    s.last_fit = Some(result.clone());

    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "l_eff_um": result.l_eff_um,
            "tau_offset_ns": result.tau_offset_ns,
            "r_squared": result.r_squared,
            "residuals_us": result.residuals_us,
        })),
    )
}

async fn api_push(
    state: State<Arc<AppState>>,
    Json(req): Json<PushReq>,
) -> Json<ApiResponse> {
    let cal = {
        let s = state.session.lock().await;
        s.last_fit.as_ref().map(|fit| (fit.l_eff_um.round() as i32, fit.tau_offset_ns.round() as i32))
    };

    match cal {
        Some((l_eff, tau)) => {
            let _ = state
                .cmd_tx
                .send(MqttCommand::SetCalibration {
                    gate_id: req.gate,
                    l_eff_um: l_eff,
                    tau_offset_ns: tau,
                })
                .await;
            Json(ApiResponse {
                ok: true,
                msg: Some(format!("Gate {}: L={}μm τ={}ns 已推送到 ESP32", req.gate, l_eff, tau)),
            })
        }
        None => Json(ApiResponse {
            ok: false,
            msg: Some("请先执行拟合".into()),
        }),
    }
}

async fn api_query(
    state: State<Arc<AppState>>,
    Json(req): Json<QueryReq>,
) -> impl IntoResponse {
    // 订阅 MQTT 事件（先订阅再发命令，避免竞争）
    let mut rx = state.mqtt_events.subscribe();

    // 发送查询命令
    let _ = state
        .cmd_tx
        .send(MqttCommand::GetCalibration { gate_id: req.gate })
        .await;

    // 等待 ESP32 应答（最多 3 秒）
    let mut matched = Vec::new();
    let deadline = tokio::time::Duration::from_secs(3);
    let start = tokio::time::Instant::now();

    loop {
        let remaining = deadline.checked_sub(start.elapsed()).unwrap_or_default();
        if remaining.is_zero() {
            break;
        }
        match timeout(remaining, rx.recv()).await {
            Ok(Ok(MqttEvent::CalibrationState { gate_id, l_eff_um, tau_offset_ns })) => {
                if req.gate.map(|g| g == gate_id).unwrap_or(true) {
                    matched.push(serde_json::json!({
                        "gate": gate_id,
                        "l_eff_um": l_eff_um,
                        "tau_offset_ns": tau_offset_ns,
                    }));
                    // 如果只查单个门，收到后立即返回
                    if req.gate == Some(gate_id) {
                        break;
                    }
                }
            }
            Ok(Ok(_)) => continue,
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(broadcast::error::RecvError::Closed)) => break,
            Err(_elapsed) => break,
        }
    }

    if matched.is_empty() {
        (
            axum::http::StatusCode::GATEWAY_TIMEOUT,
            Json(serde_json::json!({"ok": false, "msg": "查询超时，ESP32 未响应"})),
        )
    } else {
        (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({"ok": true, "calibration": matched})),
        )
    }
}

async fn api_save_local(state: State<Arc<AppState>>) -> Json<ApiResponse> {
    let s = state.session.lock().await;
    match s.last_fit.as_ref() {
        Some(fit) => {
            let mut cal = s.saved.clone();
            cal.gates.insert(
                s.active_gate,
                storage::GateParams {
                    l_eff_um: fit.l_eff_um.round() as i32,
                    tau_offset_ns: fit.tau_offset_ns.round() as i32,
                },
            );
            cal.last_updated = chrono::Local::now()
                .format("%Y-%m-%dT%H:%M:%S")
                .to_string();
            storage::save(&cal);
            let filename = storage::save_run(s.active_gate, &s.points, fit);
            Json(ApiResponse {
                ok: true,
                msg: Some(format!("已保存 (run: {filename})")),
            })
        }
        None => Json(ApiResponse {
            ok: false,
            msg: Some("请先执行拟合".into()),
        }),
    }
}

async fn api_export(state: State<Arc<AppState>>) -> Json<ApiResponse> {
    let s = state.session.lock().await;
    match s.last_fit.as_ref() {
        Some(fit) => {
            let filename = storage::save_run(s.active_gate, &s.points, fit);
            Json(ApiResponse {
                ok: true,
                msg: Some(filename),
            })
        }
        None => Json(ApiResponse {
            ok: false,
            msg: Some("请先执行拟合".into()),
        }),
    }
}

async fn api_load_run(
    state: State<Arc<AppState>>,
    Json(req): Json<LoadRunReq>,
) -> impl IntoResponse {
    match storage::load_run(&req.path) {
        Some(run) => {
            let mut s = state.session.lock().await;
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

    // 发送初始状态
    {
        let s = state.session.lock().await;
        let msg = serde_json::json!({
            "type": "init",
            "saved_calibration": s.saved,
            "esp32_cal": {
                "0": {"l_eff_um": s.esp32_cal[0].0, "tau_offset_ns": s.esp32_cal[0].1},
                "1": {"l_eff_um": s.esp32_cal[1].0, "tau_offset_ns": s.esp32_cal[1].1},
            },
            "runs": storage::list_runs(),
        });
        let _ = ws_tx.send(Message::Text(msg.to_string().into())).await;
    }

    // 连接时自动查询 ESP32 校准状态
    let _ = state
        .cmd_tx
        .send(MqttCommand::GetCalibration { gate_id: None })
        .await;

    loop {
        tokio::select! {
            // 只处理 WebSocket 关闭/ping，不再接收命令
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

            // MQTT 实时事件推送
            event = event_rx.recv() => {
                match event {
                    Ok(e) => {
                        match &e {
                            MqttEvent::Speed { gate_id, speed_ms, dt_us } => {
                                // 采集模式：自动捕获数据点
                                handle_sample_capture(
                                    *gate_id, *speed_ms, *dt_us, &state.session, &mut ws_tx,
                                ).await;
                            }
                            MqttEvent::CalibrationState { gate_id, l_eff_um, tau_offset_ns } => {
                                let mut s = state.session.lock().await;
                                s.esp32_cal[*gate_id as usize] = (*l_eff_um, *tau_offset_ns);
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
/// 创建的点会存入 session，并通过 ws_tx 通知前端
async fn handle_sample_capture(
    gate_id: u8,
    speed_ms: f64,
    _dt_us: u64,
    session: &Mutex<CalSession>,
    ws_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
) {
    let mut s = session.lock().await;
    let h_mm = match s.pending_h_mm.take() {
        Some(h) if gate_id == s.active_gate && speed_ms > 0.01 => h,
        _ => return,
    };

    let v_true_ms = calibration::v_true_from_height(h_mm, 9.81);
    let dt_meas_us = if speed_ms > 0.001 {
        10000.0 / speed_ms
    } else {
        0.0
    };

    let point = CalibrationPoint {
        h_mm,
        v_true_ms,
        dt_meas_us,
        v_meas_ms: speed_ms,
    };

    s.points.push(point);

    let json = serde_json::json!({
        "type": "sample_captured",
        "h_mm": h_mm,
        "v_meas_ms": speed_ms,
        "v_true_ms": v_true_ms,
        "dt_us": dt_meas_us,
        "count": s.points.len(),
    });
    let _ = ws_tx.send(Message::Text(json.to_string().into())).await;
}

fn mqtt_event_to_json(e: &MqttEvent) -> String {
    match e {
        MqttEvent::Speed {
            gate_id,
            speed_ms,
            dt_us,
        } => serde_json::json!({
            "type": "live_speed",
            "gate": gate_id,
            "speed_ms": speed_ms,
            "dt_us": dt_us,
        })
        .to_string(),
        MqttEvent::Temperature { temp_c } => serde_json::json!({
            "type": "temp",
            "c": temp_c,
        })
        .to_string(),
        MqttEvent::Humidity { rh_pct } => serde_json::json!({
            "type": "rh",
            "pct": rh_pct,
        })
        .to_string(),
        MqttEvent::CalibrationState {
            gate_id,
            l_eff_um,
            tau_offset_ns,
        } => serde_json::json!({
            "type": "esp32_ack",
            "gate": gate_id,
            "l_eff_um": l_eff_um,
            "tau_offset_ns": tau_offset_ns,
        })
        .to_string(),
    }
}
