use rumqttc::{AsyncClient, Event, Incoming, MqttOptions, Publish, QoS};
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};

/// 设备标识，必须与 esp32-hardware/src/mqtt.rs 中的 DEVICE_NONCE 保持一致。
/// 更改时两边同步更新。
const DEVICE_NONCE: &str = "a3f1";

/// MQTT 事件（从 broker 收到的实时数据）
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

/// 启动 MQTT 客户端
pub async fn start(
    broker_host: &str,
    broker_port: u16,
) -> (
    broadcast::Sender<MqttEvent>,
    mpsc::Sender<MqttCommand>,
) {
    let (event_tx, _) = broadcast::channel::<MqttEvent>(512);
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
    let prefix = format!("homeassistant/sensor/lightgate-{}", DEVICE_NONCE);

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
            let _ = event_tx.send(MqttEvent::Speed { gate_id, speed_ms, dt_us: embedded_dt_us });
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
                let _ = event_tx.send(MqttEvent::Speed { gate_id, speed_ms: 0.0, dt_us });
            }
            _ => tracing::warn!("unparseable dt on gate{gate_id}: '{payload}'"),
        }
    } else if topic.ends_with("/temp/state") {
        match payload.parse::<f64>() {
            Ok(temp_c) if temp_c.is_finite() => {
                let _ = event_tx.send(MqttEvent::Temperature { temp_c });
            }
            _ => tracing::warn!("unparseable temperature: '{payload}'"),
        }
    } else if topic.ends_with("/rh/state") {
        match payload.parse::<f64>() {
            Ok(rh_pct) if rh_pct.is_finite() => {
                let _ = event_tx.send(MqttEvent::Humidity { rh_pct });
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
                let _ = event_tx.send(MqttEvent::CalibrationState { gate_id, l_eff_um, tau_offset_ns });
            }
            _ => tracing::warn!("unparseable cal/state fields: '{payload}'"),
        }
    }
}
