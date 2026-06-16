//! WiFi + MQTT 发布客户端（基于 minimq）
//!
//! Actor 模型——其他任务通过 `MQTT_MAILBOX` 队列向本模块发送发布请求。

extern crate alloc;

use alloc::string::String;

use core::fmt::Write;
use core::str::FromStr;
use core::sync::atomic::Ordering;

use embassy_net::dns::{DnsQueryType, DnsSocket};
use embassy_net::tcp::TcpSocket;
use embassy_net::{Runner, Stack, StackResources};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Timer, with_timeout};
use esp_radio::wifi::scan::ScanConfig;
use esp_radio::wifi::sta::StationConfig;
use esp_radio::wifi::{
    AuthenticationMethod, Config as WifiConfig, Ssid, WifiController,
};
use heapless::String as HString;
use minimq::{ConfigBuilder, Publication, Session, SubscriptionOptions, TopicFilter, Will};
pub use minimq::QoS;
use static_cell::StaticCell;

use crate::MQTT_ALIVE;
use crate::calibration;

use lightgate_protocol::{DEVICE_NONCE, TOPIC_PREFIX};

// ── 凭据 ───────────────────────────────────────────────────────────────
// 配置来源: cfg.toml (由 build.rs 在编译时通过环境变量注入)。
// 生产部署考虑:
//   - MQTT 端口 8883 + TLS
//   - MQTT 用户名/密码认证
//   - Broker ACL 限制 cmd/# 的发布权限
// 单元测试使用固定值, 不依赖 cfg.toml。
cfg_if::cfg_if! {
    if #[cfg(test)] {
        const WIFI_SSID: &str = "genshin";
        const WIFI_PASS: &str = "1145141919810";
        const BROKER_HOST: &str = "192.168.137.1";
        const BROKER_PORT: u16 = 1883;
    } else {
        const WIFI_SSID: &str = match option_env!("LIGHTGATE_WIFI_SSID") {
            Some(v) => v,
            None => "genshin",
        };
        const WIFI_PASS: &str = match option_env!("LIGHTGATE_WIFI_PASS") {
            Some(v) => v,
            None => "1145141919810",
        };
        const BROKER_HOST: &str = match option_env!("LIGHTGATE_BROKER_HOST") {
            Some(v) => v,
            None => "192.168.137.1",
        };
        const BROKER_PORT: u16 = {
            // 编译时解析端口号, Rust 1.88 支持 const 算术和索引。
            match option_env!("LIGHTGATE_BROKER_PORT") {
                Some(s) => {
                    let bytes = s.as_bytes();
                    let mut n: u16 = 0;
                    let mut i = 0;
                    while i < bytes.len() && bytes[i] >= b'0' && bytes[i] <= b'9' {
                        n = n * 10 + (bytes[i] - b'0') as u16;
                        i += 1;
                    }
                    if i == bytes.len() && i > 0 { n } else { 1883 }
                }
                None => 1883,
            }
        };
    }
}

// ── 发布消息类型 ─────────────────────────────────────────────────────
/// MQTT actor 的发布请求。
/// 发送方自行构造完整的 topic 和 payload（通过 `topic()` + 格式化函数）。
pub struct MqttPublish {
    pub topic: HString<64>,
    pub payload: HString<32>,
    pub qos: QoS,
    pub retain: bool,
}

/// MQTT actor 信箱。
/// 容量 32，给 gate 数据（每次通过 2 条 QoS 2）和 DHT22 数据（2 条）提供足够突发缓冲。
/// 满了会丢弃新消息（所有发送方均使用 try_send）。
pub static MQTT_MAILBOX: Channel<CriticalSectionRawMutex, MqttPublish, 32> = Channel::new();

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
    // 最大 Wi-Fi 发射功率（84 × 0.25 dBm = 21 dBm），提供最佳通信可靠性
    let _ = ctrl.set_max_tx_power(84);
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

