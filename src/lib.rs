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

#![no_std]

pub mod dht22;
pub mod gate;
pub mod mqtt;
pub mod ws2812;
