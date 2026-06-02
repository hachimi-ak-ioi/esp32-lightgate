//! WiFi + MQTT 发布客户端（基于 minimq）
//!
//! Actor 模型——其他任务通过 `MQTT_MAILBOX` 队列向本模块发送发布请求。

extern crate alloc;

use alloc::string::String;

use core::str::FromStr;
use core::sync::atomic::Ordering;
use core::fmt::Write;

use embassy_net::dns::{DnsQueryType, DnsSocket};
use embassy_net::tcp::TcpSocket;
use embassy_net::{Runner, Stack, StackResources};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Timer, with_timeout};
use esp_radio::wifi::scan::ScanConfig;
use esp_radio::wifi::sta::StationConfig;
use esp_radio::wifi::{AuthenticationMethod, Config as WifiConfig, PowerSaveMode, Ssid, WifiController};
use heapless::String as HString;
use minimq::{ConfigBuilder, Publication, QoS, Session, TopicFilter};
use static_cell::StaticCell;

use crate::MQTT_ALIVE;
use crate::calibration;

// ── 凭据 ───────────────────────────────────────────────────────────────
// NOTE: WiFi 凭据和 MQTT broker 地址硬编码，仅适用于局域网受信环境。
// WiFi 密码和 MQTT 数据均明文传输（无 TLS）。
// 生产部署应考虑：
//   - MQTT 端口 8883 + TLS
//   - MQTT 用户名/密码认证
//   - Broker ACL 限制 cmd/# 的发布权限
const DEVICE_NONCE: &str = "a3f1";
const WIFI_SSID: &str = "genshin";
const WIFI_PASS: &str = "1145141919810";
const BROKER_HOST: &str = "192.168.137.1";
const BROKER_PORT: u16 = 1883;

// ── 发布消息类型 ─────────────────────────────────────────────────────
/// MQTT actor 的发布请求。
/// 发送方自行构造完整的 topic 和 payload（通过 `topic()` + 格式化函数）。
pub struct MqttPublish {
    pub topic: HString<64>,
    pub payload: HString<32>,
}

/// MQTT actor 信箱。容量 8，满了会丢弃新消息（所有发送方均使用 try_send）。
pub static MQTT_MAILBOX: Channel<CriticalSectionRawMutex, MqttPublish, 8> = Channel::new();

// ── 网络栈初始化 ──────────────────────────────────────────────────────

/// 创建并返回 `embassy-net` 网络栈。
///
/// `device` 由 `esp_radio::wifi::new()` 返回的 station interface 提供。
/// 返回值中的 `Stack` 传递给 `mqtt_task`，`Runner` 必须 spawn 为 `net_task` 驱动事件循环。
pub fn init_stack(
    device: esp_radio::wifi::Interface<'static>,
) -> (
    Stack<'static>,
    Runner<'static, esp_radio::wifi::Interface<'static>>,
) {
    static RESOURCES: StaticCell<StackResources<4>> = StaticCell::new();
    let resources = RESOURCES.init(StackResources::<4>::new());
    let config = embassy_net::Config::dhcpv4(Default::default());
    embassy_net::new(device, config, resources, 0xa3f1_0001)
}

/// 驱动 `embassy-net` 事件循环。必须在 `init_stack` 后 spawn。
#[embassy_executor::task]
pub async fn net_task(mut runner: Runner<'static, esp_radio::wifi::Interface<'static>>) -> ! {
    runner.run().await
}

// ── WiFi 连接 ──────────────────────────────────────────────────────────

fn wifi_connect(ctrl: &mut WifiController<'_>) {
    // 连接前预先降低 TX 功率和启用省电，避免射频校准/连接时 21dBm 全功率
    // 导致 USB 500mA 供电欠压
    let _ = ctrl.set_max_tx_power(40); // ~10 dBm, 近距离 AP 足够
    let _ = ctrl.set_power_saving(PowerSaveMode::Maximum);
    esp_println::println!("[mqtt] WiFi connecting...");
    let cfg = StationConfig::default()
        .with_ssid(Ssid::from(WIFI_SSID))
        .with_auth_method(AuthenticationMethod::Wpa2Personal)
        .with_password(String::from(WIFI_PASS));
    if let Err(e) = ctrl.set_config(&WifiConfig::Station(cfg)) {
        esp_println::println!("[mqtt] WiFi config error: {:?}", e);
    }
}

