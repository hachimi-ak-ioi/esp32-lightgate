use rumqttc::{AsyncClient, Event, Incoming, MqttOptions, Publish, QoS};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{broadcast, mpsc};

use lightgate_protocol::{DEVICE_NONCE, TOPIC_PREFIX};

/// 主机端 MQTT 通信模块
///
/// 建立到 MQTT broker 的连接，接收传感器事件并转发到广播通道，
/// 同时提供命令通道用于向设备发送校准等指令。
#[derive(Debug, Clone)]
pub enum MqttEvent {
    /// 测速数据
    Speed {
        gate_id: u8,
        speed_ms: f64,
        dt_us: u64,
    },
    /// 温度
    Temperature { temp_c: f64 },
    /// 湿度
    Humidity { rh_pct: f64 },
    /// 校准状态变化（ESP32 ACK）
    CalibrationState {
        gate_id: u8,
        l_eff_um: i32,
        tau_offset_ns: i32,
    },
}

/// 广播通道丢包计数器（累计丢弃的 MQTT 事件数）
pub static DROPPED_EVENTS: AtomicU64 = AtomicU64::new(0);

/// 主机端 → MQTT 的命令
#[derive(Debug, Clone)]
pub enum MqttCommand {
    SetCalibration {
        gate_id: u8,
        l_eff_um: i32,
        tau_offset_ns: i32,
    },
    GetCalibration {
        gate_id: Option<u8>,
    },
}

/// JSON-parsed speed event from MQTT payload.
///
/// Expected JSON format:
/// ```json
/// {"gate":0,"speed":1.234,"dir":"fwd","ts_us":123456789}
/// ```
#[derive(Debug, Clone, serde::Deserialize)]
pub struct SpeedEvent {
    pub gate: u8,
    pub speed: f64,
    #[serde(default = "default_dir")]
    pub dir: String,
    pub ts_us: u64,
}

fn default_dir() -> String {
    "fwd".to_string()
}

/// JSON-parsed environment event (temperature + humidity) from MQTT payload.
///
/// Expected JSON format:
/// ```json
/// {"temp":25.3,"hum":60.1}
/// ```
#[derive(Debug, Clone, serde::Deserialize)]
pub struct EnvEvent {
    pub temp: f64,
    pub hum: f64,
}

/// Parse a JSON speed event payload into an `MqttEvent`.
///
/// Validates that `gate` is 0 or 1.
pub fn parse_speed_event(payload: &str) -> Result<MqttEvent, String> {
    let se: SpeedEvent = serde_json::from_str(payload).map_err(|e| format!("JSON error: {e}"))?;
    if se.gate > 1 {
        return Err(format!("gate out of range: {}, expected 0 or 1", se.gate));
    }
    Ok(MqttEvent::Speed {
        gate_id: se.gate,
        speed_ms: se.speed,
        dt_us: se.ts_us,
    })
}

/// Parse a JSON environment event payload into `MqttEvent`s (Temperature + Humidity).
pub fn parse_env_event(payload: &str) -> Result<Vec<MqttEvent>, String> {
    let ee: EnvEvent = serde_json::from_str(payload).map_err(|e| format!("JSON error: {e}"))?;
    Ok(vec![
        MqttEvent::Temperature { temp_c: ee.temp },
        MqttEvent::Humidity { rh_pct: ee.hum },
    ])
}

/// 启动 MQTT 客户端
pub async fn start(
    broker_host: &str,
    broker_port: u16,
) -> (
    broadcast::Sender<MqttEvent>,
    mpsc::Sender<MqttCommand>,
) {
    let (event_tx, _) = broadcast::channel::<MqttEvent>(4096);
    let (cmd_tx, cmd_rx) = mpsc::channel::<MqttCommand>(32);

    let event_tx_clone = event_tx.clone();
    let broker = broker_host.to_string();

    tokio::spawn(async move {
        mqtt_loop(broker, broker_port, event_tx_clone, cmd_rx).await;
    });

    (event_tx, cmd_tx)
}

