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
    let (event_tx, _) = broadcast::channel::<MqttEvent>(256);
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
            client.subscribe(t, QoS::AtMostOnce).await.ok();
        }
        tracing::info!("subscribed to {} topics", sub_topics.len());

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
        Err(_) => return,
    };
    let topic = &p.topic;

    // gate0/speed/state 或 gate1/speed/state
    if topic.contains("/gate") && topic.ends_with("/speed/state") {
        let gate_id = if topic.contains("gate0") { 0 } else { 1 };
        if let Ok(speed_ms) = payload.parse::<f64>() {
            // dt 会单独通过 dt/state 发过来
            let _ = event_tx.send(MqttEvent::Speed {
                gate_id,
                speed_ms,
                dt_us: 0, // 后面 dt/state 会更新
            });
        }
    }

    // gate0/dt/state 或 gate1/dt/state — 配合 speed 使用
    if topic.contains("/gate") && topic.ends_with("/dt/state") {
        let gate_id = if topic.contains("gate0") { 0 } else { 1 };
        if let Ok(dt_ms) = payload.parse::<f64>() {
            // dt_us = dt_ms * 1000
            let dt_us = (dt_ms * 1000.0) as u64;
            // 注：这里单独发送 dt，但 speed 需要组合。为了简化，
            // 我们保留 dt 值，让前端通过 v=L/dt 反算 raw speed。
            // 实际上 speed/state 已经发的是校准后速度了，所以这里
            // 我们直接用 speed topic 中的值即可。
            let _ = event_tx.send(MqttEvent::Speed {
                gate_id,
                speed_ms: 0.0,
                dt_us,
            });
        }
    }

    // temp/state
    if topic.ends_with("/temp/state") {
        if let Ok(temp_c) = payload.parse::<f64>() {
            let _ = event_tx.send(MqttEvent::Temperature { temp_c });
        }
    }

    // rh/state
    if topic.ends_with("/rh/state") {
        if let Ok(rh_pct) = payload.parse::<f64>() {
            let _ = event_tx.send(MqttEvent::Humidity { rh_pct });
        }
    }

    // cal/state — ESP32 ACK
    if topic.ends_with("/cal/state") {
        let parts: Vec<&str> = payload.split(',').collect();
        if parts.len() == 3 {
            if let (Ok(gate_id), Ok(l_eff_um), Ok(tau_offset_ns)) = (
                parts[0].parse::<u8>(),
                parts[1].parse::<i32>(),
                parts[2].parse::<i32>(),
            ) {
                let _ = event_tx.send(MqttEvent::CalibrationState {
                    gate_id,
                    l_eff_um,
                    tau_offset_ns,
                });
            }
        }
    }
}