// ── Wi-Fi 扫描 ─────────────────────────────────────────────────────────

async fn wifi_scan(ctrl: &mut WifiController<'_>) {
    esp_println::println!("[scan] scanning...");
    let results = ctrl.scan_async(&ScanConfig::default()).await;
    match results {
        Ok(aps) => {
            esp_println::println!("[scan] found {} APs:", aps.len());
            for ap in &aps {
                let rssi = ap.signal_strength;
                let bars = if rssi > -50 {
                    "■■■■"
                } else if rssi > -67 {
                    "■■■□"
                } else if rssi > -80 {
                    "■■□□"
                } else {
                    "■□□□"
                };
                let auth = match ap.auth_method {
                    Some(AuthenticationMethod::None) => "OPEN",
                    Some(AuthenticationMethod::Wpa2Personal) => "WPA2",
                    Some(AuthenticationMethod::Wpa3Personal) => "WPA3",
                    _ => "??",
                };
                esp_println::println!(
                    "  {:4}dBm {} [{:>2}] {}",
                    rssi,
                    bars,
                    ap.channel,
                    ap.ssid.as_str(),
                );
                esp_println::println!(
                    "       auth={}  bytes={:02x?}",
                    auth,
                    ap.ssid.as_str().as_bytes(),
                );
            }
        }
        Err(e) => esp_println::println!("[scan] error: {:?}", e),
    }
}

// ── MQTT 任务 ──────────────────────────────────────────────────────────

/// 尝试关联 AP（含自动重试和 3 秒退避）
async fn wifi_connect_and_wait(ctrl: &mut WifiController<'_>) {
    wifi_connect(ctrl);
    loop {
        crate::MQTT_ALIVE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        match ctrl.connect_async().await {
            Ok(_) => {
                esp_println::println!("[wifi] connected");
                return;
            }
            Err(e) => {
                esp_println::println!("[wifi] connect failed: {:?}, retry...", e);
                Timer::after(Duration::from_secs(3)).await;
                wifi_connect(ctrl);
            }
        }
    }
}

/// 等待网络栈就绪（链路层 + DHCP）
async fn wait_for_network(stack: &Stack<'_>) {
    esp_println::println!("[wifi] waiting for link...");
    loop {
        crate::MQTT_ALIVE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        if stack.is_link_up() {
            esp_println::println!("[wifi] link up");
            break;
        }
        Timer::after(Duration::from_millis(200)).await;
    }
    esp_println::println!("[wifi] waiting for DHCP...");
    loop {
        if stack.config_v4().is_some() {
            break;
        }
        Timer::after(Duration::from_millis(200)).await;
    }
}

#[embassy_executor::task]
pub async fn mqtt_task(mut controller: WifiController<'static>, stack: Stack<'static>) {
    // 延迟 WiFi 启动，让其他低功耗外设先初始化完毕，
    // 避开启动时所有模块同时上电的电流尖峰
    Timer::after(Duration::from_secs(3)).await;

    // ── 扫描附近 AP ──────────────────────────────────────────────
    wifi_scan(&mut controller).await;

    // ── 首次连接 ────────────────────────────────────────────────
    wifi_connect_and_wait(&mut controller).await;
    wait_for_network(&stack).await;

    let ip = stack.config_v4().unwrap().address.address();
    esp_println::println!("[wifi] ready, IP: {}", ip);

    // 进一步降低稳态功耗（连接前已在 wifi_connect 预设 TX=10dBm + PowerSave）
    let _ = controller.set_max_tx_power(56); // → ~14 dBm
    let _ = controller.set_power_saving(PowerSaveMode::Maximum);

    let client_id = alloc::format!("lightgate-{}", DEVICE_NONCE);

    // ── 连接监控 + MQTT 循环 ──────────────────────────────────────
    loop {
        MQTT_ALIVE.fetch_add(1, Ordering::Relaxed);

        if !controller.is_connected() {
            esp_println::println!("[wifi] DISCONNECTED, reconnecting...");
            wifi_connect_and_wait(&mut controller).await;
            wait_for_network(&stack).await;

            let ip = stack.config_v4().unwrap().address.address();
            esp_println::println!("[wifi] reconnected, IP: {}", ip);
            Timer::after(Duration::from_secs(2)).await;
            continue;
        }

        if let Err(()) = mqtt_actor(stack, &client_id).await {
            esp_println::println!("[mqtt] actor ended, reconnecting in 3s...");
            Timer::after(Duration::from_secs(3)).await;
        }
    }
}

