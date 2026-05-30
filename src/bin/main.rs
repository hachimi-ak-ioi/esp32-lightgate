#![no_std]
#![no_main]
#![deny(clippy::mem_forget)]
#![deny(clippy::large_stack_frames)]

use embassy_executor::Spawner;
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Timer};
use lightgate::dht22::Dht22;
use lightgate::gate::*;
use lightgate::mqtt::{
    init_stack, net_task, mqtt_task, LAST_RH, LAST_SPEED, LAST_TEMP, SPEED_MAILBOX,
};
use lightgate::ws2812::colors::{BLUE, GREEN, RED};
use lightgate::ws2812::Ws2812;
use esp_radio::wifi::WifiController;

use esp_hal::gpio::{Flex, Input, InputConfig, Level, Pull};
use esp_hal::rmt::{Channel as RmtChannel, Rmt, Tx, TxChannelConfig, TxChannelCreator};
use esp_hal::time::Rate;
use esp_hal::timer::timg::TimerGroup;
use esp_hal::{Async, clock::CpuClock};

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    esp_println::println!("!!! PANIC: {info}");
    loop {}
}

extern crate alloc;
esp_bootloader_esp_idf::esp_app_desc!();

// ── 配置 ────────────────────────────────────────────────────────────────
const OBJECT_LENGTH_MM: u32 = 10;

// 门状态更新队列  gate_task → led_task
static STATE_QUEUE: StateQueue = Channel::new();
// 测速事件队列  gate_task → main
static SPEED_QUEUE: SpeedQueue = Channel::new();

// ── 光电门采样任务 ─────────────────────────────────────────────────────

#[embassy_executor::task]
async fn gate_task(gate_id: usize, gate: LightGate) {
    gate.run(gate_id, &STATE_QUEUE, &SPEED_QUEUE).await;
}

// ── LED 状态机任务 ─────────────────────────────────────────────────────
const MAX_GATES: usize = 2;

#[embassy_executor::task]
async fn led_task(mut ws: Ws2812) {
    esp_println::println!("[led] started.");

    let mut gate_states = [GateState::Idle; MAX_GATES];
    let mut last_color = None;

    ws.write(GREEN).await;

    loop {
        let (gid, state) = STATE_QUEUE.receive().await;
        gate_states[gid] = state;

        let color = if gate_states.iter().any(|s| *s == GateState::JustCompleted) {
            BLUE
        } else if gate_states.iter().any(|s| *s == GateState::Blocked) {
            RED
        } else {
            GREEN
        };

        if last_color != Some(color) {
            last_color = Some(color);
            ws.write(color).await;
        }
    }
}

// ── DHT22 温湿度采样任务 ────────────────────────────────────────────────

#[embassy_executor::task]
async fn dht22_task(mut sensor: Dht22) {
    esp_println::println!("[dht22] started.");
    Timer::after(Duration::from_secs(2)).await;

    loop {
        match sensor.read().await {
            Ok((rh, temp)) => {
                let t_abs = temp.unsigned_abs();
                let sign = if temp < 0 { '-' } else { ' ' };
                let sp = if sign == ' ' { "" } else { "-" };
                esp_println::println!(
                    "[dht22] RH={}.{}%  temp={}{}.{:02}°C",
                    rh / 10, rh % 10,
                    sp, t_abs / 10, t_abs % 10,
                );

                LAST_RH.store(rh, core::sync::atomic::Ordering::Relaxed);
                LAST_TEMP.store(temp, core::sync::atomic::Ordering::Relaxed);
            }
            Err(e) => esp_println::println!("[dht22] error: {:?}", e),
        }
        Timer::after(Duration::from_secs(3)).await;
    }
}

// ── 主程序 ─────────────────────────────────────────────────────────────
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    esp_println::println!("[init] Booting lightgate...");

    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 65536);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    let sw_interrupt =
        esp_hal::interrupt::software::SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timg0.timer0, sw_interrupt.software_interrupt0);
    esp_println::println!("[init] RTOS started");

    // ── WiFi + Network ───────────────────────────────────────────────
    let (wifi_ctrl, interfaces) = esp_radio::wifi::new(peripherals.WIFI, Default::default()).unwrap();
    let wifi_ctrl: WifiController<'static> = unsafe { core::mem::transmute(wifi_ctrl) };
    let interface: esp_radio::wifi::Interface<'static> = unsafe { core::mem::transmute(interfaces.station) };

    let (stack, runner) = init_stack(interface);
    spawner.spawn(net_task(runner).unwrap());
    spawner.spawn(mqtt_task(wifi_ctrl, stack).unwrap());
    esp_println::println!("[init] WiFi + MQTT tasks spawned");

    // ── 外设传感器 ─────────────────────────────────────────────────────
    let sensor = Input::new(peripherals.GPIO7, InputConfig::default().with_pull(Pull::Up));
    let rmt = Rmt::new(peripherals.RMT, Rate::from_mhz(80))
        .unwrap()
        .into_async();
    let tx_config = TxChannelConfig::default()
        .with_clk_divider(1)
        .with_idle_output(true)
        .with_idle_output_level(Level::Low);
    let led = rmt
        .channel0
        .configure_tx(&tx_config)
        .unwrap()
        .with_pin(peripherals.GPIO8);

    // ── DHT22 ─────────────────────────────────────────────────────────
    let flex = Flex::new(peripherals.GPIO18);
    let flex: Flex<'static> = unsafe { core::mem::transmute(flex) };
    let dht22 = Dht22::new(flex);

    // ── 启动传感器任务 ─────────────────────────────────────────────────
    let sensor: Input<'static> = unsafe { core::mem::transmute(sensor) };
    let gate = LightGate::new(sensor);
    let led: RmtChannel<'static, Async, Tx> = unsafe { core::mem::transmute(led) };
    let ws = Ws2812::new(led);

    spawner.spawn(gate_task(0, gate).unwrap());
    spawner.spawn(led_task(ws).unwrap());
    spawner.spawn(dht22_task(dht22).unwrap());
    esp_println::println!("[init] Sensor tasks spawned. (L={}mm)", OBJECT_LENGTH_MM);

    // ── 主循环：测速 ──────────────────────────────────────────────────
    loop {
        let (gate_id, t_enter, t_exit) = SPEED_QUEUE.receive().await;
        let dt_us = (t_exit - t_enter).as_micros();

        if dt_us == 0 {
            esp_println::println!("[main] Error: dt=0 (too fast?)");
            continue;
        }

        let speed_mm_s = OBJECT_LENGTH_MM as u64 * 1_000_000 / dt_us;
        LAST_SPEED.store(speed_mm_s as u32, core::sync::atomic::Ordering::Relaxed);

        // 通知 MQTT 任务立即上报（信箱满则丢弃，latest 值已被 atomic 记录）
        SPEED_MAILBOX.try_send(()).ok();

        let m_s = speed_mm_s as u32 / 1000;
        let cm_s = (speed_mm_s as u32 % 1000 + 5) / 10;

        esp_println::println!("[main  gate-{}] dt={} us, speed={}.{:02} m/s", gate_id, dt_us, m_s, cm_s);
    }
}
