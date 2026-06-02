//! lightgate — ESP32-C6 光电门测速 + 温湿度监测 + MQTT 发布
//!
//! ## 架构
//!
//! | 模块 | 职责 |
//! |------|------|
//! | [`gate`] | 光电门采样、去噪、状态机、测速事件推送 |
//! | [`dht22`] | DHT22 温湿度传感器（RMT RX 硬件时序驱动） |
//! | [`mqtt`] | WiFi 连接管理 + MQTT 发布 Actor |
//! | [`ws2812`] | WS2812 RGB LED 驱动（RMT TX + LRU 编码缓存） |
//!
//! ## 外设布局
//!
//! | 引脚 | 外设 | 用途 |
//! |:----:|:----|:-----|
//! | GPIO7 | Input (PullUp) | 光电门传感器 第一路 |
//! | GPIO6 | Input (PullUp) | 光电门传感器 第二路 |
//! | GPIO8 | RMT TX (ch0) | WS2812 LED |
//! | GPIO18 | RMT RX (ch2) / GPIO 输出 | DHT22 数据线（触发时做输出，接收时做输入） |
//!
//! ## Actor 通信
//!
//! ```text
//! gate_task ──SPEED_QUEUE──→ speed_actor ──MQTT_MAILBOX──→ mqtt_task
//!     │                                                    └──→ MQTT Broker
//!     └──LED_MAILBOX──→ led_task
//! ```
//!
//! ## Watchdog Supervisor
//!
//! SYSTIMER Alarm0 周期性 ISR (500ms) 跟踪各 task 的 AtomicU32 心跳计数器。
//! 计数器未更新超过阈值 → task 卡死 → 不喂狗 → MWDT 复位。
//! WDT 监控对象：GATE (22 ticks)、DHT22 (9 ticks)、MQTT (8 ticks)。
//! SPEED/LED 为纯事件驱动，不参与 WDT 监控。
//! RWDT 使用独立 RTC 时钟，MWDT ISR 本身挂了 → RWDT 兜底复位。

#![no_std]

use core::sync::atomic::AtomicU32;

/// 各 task 的心跳计数器。每完成一轮主循环 fetch_add(1)，ISR 通过比较前后值
/// 判断 task 是否存活。计数器只会增加不会减少（封装后归零也无所谓），
/// ISR 不写这些变量，仅读取，因此不存在 bool 模型下"刚设 true 就被 swap 清掉"的问题。
pub static GATE_ALIVE: AtomicU32 = AtomicU32::new(0);
pub static MQTT_ALIVE: AtomicU32 = AtomicU32::new(0);
pub static DHT22_ALIVE: AtomicU32 = AtomicU32::new(0);

pub mod calibration;
#[cfg(feature = "hw-esp32")]
pub mod dht22;
pub mod gate;
#[cfg(feature = "hw-esp32")]
pub mod mqtt;
#[cfg(feature = "hw-esp32")]
pub mod ws2812;