/// MQTT actor：连接 broker → 循环收信箱消息 → publish
async fn mqtt_actor(stack: Stack<'_>, client_id: &str) -> Result<(), ()> {
    // ── 地址解析 (IP 或 DNS) + TCP 连接 ────────────────────────
    let mut sock_rx = [0u8; 1024];
    let mut sock_tx = [0u8; 1024];
    let broker_ip: embassy_net::IpAddress =
        if let Ok(ip) = core::net::Ipv4Addr::from_str(BROKER_HOST) {
            let a = ip.octets();
            let ip = embassy_net::Ipv4Address::new(a[0], a[1], a[2], a[3]);
            esp_println::println!("[mqtt] static IP: {}", BROKER_HOST);
            ip.into()
        } else {
            let dns = DnsSocket::new(stack);
            let addrs = dns.query(BROKER_HOST, DnsQueryType::A).await.map_err(|e| {
                esp_println::println!("[mqtt] DNS error: {:?}", e);
            })?;
            let ip = addrs.first().copied().ok_or_else(|| {
                esp_println::println!("[mqtt] DNS returned empty results for {}", BROKER_HOST);
            })?;
            esp_println::println!("[mqtt] DNS: {} -> {}", BROKER_HOST, ip);
            ip
        };

    let mut socket = TcpSocket::new(stack, &mut sock_rx, &mut sock_tx);
    if let Err(e) = socket.connect((broker_ip, BROKER_PORT)).await {
        esp_println::println!("[mqtt] TCP connect error: {:?}", e);
        socket.close();
        return Err(());
    }
    esp_println::println!("[mqtt] TCP connected");

    // ── minimq 会话 ────────────────────────────────────────────
    let mut mqtt_buf = [0u8; 1024];
    let mqtt_config = match ConfigBuilder::from_buffer(&mut mqtt_buf, 256) {
        Ok(c) => c,
        Err(e) => {
            esp_println::println!("[mqtt] config error: {:?}", e);
            socket.close();
            return Err(());
        }
    };
    let mqtt_config = match mqtt_config.client_id(client_id) {
        Ok(c) => c,
        Err(e) => {
            esp_println::println!("[mqtt] client_id error: {:?}", e);
            socket.close();
            return Err(());
        }
    };
    let mqtt_config = mqtt_config.keepalive_interval(10);
    let mut mqtt = Session::new(mqtt_config);

    if let Err(e) = mqtt.connect(socket).await {
        esp_println::println!("[mqtt] MQTT connect error: {:?}", e);
        Timer::after(Duration::from_secs(5)).await;
        return Err(());
    }
    esp_println::println!("[mqtt] MQTT connected");

    // ── 订阅校准命令（精确 topic，minimq 可能不支持 # 通配符） ──
    let cal_set_topic = topic("cmd/cal/set");
    let cal_get_topic = topic("cmd/cal/get");
    let set_filter = TopicFilter::new(cal_set_topic.as_str());
    let get_filter = TopicFilter::new(cal_get_topic.as_str());
    if let Err(e) = mqtt.subscribe(&[set_filter, get_filter], &[]).await {
        esp_println::println!("[mqtt] subscribe cmd error: {:?}", e);
        return Err(());
    }
    esp_println::println!("[mqtt] subscribed to {} and {}", cal_set_topic.as_str(), cal_get_topic.as_str());

    // ── Actor 循环 ─────────────────────────────────────────────
    // 每 100ms tick 一次：drive() 维持 keepalive + 收校准命令 → 检查信箱
    loop {
        MQTT_ALIVE.fetch_add(1, Ordering::Relaxed);

        // poll() 会读 socket 收 inbound 消息（drive() 不读 socket），
        // 加 200ms 超时交替处理 mailbox 的 outbound publish
        let cal_msg: Option<(HString<64>, HString<64>)> = match with_timeout(Duration::from_millis(200), mqtt.poll()).await {
            // poll() 返回 Ok(Some(msg)) — 收到 inbound publish
            Ok(Ok(Some(msg))) => {
                let topic_str = msg.topic();
                let p_str = core::str::from_utf8(msg.payload()).unwrap_or("");
                esp_println::println!("[mqtt] RECV topic={} payload={}", topic_str, p_str);
                let mut t = HString::<64>::new();
                if t.push_str(topic_str).is_err() {
                    esp_println::println!("[mqtt] cmd topic truncated");
                }
                let mut p = HString::<64>::new();
                if p.push_str(p_str).is_err() {
                    esp_println::println!("[mqtt] cmd payload truncated");
                }
                Some((t, p))
            }
            // poll() 返回 Ok(None) — 内部进度（keepalive 等），重试
            Ok(Ok(None)) => None,
            // poll() 超时 (200ms)
            Err(_timeout) => None,
            // poll() 返回 Err — 连接断开
            Ok(Err(e)) => {
                esp_println::println!("[mqtt] session error: {:?}", e);
                return Err(());
            }
        };

        if let Some((ref topic, ref payload)) = cal_msg {
            handle_inbound_publish(&mut mqtt, topic, payload).await;
        }

        // with_timeout 保证即使无消息也能定期回到 drive()
        // 100ms 超时而非 1s，减少传感器事件到 MQTT 发布的感测延迟
        match with_timeout(Duration::from_millis(100), MQTT_MAILBOX.receive()).await {
            Ok(msg) => {
                if let Err(e) = mqtt
                    .publish(
                        Publication::new(msg.topic.as_str(), msg.payload.as_bytes())
                            .qos(QoS::AtMostOnce),
                    )
                    .await
                {
                    esp_println::println!("[mqtt] publish error: {:?}", e);
                    return Err(());
                }
                esp_println::println!("[mqtt] published: {}", msg.topic);
            }
            Err(_) => {} // timeout → 下一轮 loop，drive() 会处理 keepalive
        }
    }
}