async fn mqtt_loop(
    broker: String,
    port: u16,
    event_tx: broadcast::Sender<MqttEvent>,
    mut cmd_rx: mpsc::Receiver<MqttCommand>,
) {
    let client_id = format!("lightgate-host-{}", DEVICE_NONCE);
    let prefix = format!("{}-{}", TOPIC_PREFIX, DEVICE_NONCE);

    loop {
        tracing::info!("connecting to MQTT broker {broker}:{port}...");

        let mut opts = MqttOptions::new(&client_id, &broker, port);
        opts.set_keep_alive(std::time::Duration::from_secs(15));

        let (client, mut eventloop) = AsyncClient::new(opts, 256);

        // 订阅所有相关 topic
        let sub_topics = [
            format!("{prefix}/gate0/speed/state"),
            format!("{prefix}/gate0/dt/state"),
            format!("{prefix}/gate1/speed/state"),
            format!("{prefix}/gate1/dt/state"),
            format!("{prefix}/temp/state"),
            format!("{prefix}/rh/state"),
            format!("{prefix}/cal/state"),
        ];
        for t in &sub_topics {
            match client.subscribe(t, QoS::AtMostOnce).await {
                Ok(_) => tracing::info!("subscribed: {t}"),
                Err(e) => tracing::warn!("failed to subscribe {t}: {e}"),
            }
        }

        let client = Arc::new(client);

        // 主事件循环
        loop {
            tokio::select! {
                // MQTT 消息
                notification = eventloop.poll() => {
                    match notification {
                        Ok(Event::Incoming(Incoming::Publish(p))) => {
                            handle_publish(&p, &event_tx);
                        }
                        Ok(Event::Incoming(_)) => {
                            // ConnAck, SubAck 等，忽略
                        }
                        Ok(Event::Outgoing(_)) => {}
                        Err(e) => {
                            tracing::warn!("MQTT connection error: {e}, reconnecting...");
                            break;
                        }
                    }
                }

                // 主机端命令
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(MqttCommand::SetCalibration { gate_id, l_eff_um, tau_offset_ns }) => {
                            let payload = format!("{gate_id},{l_eff_um},{tau_offset_ns}");
                            let topic = format!("{prefix}/cmd/cal/set");
                            if let Err(e) = client.publish(&topic, QoS::AtMostOnce, false, payload.as_bytes()).await {
                                tracing::error!("failed to publish cal/set: {e}");
                            } else {
                                tracing::info!("published cal/set: {payload}");
                            }
                        }
                        Some(MqttCommand::GetCalibration { gate_id }) => {
                            let payload = match gate_id {
                                Some(g) => format!("{g}"),
                                None => "*".to_string(),
                            };
                            let topic = format!("{prefix}/cmd/cal/get");
                            if let Err(e) = client.publish(&topic, QoS::AtMostOnce, false, payload.as_bytes()).await {
                                tracing::error!("failed to publish cal/get: {e}");
                            } else {
                                tracing::info!("published cal/get: {payload}");
                            }
                        }
                        None => {
                            // cmd_tx 被 drop，退出
                            tracing::info!("cmd channel closed, shutting down MQTT");
                            return;
                        }
                    }
                }
            }
        }

        // 断开后等待再重连
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    }
}

/// Send an event to the broadcast channel.
///
/// tokio::sync::broadcast::Sender::send() only returns an error when there are
/// zero active receivers (all WebSocket clients disconnected). When there *are*
/// receivers but they are slow, old messages are overwritten in the ring buffer
/// and the slow receivers get RecvError::Lagged — send() itself never "fails
/// full". This means the "dropped" warning below fires only when no WebSocket
/// client is subscribed, which is normal when the dashboard is not open.
fn try_send(event_tx: &broadcast::Sender<MqttEvent>, event: MqttEvent) {
    if let Err(_dropped) = event_tx.send(event) {
        let total = DROPPED_EVENTS.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::debug!("MQTT event dropped: no WebSocket receivers (total: {total})");
    }
}

