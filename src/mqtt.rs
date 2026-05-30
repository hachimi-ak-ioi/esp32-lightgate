//! WiFi + MQTT 发布客户端（基于 minimq）

extern crate alloc;

use alloc::string::String;

use core::str::FromStr;
use core::sync::atomic::{AtomicI16, AtomicU16, AtomicU32, Ordering};

use embassy_net::dns::{DnsQueryType, DnsSocket};
use embassy_net::tcp::TcpSocket;
use embassy_net::{Runner, Stack, StackResources};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::{Channel, TryReceiveError};
use embassy_time::{Duration, Timer};
use esp_radio::wifi::scan::ScanConfig;
use esp_radio::wifi::sta::StationConfig;
use esp_radio::wifi::{AuthenticationMethod, Config as WifiConfig, Ssid, WifiController};
use minimq::{ConfigBuilder, Publication, QoS, Session};
use static_cell::StaticCell;

// ── 凭据 ───────────────────────────────────────────────────────────────
const DEVICE_NONCE: &str = "a3f1";
const WIFI_SSID: &str = "genshin";
const WIFI_PASS: &str = "1145141919810";
const BROKER_HOST: &str = "192.168.137.1";
const BROKER_PORT: u16 = 1883;

// ── 共享最新值 ─────────────────────────────────────────────────────────
pub static LAST_RH: AtomicU16 = AtomicU16::new(0);
pub static LAST_TEMP: AtomicI16 = AtomicI16::new(0);
pub static LAST_SPEED: AtomicU32 = AtomicU32::new(0);

// ── 测速完成信箱（主循环 → MQTT） ─────────────────────────────────
pub static SPEED_MAILBOX: Channel<CriticalSectionRawMutex, (), 4> = Channel::new();

// ── 网络栈初始化 ──────────────────────────────────────────────────────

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

#[embassy_executor::task]
pub async fn net_task(mut runner: Runner<'static, esp_radio::wifi::Interface<'static>>) -> ! {
    runner.run().await
}

// ── WiFi 连接 ──────────────────────────────────────────────────────────