// ── 校准命令处理 ─────────────────────────────────────────────────────────

/// 处理来自 broker 的 MQTT 命令（校准设置/查询）
async fn handle_inbound_publish<IO>(
    mqtt: &mut Session<'_, IO>,
    topic: &str,
    payload: &str,
) where
    IO: minimq::Io,
{

    if topic.ends_with("cal/set") {
        // payload: "gate_id,l_eff_um,tau_offset_ns"
        if let Some((gate_id, l_eff_um, tau_offset_ns)) = parse_cal_set(payload) {
            calibration::set(gate_id, l_eff_um, tau_offset_ns).await;
            // ACK: publish 当前校准到 cal/state
            publish_cal_state(mqtt, gate_id).await;
        }
    } else if topic.ends_with("cal/get") {
        // payload: "0" / "1" / "*"
        let gates: &[usize] = match payload.trim() {
            "0" => &[0],
            "1" => &[1],
            "*" => &[0, 1],
            _ => {
                esp_println::println!("[mqtt] invalid cal/get payload: {}", payload);
                return;
            }
        };
        for &gid in gates {
            publish_cal_state(mqtt, gid).await;
        }
    }
}

/// 解析 cal/set payload："gate_id,l_eff_um,tau_offset_ns"
fn parse_cal_set(payload: &str) -> Option<(usize, i32, i32)> {
    let mut parts = payload.trim().split(',');
    let gate_id: usize = parts.next()?.parse().ok()?;
    let l_eff_um: i32 = parts.next()?.parse().ok()?;
    let tau_offset_ns: i32 = parts.next()?.parse().ok()?;
    Some((gate_id, l_eff_um, tau_offset_ns))
}

