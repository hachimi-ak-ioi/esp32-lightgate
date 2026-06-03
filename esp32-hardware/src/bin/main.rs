#![no_std]
#![no_main]
#![deny(clippy::mem_forget)]
#![deny(clippy::large_stack_frames)]

use embassy_executor::Spawner;
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Timer};
use esp_radio::wifi::WifiController;
use lightgate::calibration;
use lightgate::dht22::Dht22;
use lightgate::gate::{GateMode, GateState, LedCommand, LedMailbox, LightGate, SpeedQueue};
use lightgate::mqtt::{
    MQTT_MAILBOX, MqttPublish, fmt_dt, fmt_speed, fmt_x10, format_speed_dt, init_stack, mqtt_task,
    net_task, topic,
};
use lightgate::ws2812::Ws2812;
use lightgate::ws2812::colors::{BLUE, GREEN, OFF, RED};

use esp_hal::gpio::{Input, InputConfig, Level, Pull};
use esp_hal::handler;
use esp_hal::interrupt::{self, Priority};
use esp_hal::peripherals::Interrupt;
use esp_hal::rmt::{
    Channel as RmtChannel, Rmt, Rx, RxChannelConfig, RxChannelCreator, Tx, TxChannelConfig,
    TxChannelCreator,
};
use esp_hal::rtc_cntl::{Rtc, RwdtStage, RwdtStageAction};
use esp_hal::time::Rate;
// 别名解决与 embassy_time::Timer 的名称冲突；仅用于 trait 方法解析
// （HW 定时器 .load_value() 等方法需要此 trait 在作用域内）
use esp_hal::Async;
use esp_hal::timer::Timer as HalTimer;
use esp_hal::timer::systimer::{SystemTimer, Unit};
use esp_hal::timer::timg::{MwdtStage, TimerGroup};

use core::sync::atomic::{AtomicU32, Ordering};
use lightgate::{DHT22_ALIVE, GATE_ALIVE, MQTT_ALIVE};

// ── ISR 心跳跟踪 ────────────────────────────────────────────────
// 每个 task 每完成一轮主循环，AtomicU32 fetch_add(1)。
// ISR 比对该值与上次快照，未变化则 miss 计数 +1。
// 初始值 0 与 AtomicU32 默认值对齐，task 启动后至少 fetch_add 一次。
static LAST_GATE: AtomicU32 = AtomicU32::new(0);
static GATE_MISSED: AtomicU32 = AtomicU32::new(0);
static LAST_DHT22: AtomicU32 = AtomicU32::new(0);
static DHT22_MISSED: AtomicU32 = AtomicU32::new(0);
static LAST_MQTT: AtomicU32 = AtomicU32::new(0);
static MQTT_MISSED: AtomicU32 = AtomicU32::new(0);

// ── 每个 task 允许的最大连续 ticks 未更新（1 tick = 500ms） ────────
// GATE: 边沿最大等待 10s + 1s 余量 = 11s → 22 ticks
// DHT22: 循环约 3.5s + 1s 余量 = 4.5s → 9 ticks
// MQTT: 最坏情况重连回退 3s + 1s 余量 = 4s → 8 ticks
// SPEED/LED: 纯事件驱动，不参与 WDT 监控
const MAX_MISSED_GATE: u32 = 22;
const MAX_MISSED_DHT22: u32 = 9;
const MAX_MISSED_MQTT: u32 = 8;

// ESP32-C6 ROM 固化延时函数，精度 1 μs，与 CPU 频率解耦。
// 在 panic_handler（拿不到外设实例）等特殊上下文中也可安全调用。
unsafe extern "C" {
    fn ets_delay_us(us: u32);
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    esp_println::println!("!!! PANIC: {info}");
    esp_println::println!("!!! System will reset after {}ms...", PANIC_DELAY_US / 1000);

    // 使用 ROM 固化延时，JTAG 日志充分刷出后再复位
    // ets_delay_us 与 CPU 频率解耦，不管运行在 40/160/240 MHz 都精确延时
    // SAFETY: ets_delay_us 是 ROM 函数，无外设依赖，可在此上下文调用
    unsafe { ets_delay_us(PANIC_DELAY_US) };

    // 软复位——避免设备永挂等待人工断电
    esp_hal::system::software_reset()
}

// ── WDT Supervisor ISR ──────────────────────────────────────────

/// MWDT 写保护解除密钥（与 RWDT 共用）
const WDT_UNLOCK: u32 = 0x50D8_3AA1;

