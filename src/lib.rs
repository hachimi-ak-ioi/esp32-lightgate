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
//! | GPIO7 | Input (PullUp) | 光电门传感器输入 |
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
//! SYSTIMER Alarm0 周期性 ISR (500ms) 检查各 task 的 AtomicBool 心跳。
//! 全部存活 → 喂 MWDT (25s) + RWDT (40s)。任一 task 卡死 → 不喂狗 → MWDT 复位。
//! RWDT 使用独立 RTC 时钟，MWDT ISR 本身挂了 → RWDT 兜底复位。

#![no_std]

use core::sync::atomic::AtomicBool;

/// gate_task 心跳标志（ISR 中读取，每 500ms 至少更新一次）
pub static GATE_ALIVE: AtomicBool = AtomicBool::new(true);
/// mqtt_task 心跳标志
pub static MQTT_ALIVE: AtomicBool = AtomicBool::new(true);
/// dht22_task 心跳标志
pub static DHT22_ALIVE: AtomicBool = AtomicBool::new(true);
/// speed_actor 心跳标志
pub static SPEED_ALIVE: AtomicBool = AtomicBool::new(true);

pub mod dht22;
pub mod gate;
pub mod mqtt;
pub mod ws2812;