/// 尝试关联 AP（含自动重试和指数退避）。
///
/// `retry_count` 跟踪连续失败次数，用于计算退避延迟：
///   delay = min(3 * 2^retry_count, 60) 秒
/// 成功后将 `retry_count` 归零。
async fn wifi_connect_and_wait(ctrl: &mut WifiController<'_>, retry_count: &mut u32) {
    wifi_connect(ctrl);
    loop {
        crate::MQTT_ALIVE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        match ctrl.connect_async().await {
            Ok(_) => {
                *retry_count = 0;
                esp_println::println!("[wifi] connected");
                return;
            }
            Err(e) => {
                let delay_s = if *retry_count <= 4 {
                    3u64 << *retry_count // 3, 6, 12, 24, 48
                } else {
                    60
                };
                *retry_count = retry_count.saturating_add(1);
                esp_println::println!(
                    "[wifi] connect failed: {:?}, retry #{}, waiting {}s...",
                    e,
                    retry_count,
                    delay_s,
                );
                // 将长退避睡眠拆分为 1 秒段，每段都 bump 心跳，
                // 防止 watchdog 因 MQTT actor 长时间无响应而复位。
                for _ in 0..delay_s {
                    crate::MQTT_ALIVE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    Timer::after(Duration::from_secs(1)).await;
                }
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
    let mut wifi_retry = 0u32;
    wifi_connect_and_wait(&mut controller, &mut wifi_retry).await;
    wait_for_network(&stack).await;

    let ip = stack.config_v4().unwrap().address.address();
    esp_println::println!("[wifi] ready, IP: {}", ip);

    // 稳态同样保持最大发射功率，确保 MQTT 发布不丢包
    let _ = controller.set_max_tx_power(84); // 最大 21 dBm

    let client_id = alloc::format!("lightgate-{}", DEVICE_NONCE);

    // ── 连接监控 + MQTT 循环 ──────────────────────────────────────
    loop {
        MQTT_ALIVE.fetch_add(1, Ordering::Relaxed);

        if !controller.is_connected() {
            esp_println::println!("[wifi] DISCONNECTED, reconnecting...");
            wifi_connect_and_wait(&mut controller, &mut wifi_retry).await;
            wait_for_network(&stack).await;

            let ip = stack.config_v4().unwrap().address.address();
            esp_println::println!("[wifi] reconnected, IP: {}", ip);
            Timer::after(Duration::from_secs(2)).await;
            continue;
        }

        if let Err(()) = mqtt_actor(stack, &client_id).await {
            esp_println::println!("[mqtt] actor ended, reconnecting in 3s...");
            for _ in 0..3u64 {
                MQTT_ALIVE.fetch_add(1, Ordering::Relaxed);
                Timer::after(Duration::from_secs(1)).await;
            }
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

    // ── Will 消息：broker 在设备异常断开时发布 retain 的 "offline" ──
    let status_topic = topic("status");
    let will = match Will::new(status_topic.as_str(), &b"offline"[..], &[]) {
        Ok(w) => w.qos(QoS::AtMostOnce).retained(),
        Err(e) => {
            esp_println::println!("[mqtt] will construction error: {:?}", e);
            socket.close();
            return Err(());
        }
    };
    let mqtt_config = match mqtt_config.will(will) {
        Ok(c) => c,
        Err(e) => {
            esp_println::println!("[mqtt] will config error: {:?}", e);
            socket.close();
            return Err(());
        }
    };

    let mut mqtt = Session::new(mqtt_config);

    if let Err(e) = mqtt.connect(socket).await {
        esp_println::println!("[mqtt] MQTT connect error: {:?}", e);
        Timer::after(Duration::from_secs(5)).await;
        return Err(());
    }
    esp_println::println!("[mqtt] MQTT connected");

    // ── 发布 online 状态（retain，broker 会在设备掉线后发布 will "offline"） ──
    if let Err(e) = mqtt
        .publish(
            Publication::new(status_topic.as_str(), &b"online"[..])
                .qos(QoS::AtMostOnce)
                .retain(),
        )
        .await
    {
        esp_println::println!("[mqtt] online status publish error: {:?}", e);
    }

    // ── 订阅校准命令（cal/set 使用 QoS 1 保证投递，cal/get 允许丢失） ──
    let cal_set_topic = topic("cmd/cal/set");
    let cal_get_topic = topic("cmd/cal/get");
    let set_filter = TopicFilter::new(cal_set_topic.as_str())
        .options(SubscriptionOptions::default().maximum_qos(QoS::AtLeastOnce));
    let get_filter = TopicFilter::new(cal_get_topic.as_str());
    if let Err(e) = mqtt.subscribe(&[set_filter, get_filter], &[]).await {
        esp_println::println!("[mqtt] subscribe cmd error: {:?}", e);
        return Err(());
    }
    esp_println::println!(
        "[mqtt] subscribed to {} and {}",
        cal_set_topic.as_str(),
        cal_get_topic.as_str()
    );

    // ── Actor 循环 ─────────────────────────────────────────────
    // 设计目标：最低延迟（优先于最低 CPU 占用）。
    //
    // 常见方案的问题：
    //   poll(200ms) → receive(100ms) → ... 最坏 300ms 周期
    //   这导致 cal/get 一问一答的往返延迟可达 ~500ms，感官上"很慢"。
    //
    // 改用快速迭代：短 poll + 非阻塞 try_receive，单次循环 ≈ 50ms。
    //   inbound 延迟 ≤ 50ms，outbound 延迟 ≈ 0（几乎立即发送）。
    //   keepalive 由 poll() 内部维护（每 50ms 调用一次），10s 间隔绰绰有余。
    loop {
        MQTT_ALIVE.fetch_add(1, Ordering::Relaxed);

        // ── 收 inbound（校准命令） ──────────────────────────────
        // poll() 驱动 TCP keepalive + 收订阅消息。
        // 50ms 超时：如果网络无消息，快速回到 loop 继续处理 outbound。
        if let Ok(Ok(Some(msg))) = with_timeout(Duration::from_millis(50), mqtt.poll()).await {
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
            handle_inbound_publish(&mut mqtt, &t, &p).await;
        }

        // ── 发 outbound（传感器事件） ────────────────────────────
        // 非阻塞 drain：信箱中所有累积消息一次发完。
        while let Ok(msg) = MQTT_MAILBOX.try_receive() {
            let mut pub_ = Publication::new(msg.topic.as_str(), msg.payload.as_bytes())
                .qos(msg.qos);
            if msg.retain {
                pub_ = pub_.retain();
            }
            if let Err(e) = mqtt.publish(pub_).await {
                esp_println::println!("[mqtt] publish error: {:?}", e);
                return Err(());
            }
            esp_println::println!("[mqtt] published: {}", msg.topic);
        }

        // poll() 超时或返回 None → 本轮无 inbound，继续下一轮
    }
}

// ── 校准命令处理 ─────────────────────────────────────────────────────────

/// 处理来自 broker 的 MQTT 命令（校准设置/查询）
async fn handle_inbound_publish<IO>(mqtt: &mut Session<'_, IO>, topic: &str, payload: &str)
where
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
        .publish(Publication::new(state_topic.as_str(), payload.as_str()).qos(QoS::AtLeastOnce))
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

/// 拼接完整 topic：`{TOPIC_PREFIX}-{DEVICE_NONCE}/{suffix}`
pub fn topic(suffix: &str) -> HString<64> {
    let mut t = HString::new();
    if t.push_str(TOPIC_PREFIX).is_err()
        || t.push('-').is_err()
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

/// 组合格式化：speed_m_s 和 dt_us → "speed,dt_us" 单条 MQTT payload
pub fn format_speed_dt(speed_mm_s: u32, dt_us: u32) -> HString<32> {
    let mut s = HString::new();
    s.push_str(fmt_speed(speed_mm_s).as_str()).ok();
    s.push_str(",").ok();
    write_int(&mut s, dt_us);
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

#[cfg(test)]
mod tests {
    use super::*;
    use core::str::FromStr;

    // ─── Helpers ──────────────────────────────────────────────────

    fn topic_str(suffix: &str) -> String {
        // `topic()` returns HString<64>; allocate a String for assertions.
        topic(suffix).as_str().into()
    }

    fn h64(s: &str) -> HString<64> {
        HString::from_str(s).unwrap()
    }

    fn h32(s: &str) -> HString<32> {
        HString::from_str(s).unwrap()
    }

    // ─── Topic string construction ────────────────────────────────

    #[test]
    fn topic_has_correct_prefix() {
        let t = topic_str("test/suffix");
        assert!(t.starts_with("homeassistant/sensor/lightgate-"));
        assert!(t.ends_with("/test/suffix"));
    }

    #[test]
    fn topic_includes_device_nonce() {
        let t = topic_str("foo");
        assert!(t.contains("lightgate-a3f1"));
    }

    #[test]
    fn topic_with_empty_suffix() {
        let t = topic_str("");
        assert!(t.ends_with("/"), "expected trailing slash, got: {t:?}");
    }

    #[test]
    fn topic_cal_state() {
        let t = topic_str("cal/state");
        assert!(t.ends_with("/cal/state"));
    }

    #[test]
    fn topic_cmd_cal_set() {
        let t = topic_str("cmd/cal/set");
        assert!(t.ends_with("/cmd/cal/set"));
    }

    #[test]
    fn topic_fits_in_64_bytes() {
        // Longest plausible suffix
        let t = topic("gate0/speed/state");
        assert!(t.len() <= 64, "topic length {} exceeds 64", t.len());
    }

    // ─── Speed event message serialization ────────────────────────

    #[test]
    fn fmt_speed_zero() {
        assert_eq!(fmt_speed(0).as_str(), "0.00");
    }

    #[test]
    fn fmt_speed_typical() {
        // 1234 mm/s -> 1.23 m/s  (234 + 5 = 239, /10 = 23)
        assert_eq!(fmt_speed(1234).as_str(), "1.23");
    }

    #[test]
    fn fmt_speed_rounds_up_at_999_mm_s() {
        // 1999 mm/s: m_s=1, cm=(999+5)/10=100 -> wraps: cm=0, m_s=2
        assert_eq!(fmt_speed(1999).as_str(), "2.00");
    }

    #[test]
    fn fmt_speed_exact_one_mps() {
        assert_eq!(fmt_speed(1000).as_str(), "1.00");
    }

    #[test]
    fn fmt_speed_five_mps() {
        assert_eq!(fmt_speed(5000).as_str(), "5.00");
    }

    #[test]
    fn fmt_speed_small() {
        assert_eq!(fmt_speed(5).as_str(), "0.00");
    }

    #[test]
    fn fmt_speed_fifty_mm_s() {
        assert_eq!(fmt_speed(50).as_str(), "0.05");
    }

    #[test]
    fn fmt_speed_large() {
        assert_eq!(fmt_speed(9999).as_str(), "10.00");
    }

    // ─── DT (遮光时长) message serialization ──────────────────────

    #[test]
    fn fmt_dt_zero() {
        assert_eq!(fmt_dt(0).as_str(), "0.000");
    }

    #[test]
    fn fmt_dt_typical() {
        // 1234 us -> 1.234 ms
        assert_eq!(fmt_dt(1234).as_str(), "1.234");
    }

    #[test]
    fn fmt_dt_exact_one_ms() {
        assert_eq!(fmt_dt(1000).as_str(), "1.000");
    }

    #[test]
    fn fmt_dt_five_ms() {
        assert_eq!(fmt_dt(5000).as_str(), "5.000");
    }

    #[test]
    fn fmt_dt_sub_one_ms() {
        assert_eq!(fmt_dt(5).as_str(), "0.005");
    }

    #[test]
    fn fmt_dt_large() {
        // 12345 us -> 12.345 ms
        assert_eq!(fmt_dt(12345).as_str(), "12.345");
    }

    // ─── Environment (temperature / humidity) serialization ───────

    #[test]
    fn fmt_x10_positive() {
        // 255 -> "25.5"
        assert_eq!(fmt_x10(255).as_str(), "25.5");
    }

    #[test]
    fn fmt_x10_negative() {
        // -55 -> "-5.5"
        assert_eq!(fmt_x10(-55).as_str(), "-5.5");
    }

    #[test]
    fn fmt_x10_zero() {
        assert_eq!(fmt_x10(0).as_str(), "0.0");
    }

    #[test]
    fn fmt_x10_integer() {
        assert_eq!(fmt_x10(300).as_str(), "30.0");
        assert_eq!(fmt_x10(-100).as_str(), "-10.0");
    }

    #[test]
    fn fmt_x10_fractional() {
        assert_eq!(fmt_x10(231).as_str(), "23.1");
        assert_eq!(fmt_x10(239).as_str(), "23.9");
    }

    #[test]
    fn fmt_x10_negative_fractional() {
        assert_eq!(fmt_x10(-231).as_str(), "-23.1");
    }

    // ─── Combined format_speed_dt ──────────────────────────────────

    #[test]
    fn format_speed_dt_typical() {
        assert_eq!(format_speed_dt(1234, 5678).as_str(), "1.23,5678");
    }

    #[test]
    fn format_speed_dt_zero() {
        assert_eq!(format_speed_dt(0, 0).as_str(), "0.00,0");
    }

    #[test]
    fn format_speed_dt_round_numbers() {
        assert_eq!(format_speed_dt(1000, 1000).as_str(), "1.00,1000");
    }

    // ─── Calibration ACK message formatting ───────────────────────
    // ACK payload format: "{gate_id},{l_eff_um},{tau_offset_ns}"
    // Mirrors the format produced by publish_cal_state().

    fn format_cal_ack(gate_id: usize, l_eff_um: i32, tau_offset_ns: i32) -> HString<64> {
        let mut payload = HString::<64>::new();
        core::fmt::write(
            &mut payload,
            format_args!("{},{},{}", gate_id, l_eff_um, tau_offset_ns),
        )
        .ok();
        payload
    }

    #[test]
    fn cal_ack_default() {
        let ack = format_cal_ack(0, 10000, 0);
        assert_eq!(ack.as_str(), "0,10000,0");
    }

    #[test]
    fn cal_ack_gate1() {
        let ack = format_cal_ack(1, 15000, -500);
        assert_eq!(ack.as_str(), "1,15000,-500");
    }

    #[test]
    fn cal_ack_with_large_values() {
        let ack = format_cal_ack(0, 99999, 999999);
        assert_eq!(ack.as_str(), "0,99999,999999");
    }

    #[test]
    fn cal_ack_with_negative_tau() {
        let ack = format_cal_ack(0, 10000, -123);
        assert_eq!(ack.as_str(), "0,10000,-123");
    }

    // ─── Calibration command parsing (CSV format) ─────────────────

    #[test]
    fn parse_cal_set_valid() {
        let result = parse_cal_set("0,10000,500").unwrap();
        assert_eq!(result, (0, 10000, 500));
    }

    #[test]
    fn parse_cal_set_gate1() {
        let result = parse_cal_set("1,20000,-100").unwrap();
        assert_eq!(result, (1, 20000, -100));
    }

    #[test]
    fn parse_cal_set_with_spaces() {
        let result = parse_cal_set(" 0 , 15000 , 0 ").unwrap();
        assert_eq!(result, (0, 15000, 0));
    }

    #[test]
    fn parse_cal_set_not_enough_fields() {
        assert!(parse_cal_set("0,10000").is_none());
        assert!(parse_cal_set("0").is_none());
    }

    #[test]
    fn parse_cal_set_non_numeric() {
        assert!(parse_cal_set("abc,10000,0").is_none());
        assert!(parse_cal_set("0,abc,0").is_none());
        assert!(parse_cal_set("0,10000,abc").is_none());
    }

    #[test]
    fn parse_cal_set_empty_string() {
        assert!(parse_cal_set("").is_none());
    }

    #[test]
    fn parse_cal_set_extra_fields_ignored() {
        // Extra fields after the third are ignored by split
        let result = parse_cal_set("0,10000,0,extra").unwrap();
        assert_eq!(result, (0, 10000, 0));
    }

    #[test]
    fn parse_cal_set_negative_values() {
        let result = parse_cal_set("0,-5000,-999").unwrap();
        assert_eq!(result, (0, -5000, -999));
    }

    // ─── Publish queue operations ─────────────────────────────────

    #[test]
    fn queue_starts_empty() {
        // Drain any residual messages from other tests
        while MQTT_MAILBOX.try_receive().is_ok() {}
        assert!(MQTT_MAILBOX.is_empty());
        assert_eq!(MQTT_MAILBOX.len(), 0);
        assert!(!MQTT_MAILBOX.is_full());
    }

    #[test]
    fn queue_push_and_pop_single() {
        while MQTT_MAILBOX.try_receive().is_ok() {}

        let msg = MqttPublish {
            topic: h64("test/topic"),
            payload: h32("hello"),
         qos: QoS::AtMostOnce,
         retain: false, };
        assert!(MQTT_MAILBOX.try_send(msg).is_ok());
        assert_eq!(MQTT_MAILBOX.len(), 1);
        assert!(!MQTT_MAILBOX.is_empty());

        let popped = MQTT_MAILBOX.try_receive().unwrap();
        assert_eq!(popped.topic.as_str(), "test/topic");
        assert_eq!(popped.payload.as_str(), "hello");
        assert!(MQTT_MAILBOX.is_empty());
    }

    #[test]
    fn queue_fifo_order() {
        while MQTT_MAILBOX.try_receive().is_ok() {}

        MQTT_MAILBOX
            .try_send(MqttPublish {
                topic: h64("first"),
                payload: h32("1"),
             qos: QoS::AtMostOnce,
             retain: false, })
            .ok();
        MQTT_MAILBOX
            .try_send(MqttPublish {
                topic: h64("second"),
                payload: h32("2"),
             qos: QoS::AtMostOnce,
             retain: false, })
            .ok();

        assert_eq!(MQTT_MAILBOX.try_receive().unwrap().topic.as_str(), "first");
        assert_eq!(MQTT_MAILBOX.try_receive().unwrap().topic.as_str(), "second");
        assert!(MQTT_MAILBOX.is_empty());
    }

    #[test]
    fn queue_empty_receive_fails() {
        while MQTT_MAILBOX.try_receive().is_ok() {}
        assert!(MQTT_MAILBOX.try_receive().is_err());
    }

    // ─── Queue full behavior ──────────────────────────────────────

    #[test]
    fn queue_rejects_when_full() {
        while MQTT_MAILBOX.try_receive().is_ok() {}

        // Fill to capacity (8)
        for i in 0..8 {
            let msg = MqttPublish {
                topic: h64(&format!("topic/{i}")),
                payload: h32("p"),
             qos: QoS::AtMostOnce,
             retain: false, };
            assert!(
                MQTT_MAILBOX.try_send(msg).is_ok(),
                "try_send failed at index {i}"
            );
        }
        assert!(MQTT_MAILBOX.is_full());
        assert_eq!(MQTT_MAILBOX.len(), 8);

        // Next send should fail
        let overflow = MqttPublish {
            topic: h64("overflow"),
            payload: h32("x"),
         qos: QoS::AtMostOnce,
         retain: false, };
        assert!(MQTT_MAILBOX.try_send(overflow).is_err());
        assert!(MQTT_MAILBOX.is_full());
    }

    #[test]
    fn queue_full_then_drain_allows_push() {
        while MQTT_MAILBOX.try_receive().is_ok() {}

        // Fill
        for _ in 0..8 {
            let msg = MqttPublish {
                topic: h64("t"),
                payload: h32("p"),
             qos: QoS::AtMostOnce,
             retain: false, };
            let _ = MQTT_MAILBOX.try_send(msg);
        }
        assert!(MQTT_MAILBOX.is_full());

        // Drain one
        let _ = MQTT_MAILBOX.try_receive();
        assert_eq!(MQTT_MAILBOX.len(), 7);
        assert!(!MQTT_MAILBOX.is_full());

        // Can push again
        let msg = MqttPublish {
            topic: h64("recovered"),
            payload: h32("ok"),
         qos: QoS::AtMostOnce,
         retain: false, };
        assert!(MQTT_MAILBOX.try_send(msg).is_ok());
        assert_eq!(MQTT_MAILBOX.len(), 8);
    }

    // ─── WiFi credential storage parsing ─────────────────────────

    #[test]
    fn wifi_ssid_non_empty() {
        assert!(!WIFI_SSID.is_empty());
        assert!(
            WIFI_SSID.len() <= 32,
            "SSID exceeds 32-char IEEE 802.11 limit"
        );
    }

    #[test]
    fn wifi_password_non_empty() {
        assert!(!WIFI_PASS.is_empty());
    }

    #[test]
    fn broker_host_valid_ipv4() {
        assert!(!BROKER_HOST.is_empty());
        let octets: Vec<&str> = BROKER_HOST.split('.').collect();
        assert_eq!(octets.len(), 4, "expected 4 octets, got: {BROKER_HOST}");
        for octet in &octets {
            let val: u8 = octet.parse().expect("invalid IP octet");
            assert!(val <= 255);
        }
    }

    #[test]
    fn broker_port_in_range() {
        assert!(BROKER_PORT > 0, "port must be > 0");
        assert!(BROKER_PORT <= 65535, "port must be <= 65535");
    }

    #[test]
    fn device_nonce_is_hex_string() {
        assert!(!DEVICE_NONCE.is_empty());
        for ch in DEVICE_NONCE.chars() {
            assert!(ch.is_ascii_hexdigit(), "non-hex char in nonce: {ch}");
        }
    }

    /// Helper: parse "ssid,password" credential format.
    fn parse_wifi_creds(input: &str) -> Option<(&str, &str)> {
        let mut parts = input.trim().splitn(2, ',');
        let ssid = parts.next()?.trim();
        let password = parts.next()?.trim();
        if ssid.is_empty() {
            return None;
        }
        Some((ssid, password))
    }

    #[test]
    fn parse_wifi_creds_valid() {
        let (ssid, pass) = parse_wifi_creds("mywifi,mypassword").unwrap();
        assert_eq!(ssid, "mywifi");
        assert_eq!(pass, "mypassword");
    }

    #[test]
    fn parse_wifi_creds_no_comma() {
        assert!(parse_wifi_creds("mywifi").is_none());
    }

    #[test]
    fn parse_wifi_creds_empty_ssid() {
        assert!(parse_wifi_creds(",password").is_none());
    }

    #[test]
    fn parse_wifi_creds_trims_whitespace() {
        let (ssid, pass) = parse_wifi_creds("  ssid  ,  pass  ").unwrap();
        assert_eq!(ssid, "ssid");
        assert_eq!(pass, "pass");
    }

    #[test]
    fn parse_wifi_creds_extra_commas() {
        // splitn(2, ',') means only the first comma is the separator
        let (ssid, pass) = parse_wifi_creds("ssid,pass,with,commas").unwrap();
        assert_eq!(ssid, "ssid");
        assert_eq!(pass, "pass,with,commas");
    }

    // ─── MqttPublish struct construction ──────────────────────────

    #[test]
    fn mqtt_publish_construct() {
        let msg = MqttPublish {
            topic: h64("homeassistant/sensor/lightgate-a3f1/speed/state"),
            payload: h32("1.23,5.678"),
            qos: QoS::AtMostOnce,
            retain: false,
        };
        assert_eq!(
            msg.topic.as_str(),
            "homeassistant/sensor/lightgate-a3f1/speed/state"
        );
        assert_eq!(msg.payload.as_str(), "1.23,5.678");
    }

    #[test]
    fn mqtt_publish_max_topic_length() {
        // 64-byte topic should fit
        let long_topic = "homeassistant/sensor/lightgate-a3f1/cal/state";
        assert!(long_topic.len() <= 64);
        let msg = MqttPublish {
            topic: h64(long_topic),
            payload: h32("0,10000,0"),
            qos: QoS::AtMostOnce,
            retain: false,
        };
        assert_eq!(msg.topic.as_str(), long_topic);
    }

    // ─── write_int helper ─────────────────────────────────────────

    #[test]
    fn write_int_zero() {
        let mut s = HString::<32>::new();
        write_int(&mut s, 0);
        assert_eq!(s.as_str(), "0");
    }

    #[test]
    fn write_int_single_digit() {
        let mut s = HString::<32>::new();
        write_int(&mut s, 5);
        assert_eq!(s.as_str(), "5");
    }

    #[test]
    fn write_int_multi_digit() {
        let mut s = HString::<32>::new();
        write_int(&mut s, 12345);
        assert_eq!(s.as_str(), "12345");
    }

    #[test]
    fn write_int_max_u32() {
        let mut s = HString::<32>::new();
        write_int(&mut s, u32::MAX);
        assert_eq!(s.as_str(), "4294967295");
    }
}