/// SYSTIMER Alarm0 周期性 ISR（500ms），检查各 task 心跳计数器并喂狗。
///
/// 每个 task 每完成一轮主循环，AtomicU32 fetch_add(1)。
/// ISR 比对该值与上次快照，判断 task 是否存活性：
///   - 值变了 → 重置 miss 计数器
///   - 没变   → miss +1
/// 所有 task 的 miss 都未超阈值 → 喂 MWDT + RWDT。
/// 任一 task miss 超阈值     → 不喂 → MWDT 倒计数到 0 → ResetSystem。
///
/// MWDT 超时设 25s 确保长周期 task 不误杀。
/// RWDT 超时设 40s，用独立 RTC 时钟兜底（MWDT ISR 本身挂了也管）。
#[handler(priority = Priority::Priority3)]
fn wdt_supervisor() {
    fn check_alive(
        counter: &AtomicU32,
        last: &AtomicU32,
        missed: &AtomicU32,
        max_missed: u32,
    ) -> bool {
        let cur = counter.load(Ordering::Relaxed);
        let prev = last.load(Ordering::Relaxed);
        if cur != prev {
            last.store(cur, Ordering::Relaxed);
            missed.store(0, Ordering::Relaxed);
            true
        } else {
            let m = missed.fetch_add(1, Ordering::Relaxed) + 1;
            m < max_missed
        }
    }

    let alive = check_alive(&GATE_ALIVE, &LAST_GATE, &GATE_MISSED, MAX_MISSED_GATE)
        & check_alive(&DHT22_ALIVE, &LAST_DHT22, &DHT22_MISSED, MAX_MISSED_DHT22)
        & check_alive(&MQTT_ALIVE, &LAST_MQTT, &MQTT_MISSED, MAX_MISSED_MQTT);

    if alive {
        use esp_hal::peripherals::{LP_WDT, TIMG0};

        // ── 喂 MWDT ──────────────────────────────────────────
        let timg = TIMG0::regs();
        timg.wdtwprotect()
            .write(|w| unsafe { w.wdt_wkey().bits(WDT_UNLOCK) });
        timg.wdtfeed().write(|w| unsafe { w.bits(1) });
        timg.wdtwprotect()
            .write(|w| unsafe { w.wdt_wkey().bits(0) });

        // ── 喂 RWDT ──────────────────────────────────────────
        let lp = LP_WDT::regs();
        lp.wdtwprotect().write(|w| unsafe { w.bits(WDT_UNLOCK) });
        lp.wdtfeed().write(|w| w.wdt_feed().set_bit());
        lp.wdtwprotect().write(|w| unsafe { w.bits(0) });
    }

    // ── 清除 SYSTIMER target0 中断 ───────────────────────
    esp_hal::peripherals::SYSTIMER::regs()
        .int_clr()
        .write(|w| w.target(0).clear_bit_by_one());
}

extern crate alloc;
esp_bootloader_esp_idf::esp_app_desc!();

// ── 配置 ────────────────────────────────────────────────────────────────
const HEAP_SIZE: usize = 65536; // 64 KB — 含 WiFi 栈 + DHT22 buffer + MQTT 栈
/// panic 后等待的微秒数（500ms），让 JTAG 日志充分刷出后再复位
/// 使用 ROM 固化的 ets_delay_us，与 CPU 频率解耦，40/160/240 MHz 下均精确
const PANIC_DELAY_US: u32 = 2_000_000;

/// Gate topic 后缀（固定值避免运行时 format! 分配）
const SPEED_TOPIC: [&str; 2] = ["gate0/speed/state", "gate1/speed/state"];
const DT_TOPIC: [&str; 2] = ["gate0/dt/state", "gate1/dt/state"];

// ── 跨任务队列 ───────────────────────────────────────────────────────────

/// LED actor 命令信箱
static LED_MAILBOX: LedMailbox = Channel::new();
/// 测速事件队列  gate_task → speed_actor
static SPEED_QUEUE: SpeedQueue = Channel::new();

// ── 光电门采样任务 ─────────────────────────────────────────────────────

#[embassy_executor::task(pool_size = 2)]
async fn gate_task(gate_id: usize, gate: LightGate) {
    gate.run(gate_id, &LED_MAILBOX, &SPEED_QUEUE).await;
}

// ── LED actor ──────────────────────────────────────────────────────────

