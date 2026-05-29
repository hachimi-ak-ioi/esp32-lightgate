#![no_std]
#![no_main]
#![deny(clippy::mem_forget)]
#![deny(clippy::large_stack_frames)]

use embassy_executor::Spawner;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Instant, Timer};
use lightgate::LightGate;

use esp_hal::gpio::{Input, InputConfig, Level, Pull};
use esp_hal::rmt::{Channel as RmtChannel, PulseCode, Rmt, Tx, TxChannelConfig, TxChannelCreator};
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
/// 被测物体有效光學长度 (mm)
///
/// 注意：遮光片的物理长度不等于光學长度。红外光束有宽度（~2-4mm），
/// 遮光片需切入/切出一定深度才能触发边沿。实际"光學长度"通常比
/// 物理长度大 0.5~1.5mm，需通过校准实验标定。
const OBJECT_LENGTH_MM: u32 = 10;

// ── WS2812 RMT 编码逻辑 ──────────────────────────────────────────────────
const T0H: u16 = 28;
const T0L: u16 = 64;
const T1H: u16 = 56;
const T1L: u16 = 48;

fn encode_ws2812(pulses: &mut [PulseCode], r: u8, g: u8, b: u8) {
    for (byte_idx, &byte) in [g, r, b].iter().enumerate() {
        for bit in 0..8 {
            let i = byte_idx * 8 + bit;
            let is_one = (byte >> (7 - bit)) & 1 == 1;
            pulses[i] = if is_one {
                PulseCode::new(Level::High, T1H, Level::Low, T1L)
            } else {
                PulseCode::new(Level::High, T0H, Level::Low, T0L)
            };
        }
    }
    pulses[24] = PulseCode::end_marker();
}

// ── 门事件队列 ───────────────────────────────────────────────────────────
static GATE_QUEUE: Channel<CriticalSectionRawMutex, (Instant, Instant), 4> = Channel::new();

// ── 光电门采样 & LED 控制任务 ────────────────────────────────────────────
#[embassy_executor::task]
async fn gate_task(
    mut gate: LightGate,
    mut led: RmtChannel<'static, Async, Tx>,
) {
    esp_println::println!("[task] Gate task started.");

    // 预制脉冲：绿(待测) 红(遮挡中) 蓝(本次结果)
    let mut p_idle = [PulseCode::new(Level::High, 1, Level::Low, 1); 25];
    let mut p_block = [PulseCode::new(Level::High, 1, Level::Low, 1); 25];
    let mut p_result = [PulseCode::new(Level::High, 1, Level::Low, 1); 25];
    encode_ws2812(&mut p_idle, 0, 20, 0);
    encode_ws2812(&mut p_block, 128, 0, 0);
    encode_ws2812(&mut p_result, 0, 0, 128);

    // 初始化为待测状态（绿灯）
    led.transmit(&p_idle).await.unwrap();

    loop {
        let t_enter = gate.wait_enter().await;
        led.transmit(&p_block).await.unwrap();

        let t_exit = gate.wait_exit().await;
        led.transmit(&p_result).await.unwrap();

        // 推入门事件到主循环
        GATE_QUEUE.send((t_enter, t_exit)).await;

        // 闪烁结果色，然后回到待测
        Timer::after(Duration::from_millis(200)).await;
        led.transmit(&p_idle).await.unwrap();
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

    // ── 初始化外设 ─────────────────────────────────────────────────────
    let sensor = Input::new(
        peripherals.GPIO7,
        InputConfig::default().with_pull(Pull::Up),
    );
    let rmt = Rmt::new(peripherals.RMT, Rate::from_mhz(80))
        .unwrap()
        .into_async();
    let tx_config = TxChannelConfig::default()
        .with_clk_divider(1)
        .with_idle_output(true)
        .with_idle_output_level(Level::Low);
    let channel = rmt
        .channel0
        .configure_tx(&tx_config)
        .unwrap()
        .with_pin(peripherals.GPIO8);

    // ── 启动光电门任务 ───────────────────────────────────────────────
    let sensor: Input<'static> = unsafe { core::mem::transmute(sensor) };
    let gate = LightGate::new(sensor);
    let channel: RmtChannel<'static, Async, Tx> = unsafe { core::mem::transmute(channel) };
    spawner.spawn(gate_task(gate, channel).unwrap());
    esp_println::println!(
        "[init] Gate task spawned. Ready. (L={}mm)",
        OBJECT_LENGTH_MM
    );

    // ── 主循环：处理门事件 → 计算速度 → 打印 ──────────────────────────
    loop {
        let (t_enter, t_exit) = GATE_QUEUE.receive().await;
        let dt_us = (t_exit - t_enter).as_micros();

        if dt_us == 0 {
            esp_println::println!("[main] Error: dt=0 (too fast?)");
            continue;
        }

        // v_mm/s = L_mm * 1_000_000 / dt_us
        let speed_mm_s = OBJECT_LENGTH_MM as u64 * 1_000_000 / dt_us;

        // 转 m/s（两位小数，四舍五入），避免浮点
        let m_s = speed_mm_s as u32 / 1000;
        let cm_s = (speed_mm_s as u32 % 1000 + 5) / 10;

        esp_println::println!("[main] dt={} us, speed={}.{:02} m/s", dt_us, m_s, cm_s);
    }
}