fn wifi_connect(ctrl: &mut WifiController<'_>) {
    esp_println::println!("[mqtt] WiFi connecting...");
    let cfg = StationConfig::default()
        .with_ssid(Ssid::from(WIFI_SSID))
        .with_auth_method(AuthenticationMethod::Wpa2Personal)
        .with_password(String::from(WIFI_PASS));
    ctrl.set_config(&WifiConfig::Station(cfg)).unwrap();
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
                // 也打印原始字节（用于诊断中文 SSID 编码问题）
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

#[embassy_executor::task]
pub async fn mqtt_task(mut controller: WifiController<'static>, stack: Stack<'static>) {
    // ── 扫描附近 AP ──────────────────────────────────────────────
    wifi_scan(&mut controller).await;

    wifi_connect(&mut controller);

    // ── 触发连接（关联 AP，失败自动重试） ─────────────────────────
    esp_println::println!("[wifi] connecting to AP...");
    loop {
        match controller.connect_async().await {
            Ok(_) => {
                esp_println::println!("[wifi] connected to AP");
                break;
            }
            Err(e) => {
                esp_println::println!("[wifi] connect failed: {:?}, retry...", e);
                Timer::after(Duration::from_secs(3)).await;
                wifi_connect(&mut controller);
                continue;
            }
        }
    }

    // ── 等待 WiFi 链路层就绪 ──────────────────────────────────────
    esp_println::println!("[wifi] waiting for link...");
    loop {
        if stack.is_link_up() {
            esp_println::println!("[wifi] link up");
            break;
        }
        Timer::after(Duration::from_millis(200)).await;
    }

    // ── 等待 DHCP ────────────────────────────────────────────────
    esp_println::println!("[wifi] waiting for DHCP...");
    loop {
        if stack.config_v4().is_some() {
            break;
        }
        Timer::after(Duration::from_millis(200)).await;
    }

    let ip = stack.config_v4().unwrap().address.address();
    esp_println::println!("[wifi] ready, IP: {}", ip);

    let client_id = alloc::format!("lightgate-{}", DEVICE_NONCE);

    // ── 连接监控 + MQTT 循环 ──────────────────────────────────────
    loop {
        if !controller.is_connected() {
            esp_println::println!("[wifi] DISCONNECTED, reconnecting...");
            wifi_connect(&mut controller);
            loop {
                match controller.connect_async().await {
                    Ok(_) => {
                        esp_println::println!("[wifi] connected!");
                        break;
                    }
                    Err(e) => {
                        esp_println::println!("[wifi] reconnect failed: {:?}, retry...", e);
                        Timer::after(Duration::from_secs(3)).await;
                        wifi_connect(&mut controller);
                        continue;
                    }
                }
            }

            // 等链接 + DHCP 恢复
            loop {
                if stack.config_v4().is_some() && stack.is_link_up() {
                    break;
                }
                Timer::after(Duration::from_millis(200)).await;
            }

            let ip = stack.config_v4().unwrap().address.address();
            esp_println::println!("[wifi] reconnected, IP: {}", ip);
            Timer::after(Duration::from_secs(2)).await;
            continue;
        }

        if let Err(()) = mqtt_session(stack, &client_id).await {
            esp_println::println!("[mqtt] session ended, reconnecting in 8s...");
            // 等端口 TIME_WAIT 释放
            Timer::after(Duration::from_secs(8)).await;
        }
    }
}

async fn mqtt_session(stack: Stack<'_>, client_id: &str) -> Result<(), ()> {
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
                ()
            })?;
            let ip = addrs.first().copied().ok_or_else(|| {
                esp_println::println!("[mqtt] DNS returned empty results for {}", BROKER_HOST);
                ()
            })?;
            esp_println::println!("[mqtt] DNS: {} -> {}", BROKER_HOST, ip);
            ip
        };

    let mut socket = TcpSocket::new(stack, &mut sock_rx, &mut sock_tx);
    // 不设 read timeout — 让 minimq 自己的 keepalive 驱动超时
    if let Err(e) = socket.connect((broker_ip, BROKER_PORT)).await {
        esp_println::println!("[mqtt] TCP connect error: {:?}", e);
        socket.close();
        return Err(());
    }
    esp_println::println!("[mqtt] TCP connected");

    // ── minimq 会话 ────────────────────────────────────────────
    let mut mqtt_buf = [0u8; 1024];
    // RX=256B (只收 CONNACK/PINGRESP), TX=768B (CONNECT + PUBLISH)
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
    let mqtt_config = mqtt_config.keepalive_interval(20);
    let mut mqtt = Session::new(mqtt_config);

    if let Err(e) = mqtt.connect(socket).await {
        esp_println::println!("[mqtt] MQTT connect error: {:?}", e);
        // socket 已被 move 进 mqtt，不需要手动 close
        Timer::after(Duration::from_secs(5)).await;
        return Err(());
    }
    esp_println::println!("[mqtt] MQTT connected");

    // ── 发布 + 轮询 ─────────────────────────────────────────────
    // 只通过信箱触发上报
    loop {
        // drive() 非阻塞推进会话（发 ping 维持 keepalive）
        if let Err(e) = mqtt.drive().await {
            esp_println::println!("[mqtt] session error: {:?}", e);
            return Err(());
        }

        // 测速信箱——主循环测完速会发通知，收到就立即上报
        match SPEED_MAILBOX.try_receive() {
            Ok(()) => {
                let speed = LAST_SPEED.load(Ordering::Relaxed);
                let payload = fmt_speed(speed);
                let t = topic("speed/state");
                if let Err(e) = mqtt
                    .publish(Publication::new(&t, payload.as_bytes()).qos(QoS::AtMostOnce))
                    .await
                {
                    esp_println::println!("[mqtt] publish speed error: {:?}", e);
                    return Err(());
                }
                esp_println::println!("[mqtt] speed published");
            }
            Err(TryReceiveError::Empty) => {}
        }

        // 每秒 tick，不繁忙时允许 scheduler 切换
        Timer::after(Duration::from_secs(1)).await;
    }
}

fn topic(suffix: &str) -> String {
    alloc::format!("homeassistant/sensor/lightgate-{}/{}", DEVICE_NONCE, suffix)
}

// ── 数值格式化 ──────────────────────────────────────────────────────────

fn fmt_speed(mm_s: u32) -> String {
    let m_s = mm_s / 1000;
    let cm = (mm_s % 1000 + 5) / 10;
    alloc::format!("{}.{:02}", m_s, cm)
}