/// 发布校准状态到 `cal/state` topic
async fn publish_cal_state<IO>(mqtt: &mut Session<'_, IO>, gate_id: usize)
where
    IO: minimq::Io,
{
    let (l_eff_um, tau_offset_ns) = calibration::get(gate_id).await;

    let mut payload = HString::<64>::new();
    if write!(&mut payload, "{},{},{}", gate_id, l_eff_um, tau_offset_ns).is_err() {
        esp_println::println!("[mqtt] cal/state payload truncated");
    }

    let state_topic = topic("cal/state");
    if let Err(e) = mqtt
        .publish(
            Publication::new(state_topic.as_str(), payload.as_str())
                .qos(QoS::AtMostOnce),
        )
        .await
    {
        esp_println::println!("[mqtt] cal/state publish error: {:?}", e);
    } else {
        esp_println::println!(
            "[mqtt] cal/state: gate{} L={}um tau={}ns",
            gate_id,
            l_eff_um,
            tau_offset_ns,
        );
    }
}

// ── Topic 构造 ─────────────────────────────────────────────────────────

/// 拼接完整 topic：`homeassistant/sensor/lightgate-{nonce}/{suffix}`
pub fn topic(suffix: &str) -> HString<64> {
    let mut t = HString::new();
    if t.push_str("homeassistant/sensor/lightgate-").is_err()
        || t.push_str(DEVICE_NONCE).is_err()
        || t.push('/').is_err()
        || t.push_str(suffix).is_err()
    {
        esp_println::println!("[mqtt] topic truncated: suffix={}", suffix);
    }
    t
}

// ── 数值格式化 ──────────────────────────────────────────────────────────

/// 格式化温度或湿度（x10 整数 → "xx.x" 字符串）
pub fn fmt_x10(val: i32) -> HString<32> {
    let abs = val.unsigned_abs();
    let int = abs / 10;
    let dec = abs % 10;
    let mut s = HString::new();
    if val < 0 {
        s.push('-').ok();
    }
    write_int(&mut s, int);
    s.push('.').ok();
    s.push(char::from(b'0' + dec as u8)).ok();
    s
}

/// 格式化速度（mm/s → "x.xx" m/s）
pub fn fmt_speed(mm_s: u32) -> HString<32> {
    let mut m_s = mm_s / 1000;
    let mut cm = (mm_s % 1000 + 5) / 10;
    if cm >= 100 {
        cm = 0;
        m_s += 1;
    }
    let mut s = HString::new();
    write_int(&mut s, m_s);
    s.push('.').ok();
    s.push(char::from(b'0' + (cm / 10) as u8)).ok();
    s.push(char::from(b'0' + (cm % 10) as u8)).ok();
    s
}

/// 格式化遮光时长（μs → "xxx.xxx" ms）
pub fn fmt_dt(dt_us: u32) -> HString<32> {
    let ms = dt_us / 1000;
    let frac = dt_us % 1000;
    let mut s = HString::new();
    write_int(&mut s, ms);
    s.push('.').ok();
    let hundreds = frac / 100;
    let tens = (frac / 10) % 10;
    let ones = frac % 10;
    s.push(char::from(b'0' + hundreds as u8)).ok();
    s.push(char::from(b'0' + tens as u8)).ok();
    s.push(char::from(b'0' + ones as u8)).ok();
    s
}

/// 组合格式化：speed_m_s 和 dt_us → "speed,dt" 单条 MQTT payload
pub fn format_speed_dt(speed_mm_s: u32, dt_us: u32) -> HString<32> {
    let mut s = HString::new();
    s.push_str(fmt_speed(speed_mm_s).as_str()).ok();
    s.push_str(",").ok();
    s.push_str(fmt_dt(dt_us).as_str()).ok();
    s
}

fn write_int(s: &mut HString<32>, mut n: u32) {
    if n == 0 {
        s.push('0').ok();
        return;
    }
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    s.push_str(core::str::from_utf8(&buf[i..]).unwrap()).ok();
}