const MAX_GATES: usize = 2; // 两路光电门（gate_id=0, 1）

#[embassy_executor::task]
async fn led_task(mut ws: Ws2812) {
    esp_println::println!("[led] started.");

    let mut gate_states = [GateState::Idle; MAX_GATES];
    let mut last_color = None;

    // 启动先灭灯，等 WiFi 连接稳定（~5s）后再亮，降低瞬时功耗
    ws.write(OFF).await;
    Timer::after(Duration::from_secs(5)).await;
    ws.write(GREEN).await;

    loop {
        match LED_MAILBOX.receive().await {
            LedCommand::GateState(gid, state) => {
                if gid >= MAX_GATES {
                    esp_println::println!("[led] invalid gate_id={gid} >= MAX_GATES");
                    continue;
                }
                gate_states[gid] = state;

                let color = if gate_states.iter().any(|s| *s == GateState::Blocked) {
                    RED
                } else if gate_states.iter().any(|s| *s == GateState::JustCompleted) {
                    BLUE
                } else {
                    GREEN
                };

                if last_color != Some(color) {
                    last_color = Some(color);
                    ws.write(color).await;
                }
            }
        }
    }
}

// ── 测速 actor ──────────────────────────────────────────────────────────

#[embassy_executor::task]
async fn speed_actor() {
    esp_println::println!("[speed] started.");

    loop {
        let (gate_id, t_enter, t_exit) = SPEED_QUEUE.receive().await;
        let dt_us = (t_exit - t_enter).as_micros();

        if dt_us == 0 {
            esp_println::println!("[speed] Error: dt=0 (too fast?)");
            continue;
        }
        if dt_us < 50 {
            esp_println::println!("[speed] Warning: dt={dt_us}us too short, ignoring noise",);
            continue;
        }

        // 校准后速度 (mm/s)，使用 (L_eff, τ_offset) 参数
        let calibrated_mm_s = calibration::apply(gate_id, dt_us).await;

        // dt 与 speed 合并为一个 MQTT 消息发送，避免跨 topic 交错配对。
        // 保留 dt/state topic 提供向后兼容性，speed/state 携带组合 payload。
        let cal_speed = calibrated_mm_s.try_into().unwrap_or(u32::MAX);
        let speed_suffix = SPEED_TOPIC[gate_id.min(1)];

        // 发送 dt/state（向后兼容，host 可据此缓存原始 dt）
        let dt_suffix = DT_TOPIC[gate_id.min(1)];
        let _ = MQTT_MAILBOX.try_send(MqttPublish {
            topic: topic(dt_suffix),
            payload: fmt_dt(dt_us as u32),
        });

        // 发送 speed/state + dt（组合格式: "speed dt"）
        if MQTT_MAILBOX
            .try_send(MqttPublish {
                topic: topic(speed_suffix),
                payload: format_speed_dt(cal_speed, dt_us as u32),
            })
            .is_err()
        {
            esp_println::println!("[speed] MQTT mailbox full, dropping {speed_suffix}");
        }

        esp_println::println!(
            "[speed gate-{}] dt={} us, calibrated_speed={} m/s",
            gate_id,
            dt_us,
            fmt_speed(cal_speed),
        );
    }
}

// ── DHT22 温湿度采样任务 ────────────────────────────────────────────────