fn handle_publish(p: &Publish, event_tx: &broadcast::Sender<MqttEvent>) {
    let payload = match std::str::from_utf8(&p.payload) {
        Ok(s) => s.trim(),
        Err(e) => {
            tracing::warn!("MQTT payload not UTF-8 on {}: {e}", p.topic);
            return;
        }
    };
    let topic = &p.topic;

    // gate0/speed/state 或 gate1/speed/state
    if topic.ends_with("/speed/state") {
        let gate_id = if topic.ends_with("gate0/speed/state") {
            0
        } else if topic.ends_with("gate1/speed/state") {
            1
        } else {
            return;
        };
        // 尝试解析组合格式 "speed,dt" (ESP32 firmware 合并 dt+speed)。
        // 如未包含逗号则回退到仅 speed 的旧格式。
        let (speed_ms, embedded_dt_us) = if let Some((speed_str, dt_str)) = payload.split_once(',') {
            let s = speed_str.trim().parse::<f64>().unwrap_or(0.0);
            let d = dt_str.trim().parse::<f64>().unwrap_or(0.0);
            (s, if d > 0.0 && d.is_finite() { (d * 1000.0 + 0.5) as u64 } else { 0 })
        } else {
            (payload.parse::<f64>().unwrap_or(0.0), 0)
        };
        if speed_ms.is_finite() && speed_ms > 0.0 {
            try_send(event_tx, MqttEvent::Speed { gate_id, speed_ms, dt_us: embedded_dt_us });
        } else {
            tracing::warn!("unparseable or zero speed on gate{gate_id}: '{payload}'");
        }
    } else if topic.ends_with("/dt/state") {
        let gate_id = if topic.ends_with("gate0/dt/state") {
            0
        } else if topic.ends_with("gate1/dt/state") {
            1
        } else {
            return;
        };
        match payload.parse::<f64>() {
            Ok(dt_ms) if dt_ms.is_finite() && dt_ms >= 0.0 => {
                let dt_us = (dt_ms * 1000.0 + 0.5) as u64;
                try_send(event_tx, MqttEvent::Speed { gate_id, speed_ms: 0.0, dt_us });
            }
            _ => tracing::warn!("unparseable dt on gate{gate_id}: '{payload}'"),
        }
    } else if topic.ends_with("/temp/state") {
        match payload.parse::<f64>() {
            Ok(temp_c) if temp_c.is_finite() => {
                try_send(event_tx, MqttEvent::Temperature { temp_c });
            }
            _ => tracing::warn!("unparseable temperature: '{payload}'"),
        }
    } else if topic.ends_with("/rh/state") {
        match payload.parse::<f64>() {
            Ok(rh_pct) if rh_pct.is_finite() => {
                try_send(event_tx, MqttEvent::Humidity { rh_pct });
            }
            _ => tracing::warn!("unparseable humidity: '{payload}'"),
        }
    } else if topic.ends_with("/cal/state") {
        let parts: Vec<&str> = payload.split(',').collect();
        if parts.len() != 3 {
            tracing::warn!("malformed cal/state payload: '{payload}'");
            return;
        }
        match (parts[0].parse::<u8>(), parts[1].parse::<i32>(), parts[2].parse::<i32>()) {
            (Ok(gate_id), Ok(l_eff_um), Ok(tau_offset_ns)) => {
                try_send(event_tx, MqttEvent::CalibrationState { gate_id, l_eff_um, tau_offset_ns });
            }
            _ => tracing::warn!("unparseable cal/state fields: '{payload}'"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ─── Helpers ──────────────────────────────────────────────────────

    fn make_publish(topic: &str, payload: &str) -> rumqttc::Publish {
        rumqttc::Publish {
            dup: false,
            qos: rumqttc::QoS::AtMostOnce,
            retain: false,
            topic: topic.to_owned(),
            pkid: 0,
            payload: payload.as_bytes().to_vec().into(),
        }
    }

    // ─── SpeedEvent JSON parsing ──────────────────────────────────────

    #[test]
    fn speed_event_parse_fwd() {
        let json = r#"{"gate":0,"speed":1.234,"dir":"fwd","ts_us":123456789}"#;
        let event = parse_speed_event(json).unwrap();
        match event {
            MqttEvent::Speed { gate_id, speed_ms, dt_us } => {
                assert_eq!(gate_id, 0);
                assert!((speed_ms - 1.234).abs() < 1e-9);
                assert_eq!(dt_us, 123456789);
            }
            _ => panic!("expected Speed event"),
        }
    }

    #[test]
    fn speed_event_parse_rev() {
        let json = r#"{"gate":1,"speed":2.5,"dir":"rev","ts_us":987654321}"#;
        let event = parse_speed_event(json).unwrap();
        match event {
            MqttEvent::Speed { gate_id, speed_ms, dt_us } => {
                assert_eq!(gate_id, 1);
                assert!((speed_ms - 2.5).abs() < 1e-9);
                assert_eq!(dt_us, 987654321);
            }
            _ => panic!("expected Speed event"),
        }
    }

    #[test]
    fn speed_event_missing_dir_defaults_to_fwd() {
        let json = r#"{"gate":0,"speed":3.0,"ts_us":100}"#;
        let se: SpeedEvent = serde_json::from_str(json).unwrap();
        assert_eq!(se.dir, "fwd");
        let event = parse_speed_event(json).unwrap();
        match event {
            MqttEvent::Speed { gate_id, speed_ms, dt_us } => {
                assert_eq!(gate_id, 0);
                assert!((speed_ms - 3.0).abs() < 1e-9);
                assert_eq!(dt_us, 100);
            }
            _ => panic!("expected Speed event"),
        }
    }

    // ─── EnvEvent JSON parsing ────────────────────────────────────────

    #[test]
    fn env_event_parse_typical() {
        let json = r#"{"temp":25.3,"hum":60.1}"#;
        let events = parse_env_event(json).unwrap();
        assert_eq!(events.len(), 2);
        match &events[0] {
            MqttEvent::Temperature { temp_c } => assert!((temp_c - 25.3).abs() < 1e-9),
            _ => panic!("expected Temperature"),
        }
        match &events[1] {
            MqttEvent::Humidity { rh_pct } => assert!((rh_pct - 60.1).abs() < 1e-9),
            _ => panic!("expected Humidity"),
        }
    }

    #[test]
    fn env_event_boundary_temp_0c() {
        let json = r#"{"temp":0.0,"hum":50.0}"#;
        let events = parse_env_event(json).unwrap();
        match &events[0] {
            MqttEvent::Temperature { temp_c } => assert!((*temp_c).abs() < 1e-9),
            _ => panic!("expected Temperature"),
        }
    }

    #[test]
    fn env_event_boundary_temp_50c() {
        let json = r#"{"temp":50.0,"hum":50.0}"#;
        let events = parse_env_event(json).unwrap();
        match &events[0] {
            MqttEvent::Temperature { temp_c } => assert!((temp_c - 50.0).abs() < 1e-9),
            _ => panic!("expected Temperature"),
        }
    }

    #[test]
    fn env_event_boundary_hum_0_pct() {
        let json = r#"{"temp":20.0,"hum":0.0}"#;
        let events = parse_env_event(json).unwrap();
        match &events[1] {
            MqttEvent::Humidity { rh_pct } => assert!((*rh_pct).abs() < 1e-9),
            _ => panic!("expected Humidity"),
        }
    }

    #[test]
    fn env_event_boundary_hum_100_pct() {
        let json = r#"{"temp":20.0,"hum":100.0}"#;
        let events = parse_env_event(json).unwrap();
        match &events[1] {
            MqttEvent::Humidity { rh_pct } => assert!((rh_pct - 100.0).abs() < 1e-9),
            _ => panic!("expected Humidity"),
        }
    }

    // ─── Malformed JSON ───────────────────────────────────────────────

    #[test]
    fn malformed_json_returns_error() {
        assert!(parse_speed_event("not json").is_err());
        assert!(parse_env_event("not json").is_err());
    }

    #[test]
    fn malformed_json_broken_object() {
        let json = r#"{"gate":0,"speed""#;
        assert!(parse_speed_event(json).is_err());
    }

    #[test]
    fn malformed_json_random_bytes() {
        assert!(parse_speed_event("\x00\x01\x02").is_err());
        assert!(parse_env_event("\x00\x01\x02").is_err());
    }

    // ─── Empty / null payload ────────────────────────────────────────

    #[test]
    fn empty_string_returns_error() {
        assert!(parse_speed_event("").is_err());
        assert!(parse_env_event("").is_err());
    }

    #[test]
    fn null_json_returns_error() {
        assert!(parse_speed_event("null").is_err());
        assert!(parse_env_event("null").is_err());
    }

    #[test]
    fn empty_json_object_does_not_panic() {
        let r = parse_speed_event(r#"{}"#);
        assert!(r.is_err());
    }

    // ─── Missing fields ──────────────────────────────────────────────

    #[test]
    fn speed_event_missing_speed_field() {
        assert!(parse_speed_event(r#"{"gate":0,"ts_us":100}"#).is_err());
    }

    #[test]
    fn speed_event_missing_gate_field() {
        assert!(parse_speed_event(r#"{"speed":1.0,"ts_us":100}"#).is_err());
    }

    #[test]
    fn speed_event_missing_ts_us_field() {
        assert!(parse_speed_event(r#"{"gate":0,"speed":1.0}"#).is_err());
    }

    #[test]
    fn env_event_missing_temp_field() {
        assert!(parse_env_event(r#"{"hum":50.0}"#).is_err());
    }

    #[test]
    fn env_event_missing_hum_field() {
        assert!(parse_env_event(r#"{"temp":25.0}"#).is_err());
    }

    // ─── Unexpected extra fields ─────────────────────────────────────

    #[test]
    fn speed_event_extra_fields_ignored() {
        let json = r#"{"gate":0,"speed":1.5,"dir":"fwd","ts_us":100,"extra":"foo","other":42}"#;
        let event = parse_speed_event(json).unwrap();
        match event {
            MqttEvent::Speed { gate_id, speed_ms, dt_us } => {
                assert_eq!(gate_id, 0);
                assert!((speed_ms - 1.5).abs() < 1e-9);
                assert_eq!(dt_us, 100);
            }
            _ => panic!("expected Speed"),
        }
    }

    #[test]
    fn env_event_extra_fields_ignored() {
        let json = r#"{"temp":22.0,"hum":55.0,"extra":"data","flag":true}"#;
        let events = parse_env_event(json).unwrap();
        assert_eq!(events.len(), 2);
    }

    // ─── Invalid types ───────────────────────────────────────────────

    #[test]
    fn speed_event_gate_as_string_fails() {
        assert!(parse_speed_event(r#"{"gate":"abc","speed":1.0,"ts_us":100}"#).is_err());
    }

    #[test]
    fn speed_event_speed_as_string_fails() {
        assert!(parse_speed_event(r#"{"gate":0,"speed":"fast","ts_us":100}"#).is_err());
    }

    #[test]
    fn speed_event_ts_us_as_string_fails() {
        assert!(parse_speed_event(r#"{"gate":0,"speed":1.0,"ts_us":"now"}"#).is_err());
    }

    #[test]
    fn env_event_temp_as_string_fails() {
        assert!(parse_env_event(r#"{"temp":"hot","hum":50.0}"#).is_err());
    }

    #[test]
    fn env_event_hum_as_string_fails() {
        assert!(parse_env_event(r#"{"temp":25.0,"hum":"wet"}"#).is_err());
    }

    #[test]
    fn speed_event_gate_as_float() {
        assert!(parse_speed_event(r#"{"gate":1.5,"speed":1.0,"ts_us":100}"#).is_err());
    }

    #[test]
    fn speed_event_speed_as_boolean() {
        assert!(parse_speed_event(r#"{"gate":0,"speed":true,"ts_us":100}"#).is_err());
    }

    // ─── Out-of-range values ─────────────────────────────────────────

    #[test]
    fn speed_event_gate_2_rejected() {
        let json = r#"{"gate":2,"speed":1.0,"ts_us":100}"#;
        assert!(parse_speed_event(json).is_err());
    }

    #[test]
    fn speed_event_gate_255_rejected() {
        let json = r#"{"gate":255,"speed":1.0,"ts_us":100}"#;
        assert!(parse_speed_event(json).is_err());
    }

    #[test]
    fn speed_event_negative_gate_rejected() {
        assert!(parse_speed_event(r#"{"gate":-1,"speed":1.0,"ts_us":100}"#).is_err());
    }

    #[test]
    fn speed_event_negative_speed_allowed() {
        let event = parse_speed_event(r#"{"gate":0,"speed":-1.5,"ts_us":100}"#).unwrap();
        match event {
            MqttEvent::Speed { speed_ms, .. } => assert!(speed_ms < 0.0),
            _ => panic!("expected Speed"),
        }
    }

    #[test]
    fn speed_event_zero_speed_allowed() {
        let event = parse_speed_event(r#"{"gate":0,"speed":0.0,"ts_us":100}"#).unwrap();
        match event {
            MqttEvent::Speed { speed_ms, .. } => assert!((speed_ms).abs() < 1e-9),
            _ => panic!("expected Speed"),
        }
    }

    // ─── Duplicate detection (same gate + ts_us) ────────────────────

    #[test]
    fn same_speed_event_parsed_twice_produces_identical_events() {
        let json = r#"{"gate":0,"speed":1.234,"dir":"fwd","ts_us":123456789}"#;
        let e1 = parse_speed_event(json).unwrap();
        let e2 = parse_speed_event(json).unwrap();
        match (&e1, &e2) {
            (MqttEvent::Speed { gate_id: g1, speed_ms: s1, dt_us: t1 },
             MqttEvent::Speed { gate_id: g2, speed_ms: s2, dt_us: t2 }) => {
                assert_eq!(g1, g2);
                assert!((s1 - s2).abs() < 1e-9);
                assert_eq!(t1, t2);
            }
            _ => panic!("both should be Speed"),
        }
    }

    #[test]
    fn different_gates_same_ts_us_are_not_duplicates() {
        let e0 = parse_speed_event(r#"{"gate":0,"speed":1.0,"ts_us":100}"#).unwrap();
        let e1 = parse_speed_event(r#"{"gate":1,"speed":2.0,"ts_us":100}"#).unwrap();
        match (&e0, &e1) {
            (MqttEvent::Speed { gate_id: g1, speed_ms: s1, .. },
             MqttEvent::Speed { gate_id: g2, speed_ms: s2, .. }) => {
                assert_eq!(*g1, 0);
                assert_eq!(*g2, 1);
                assert!((s1 - 1.0).abs() < 1e-9);
                assert!((s2 - 2.0).abs() < 1e-9);
            }
            _ => panic!("both should be Speed"),
        }
    }

    // ─── Event ordering (non-monotonic timestamps) ───────────────────

    #[test]
    fn non_monotonic_timestamps_still_parse() {
        let json1 = r#"{"gate":0,"speed":1.0,"ts_us":200}"#;
        let json2 = r#"{"gate":0,"speed":1.5,"ts_us":100}"#;
        let e1 = parse_speed_event(json1).unwrap();
        let e2 = parse_speed_event(json2).unwrap();
        match (&e1, &e2) {
            (MqttEvent::Speed { dt_us: t1, .. }, MqttEvent::Speed { dt_us: t2, .. }) => {
                assert_eq!(*t1, 200);
                assert_eq!(*t2, 100);
                assert!(*t2 < *t1);
            }
            _ => panic!("both should be Speed"),
        }
    }

    #[test]
    fn same_timestamp_multiple_gates_is_ok() {
        let e0 = parse_speed_event(r#"{"gate":0,"speed":1.0,"ts_us":500}"#).unwrap();
        let e1 = parse_speed_event(r#"{"gate":1,"speed":2.0,"ts_us":500}"#).unwrap();
        match (&e0, &e1) {
            (MqttEvent::Speed { gate_id: g1, dt_us: t1, .. },
             MqttEvent::Speed { gate_id: g2, dt_us: t2, .. }) => {
                assert_eq!(*g1, 0);
                assert_eq!(*g2, 1);
                assert_eq!(*t1, 500);
                assert_eq!(*t2, 500);
            }
            _ => panic!("both should be Speed"),
        }
    }

    // ─── handle_publish with mock rumqttc::Publish ───────────────────

    #[test]
    fn handle_publish_speed_combined_format() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/gate0/speed/state",
            "1.23,5.678",
        );
        handle_publish(&p, &tx);

        let event = rx.try_recv().expect("should have received an event");
        match event {
            MqttEvent::Speed { gate_id, speed_ms, dt_us } => {
                assert_eq!(gate_id, 0);
                assert!((speed_ms - 1.23).abs() < 1e-9);
                assert_eq!(dt_us, 5678);
            }
            _ => panic!("expected Speed"),
        }
    }

    #[test]
    fn handle_publish_speed_old_format() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/gate0/speed/state",
            "2.5",
        );
        handle_publish(&p, &tx);

        let event = rx.try_recv().expect("should have received an event");
        match event {
            MqttEvent::Speed { gate_id, speed_ms, dt_us } => {
                assert_eq!(gate_id, 0);
                assert!((speed_ms - 2.5).abs() < 1e-9);
                assert_eq!(dt_us, 0);
            }
            _ => panic!("expected Speed"),
        }
    }

    #[test]
    fn handle_publish_speed_gate1() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/gate1/speed/state",
            "3.14,10.0",
        );
        handle_publish(&p, &tx);

        let event = rx.try_recv().expect("should have received an event");
        match event {
            MqttEvent::Speed { gate_id, speed_ms, dt_us } => {
                assert_eq!(gate_id, 1);
                assert!((speed_ms - 3.14).abs() < 1e-9);
                assert_eq!(dt_us, 10000);
            }
            _ => panic!("expected Speed"),
        }
    }

    #[test]
    fn handle_publish_speed_zero_silently_dropped() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/gate0/speed/state",
            "0.0",
        );
        handle_publish(&p, &tx);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn handle_publish_dt_event() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/gate0/dt/state",
            "12.345",
        );
        handle_publish(&p, &tx);

        let event = rx.try_recv().expect("should have received an event");
        match event {
            MqttEvent::Speed { gate_id, speed_ms, dt_us } => {
                assert_eq!(gate_id, 0);
                assert!((speed_ms).abs() < 1e-9);
                assert_eq!(dt_us, 12345);
            }
            _ => panic!("expected Speed"),
        }
    }

    #[test]
    fn handle_publish_dt_gate1() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/gate1/dt/state",
            "5.000",
        );
        handle_publish(&p, &tx);

        let event = rx.try_recv().expect("should have received an event");
        match event {
            MqttEvent::Speed { gate_id, dt_us, .. } => {
                assert_eq!(gate_id, 1);
                assert_eq!(dt_us, 5000);
            }
            _ => panic!("expected Speed"),
        }
    }

    #[test]
    fn handle_publish_temperature() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/temp/state",
            "25.3",
        );
        handle_publish(&p, &tx);

        let event = rx.try_recv().expect("should have received an event");
        match event {
            MqttEvent::Temperature { temp_c } => assert!((temp_c - 25.3).abs() < 1e-9),
            _ => panic!("expected Temperature"),
        }
    }

    #[test]
    fn handle_publish_humidity() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/rh/state",
            "60.1",
        );
        handle_publish(&p, &tx);

        let event = rx.try_recv().expect("should have received an event");
        match event {
            MqttEvent::Humidity { rh_pct } => assert!((rh_pct - 60.1).abs() < 1e-9),
            _ => panic!("expected Humidity"),
        }
    }

    #[test]
    fn handle_publish_cal_state() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/cal/state",
            "0,10000,500",
        );
        handle_publish(&p, &tx);

        let event = rx.try_recv().expect("should have received an event");
        match event {
            MqttEvent::CalibrationState { gate_id, l_eff_um, tau_offset_ns } => {
                assert_eq!(gate_id, 0);
                assert_eq!(l_eff_um, 10000);
                assert_eq!(tau_offset_ns, 500);
            }
            _ => panic!("expected CalibrationState"),
        }
    }

    #[test]
    fn handle_publish_cal_state_gate1() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/cal/state",
            "1,20000,-100",
        );
        handle_publish(&p, &tx);

        let event = rx.try_recv().expect("should have received an event");
        match event {
            MqttEvent::CalibrationState { gate_id, l_eff_um, tau_offset_ns } => {
                assert_eq!(gate_id, 1);
                assert_eq!(l_eff_um, 20000);
                assert_eq!(tau_offset_ns, -100);
            }
            _ => panic!("expected CalibrationState"),
        }
    }

    // ─── handle_publish error handling ───────────────────────────────

    #[test]
    fn handle_publish_empty_payload_no_panic() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/gate0/speed/state",
            "",
        );
        handle_publish(&p, &tx);
        assert!(rx.try_recv().is_err(), "no event expected");
    }

    #[test]
    fn handle_publish_invalid_utf8_no_panic() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = rumqttc::Publish {
            dup: false,
            qos: rumqttc::QoS::AtMostOnce,
            retain: false,
            topic: "homeassistant/sensor/lightgate-a3f1/gate0/speed/state".to_owned(),
            pkid: 0,
            payload: vec![0xFF, 0xFE, 0x80].into(),
        };
        handle_publish(&p, &tx);
        assert!(rx.try_recv().is_err(), "no event expected");
    }

    #[test]
    fn handle_publish_unknown_topic_noop() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/unknown/state",
            "data",
        );
        handle_publish(&p, &tx);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn handle_publish_malformed_cal_state_too_few_fields() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/cal/state",
            "0,10000",
        );
        handle_publish(&p, &tx);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn handle_publish_malformed_cal_state_non_numeric() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/cal/state",
            "abc,def,ghi",
        );
        handle_publish(&p, &tx);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn handle_publish_invalid_temperature_no_panic() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/temp/state",
            "not-a-number",
        );
        handle_publish(&p, &tx);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn handle_publish_invalid_humidity_no_panic() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/rh/state",
            "nan",
        );
        handle_publish(&p, &tx);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn handle_publish_nan_speed_no_event() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/gate0/speed/state",
            "NaN",
        );
        handle_publish(&p, &tx);
        assert!(rx.try_recv().is_err());
    }

    // ─── SpeedEvent struct direct deserialization ────────────────────

    #[test]
    fn speed_event_deserialize_full() {
        let json = r#"{"gate":0,"speed":1.234,"dir":"fwd","ts_us":123456789}"#;
        let se: SpeedEvent = serde_json::from_str(json).unwrap();
        assert_eq!(se.gate, 0);
        assert!((se.speed - 1.234).abs() < 1e-9);
        assert_eq!(se.dir, "fwd");
        assert_eq!(se.ts_us, 123456789);
    }

    #[test]
    fn speed_event_dir_rev() {
        let se: SpeedEvent =
            serde_json::from_str(r#"{"gate":1,"speed":2.0,"dir":"rev","ts_us":500}"#).unwrap();
        assert_eq!(se.dir, "rev");
    }

    #[test]
    fn speed_event_dir_defaults_to_fwd() {
        let se: SpeedEvent =
            serde_json::from_str(r#"{"gate":0,"speed":1.0,"ts_us":100}"#).unwrap();
        assert_eq!(se.dir, "fwd");
    }

    // ─── EnvEvent struct direct deserialization ──────────────────────

    #[test]
    fn env_event_deserialize_typical() {
        let ee: EnvEvent = serde_json::from_str(r#"{"temp":25.3,"hum":60.1}"#).unwrap();
        assert!((ee.temp - 25.3).abs() < 1e-9);
        assert!((ee.hum - 60.1).abs() < 1e-9);
    }

    #[test]
    fn env_event_boundaries() {
        let ee: EnvEvent = serde_json::from_str(r#"{"temp":0.0,"hum":0.0}"#).unwrap();
        assert!((ee.temp).abs() < 1e-9);
        assert!((ee.hum).abs() < 1e-9);

        let ee: EnvEvent = serde_json::from_str(r#"{"temp":50.0,"hum":100.0}"#).unwrap();
        assert!((ee.temp - 50.0).abs() < 1e-9);
        assert!((ee.hum - 100.0).abs() < 1e-9);
    }

    // ─── Large values ────────────────────────────────────────────────

    #[test]
    fn speed_event_large_values() {
        let json = r#"{"gate":0,"speed":999.999,"ts_us":18446744073709551615}"#;
        let event = parse_speed_event(json).unwrap();
        match event {
            MqttEvent::Speed { gate_id, speed_ms, dt_us } => {
                assert_eq!(gate_id, 0);
                assert!((speed_ms - 999.999).abs() < 1e-9);
                assert_eq!(dt_us, u64::MAX);
            }
            _ => panic!("expected Speed"),
        }
    }

    #[test]
    fn speed_event_negative_ts_us_fails() {
        assert!(parse_speed_event(r#"{"gate":0,"speed":1.0,"ts_us":-1}"#).is_err());
    }

    // ─── Edge cases for handle_publish topic matching ────────────────

    #[test]
    fn handle_publish_topic_does_not_match_ends_with() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/gate0/speed",
            "1.0",
        );
        handle_publish(&p, &tx);
        assert!(rx.try_recv().is_err(), "no event expected — mismatched topic");
    }

    #[test]
    fn handle_publish_partial_topic_match() {
        let (tx, _) = broadcast::channel(16);
        let mut rx = tx.subscribe();
        let p = make_publish(
            "homeassistant/sensor/lightgate-a3f1/not-speed/state",
            "1.0",
        );
        handle_publish(&p, &tx);
        assert!(rx.try_recv().is_err());
    }
}