#[embassy_executor::task]
async fn dht22_task(mut sensor: Dht22) {
    esp_println::println!("[dht22] started.");
    Timer::after(Duration::from_secs(2)).await;

    loop {
        DHT22_ALIVE.fetch_add(1, Ordering::Relaxed);

        // ── 重试逻辑 ──────────────────────────────────────────────────
        // DHT22 偶发 CRC/超时错误较常见（受电源噪声、时序抖动影响），
        // 一次失败后立即重试可显著提高读取成功率，避免无谓等待 3 秒。
        //
        // 策略:
        //   1. 首次读取（attempt 0）
        //   2. 若失败，等待 500ms（DHT22 恢复时间）后重试
        //   3. 最多重试 2 次（共 3 次尝试）
        //   4. 全部失败 → 等待 3 秒后再进入下一轮
        //   5. 任一次成功 → 正常等待 3 秒采样间隔
        let mut success = false;

        for attempt in 0..3 {
            if attempt > 0 {
                // 重试间隔至少 500ms，保障传感器恢复时间
                Timer::after(Duration::from_millis(500)).await;
            }

            match sensor.read().await {
                Ok((rh, temp)) => {
                    let t_abs = temp.unsigned_abs();
                    let sign = if temp < 0 { '-' } else { ' ' };
                    let sp = if sign == ' ' { "" } else { "-" };
                    esp_println::println!(
                        "[dht22] RH={}.{}%  temp={}{}.{:02}°C",
                        rh / 10,
                        rh % 10,
                        sp,
                        t_abs / 10,
                        t_abs % 10,
                    );

                    // 向 MQTT actor 发送发布请求（满则丢弃）
                    if MQTT_MAILBOX
                        .try_send(MqttPublish {
                            topic: topic("temp/state"),
                            payload: fmt_x10(temp as i32),
                        })
                        .is_err()
                    {
                        esp_println::println!("[dht22] MQTT mailbox full, dropping temp/state");
                    }
                    if MQTT_MAILBOX
                        .try_send(MqttPublish {
                            topic: topic("rh/state"),
                            payload: fmt_x10(rh as i32),
                        })
                        .is_err()
                    {
                        esp_println::println!("[dht22] MQTT mailbox full, dropping rh/state");
                    }

                    success = true;
                    break; // 读取成功，退出重试循环
                }
                Err(e) => {
                    esp_println::println!("[dht22] attempt {}/3 failed: {:?}", attempt + 1, e);
                }
            }
        }

        if !success {
            esp_println::println!("[dht22] all 3 attempts exhausted, waiting 3s before next cycle");
        }

        // 固定采样间隔 ~3 秒
        Timer::after(Duration::from_secs(3)).await;
    }
}

// ── 主程序（只 init + spawn，不阻塞） ─────────────────────────────────

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    esp_println::println!("[init] Booting lightgate...");

    // 使用默认 80 MHz（而非 CpuClock::max() 的 160MHz），降低功耗避免 USB 500mA 供电不足
    let config = esp_hal::Config::default();
    let peripherals = esp_hal::init(config);
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: HEAP_SIZE);

    let mut timg0 = TimerGroup::new(peripherals.TIMG0);

    // ── WDT 初始化 ───────────────────────────────────────────────

    // MWDT: 25s 超时 → ResetSystem（需 > 所有 task 最长心跳间隔 ~10s）
    timg0
        .wdt
        .set_timeout(MwdtStage::Stage0, esp_hal::time::Duration::from_secs(25));
    // enable() 内部默认设 Stage0 = ResetSystem，无需重复 set_stage_action
    esp_println::println!("[init] MWDT configured (25s timeout, enable after tasks)");

    // RWDT: 40s 超时 → ResetSystem（独立 RTC 时钟，MWDT 挂了后兜底）
    let mut rtc = Rtc::new(peripherals.LPWR);
    rtc.rwdt
        .set_timeout(RwdtStage::Stage0, esp_hal::time::Duration::from_secs(40));
    rtc.rwdt
        .set_stage_action(RwdtStage::Stage0, RwdtStageAction::ResetSystem);
    esp_println::println!("[init] RWDT configured (40s timeout, enable after tasks)");

    // SYSTIMER Alarm0: 500ms 周期性 ISR → 心跳检查 + 喂狗
    // 先启动 ISR 再开 WDT，让各 task 有机会完成首次心跳
    let systimer = SystemTimer::new(peripherals.SYSTIMER);
    let alarm = systimer.alarm0;
    interrupt::bind_handler(Interrupt::SYSTIMER_TARGET0, wdt_supervisor);
    alarm.set_unit(Unit::Unit0);
    alarm.enable_auto_reload(true);
    alarm
        .load_value(esp_hal::time::Duration::from_millis(500))
        .unwrap();
    alarm.enable_interrupt(true);
    alarm.start();
    esp_println::println!("[init] WDT supervisor ISR installed (500ms tick)");

    let sw_interrupt =
        esp_hal::interrupt::software::SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timg0.timer0, sw_interrupt.software_interrupt0);
    esp_println::println!("[init] RTOS started");

    // ── WiFi + Network ───────────────────────────────────────────────
    let (wifi_ctrl, interfaces) = esp_radio::wifi::new(peripherals.WIFI, Default::default())
        .expect("[init] WiFi init failed");
    // SAFETY: wifi_ctrl 和 interface 移入 'static 生命周期，因为 mqtt_task 和 net_task
    //         永久持有它们（spawn 后永不归还），所有权不会二次释放或并发访问。
    let wifi_ctrl: WifiController<'static> = unsafe { core::mem::transmute(wifi_ctrl) };
    let interface: esp_radio::wifi::Interface<'static> =
        unsafe { core::mem::transmute(interfaces.station) };

    let (stack, runner) = init_stack(interface);
    spawner.spawn(net_task(runner).expect("[init] spawn net_task failed"));
    spawner.spawn(mqtt_task(wifi_ctrl, stack).expect("[init] spawn mqtt_task failed"));
    esp_println::println!("[init] WiFi + MQTT tasks spawned");

    // ── 外设 ────────────────────────────────────────────────────────────
    let sensor = Input::new(
        peripherals.GPIO7,
        InputConfig::default().with_pull(Pull::Up),
    );
    let sensor2 = Input::new(
        peripherals.GPIO6,
        InputConfig::default().with_pull(Pull::Up),
    );
    let rmt = Rmt::new(peripherals.RMT, Rate::from_mhz(80))
        .expect("[init] RMT init failed")
        .into_async();
    let tx_config = TxChannelConfig::default()
        .with_clk_divider(1)
        .with_idle_output(true)
        .with_idle_output_level(Level::Low);
    let led = rmt
        .channel0
        .configure_tx(&tx_config)
        .expect("[init] RMT TX ch0 config failed")
        .with_pin(peripherals.GPIO8);

    // RMT 通道 0 → TX（WS2812），通道 2 → RX（DHT22）
    // 分频器 80：80 MHz 源时钟 → 1 tick = 1 μs
    let rx_config = RxChannelConfig::default()
        .with_clk_divider(80)
        .with_idle_threshold(250) // 250 µs 空闲检测（DHT22 数据位最长 70µs，留 3×余量）
        .with_memsize(2); // 2 blocks = 96 个 PulseCode 槽位，DHT22 ~83 个边沿绰绰有余
    // SAFETY: rmt.channel2/RmtChannel 移入 'static，因 Dht22 被 dht22_task 永久持有。
    // ESP32-C6: channel 0-1 → TX，channel 2-3 → RX 硬绑定。
    let dht_rx: RmtChannel<'static, Async, Rx> = unsafe {
        core::mem::transmute(
            rmt.channel2
                .configure_rx(&rx_config)
                .expect("[init] RMT RX ch2 config failed")
                .with_pin(peripherals.GPIO18),
        )
    };
    // ticks_per_us=1：80 MHz / 80 = 1 MHz → 1 tick = 1 μs
    let dht22 = Dht22::new(dht_rx, 18, 1);

    // ── 启动传感器任务 ─────────────────────────────────────────────────
    // SAFETY: sensor/led 移入 'static 生命周期，因 LightGate/Ws2812 被 gate_task/led_task
    //         永久持有（spawn 后永不归还），所有权不会二次释放或并发访问。
    let sensor: Input<'static> = unsafe { core::mem::transmute(sensor) };
    let gate = LightGate::new(sensor, GateMode::ThroughBeam);
    let sensor2: Input<'static> = unsafe { core::mem::transmute(sensor2) };
    let gate2 = LightGate::new(sensor2, GateMode::ThroughBeam);
    let led: RmtChannel<'static, Async, Tx> = unsafe { core::mem::transmute(led) };
    let ws = Ws2812::new(led);

    spawner.spawn(gate_task(0, gate).expect("[init] spawn gate_task failed"));
    spawner.spawn(gate_task(1, gate2).expect("[init] spawn gate_task(1) failed"));
    spawner.spawn(led_task(ws).expect("[init] spawn led_task failed"));
    spawner.spawn(dht22_task(dht22).expect("[init] spawn dht22_task failed"));
    spawner.spawn(speed_actor().expect("[init] spawn speed_actor failed"));
    esp_println::println!("[init] All tasks spawned (calibration: L_eff=10mm default)");

    // ── 从 flash 恢复校准参数（如果之前曾通过 MQTT 设置并持久化） ──
    lightgate::calibration::init_from_flash().await;

    // ── 所有 task 已启动，开启 WDT 计数 ─────────────────────
    // RWDT 先开（不可关），MWDT 后开
    rtc.rwdt.enable();
    esp_println::println!("[init] RWDT enabled (40s timeout)");
    timg0.wdt.enable();
    esp_println::println!("[init] MWDT enabled (25s timeout)");

    // idle，永不返回
    loop {
        Timer::after(Duration::from_secs(3600)).await;
    }
}
