# LightGate — ESP32-C6 光闸物理实验系统

## 项目概述

基于 ESP32-C6 的光闸测速系统，用于物理实验教学与演示。通过两路光电门传感器测量挡光时间，结合 WS2812 RGB LED 提供实验状态指示，支持以下实验模式：

- **动量守恒实验** — 双滑块碰撞，验证动量守恒定律
- **爆炸分离实验** — 静止系统内爆，观测反冲运动
- **完全非弹性碰撞实验** — 碰撞后粘合，验证动量守恒与非弹性碰撞特征
- **阻尼衰减实验** — 周期性阻尼振荡的速度衰减曲线

## 硬件需求

| 组件 | 说明 |
|------|------|
| ESP32-C6 开发板 | 主控芯片，RISC-V 核心，运行 no_std Embassy RTOS 固件 |
| 光电门传感器 × 2 | 红外对射式光闸，用于挡光计时 |
| DHT22 温湿度传感器 | 环境温湿度监测（RMT 单总线协议） |
| WS2812 RGB LED | 实验状态指示（RMT TX 驱动） |

## 引脚映射

| GPIO | 外设 | 方向 | 配置 |
|------|------|------|------|
| GPIO7 | 光电门 #1 | 输入 | 内部上拉 |
| GPIO6 | 光电门 #2 | 输入 | 内部上拉 |
| GPIO8 | WS2812 LED | 输出 | RMT TX |
| GPIO18 | DHT22 数据线 | 双向 | RMT RX |

## 仓库结构

```
lightgate/
├── esp32-hardware/          # no_std 固件，Embassy RTOS，RISC-V 目标
│   ├── src/
│   │   ├── bin/main.rs      # 固件入口，任务编排与硬件初始化
│   │   └── lib.rs           # 共享模块（gate、mqtt、dht22、ws2812 等）
│   └── Cargo.toml
├── host/                    # Axum Web 服务器 + 前端 + 实验状态机
│   ├── src/
│   │   ├── main.rs          # 服务器入口
│   │   ├── web.rs           # WebSocket / REST API 路由
│   │   ├── mqtt.rs          # MQTT 客户端（rumqttc）
│   │   ├── momentum.rs      # 动量实验状态机
│   │   ├── explosion.rs     # 爆炸分离实验状态机
│   │   ├── inelastic.rs     # 非弹性碰撞实验状态机
│   │   ├── damping.rs       # 阻尼衰减实验状态机
│   │   ├── calibration.rs   # 校准逻辑
│   │   └── storage.rs       # 持久化存储
│   ├── static/              # 前端静态资源
│   └── Cargo.toml
├── docs/                    # 设计与审查文档
├── README.md
└── CLAUDE.md
```

## 构建说明

### 固件（esp32-hardware）

需要 nightly Rust 工具链及 RISC-V 目标支持：

```bash
rustup target add riscv32imac-unknown-none-elf
cd esp32-hardware
cargo build
```

固件为 no_std 环境，依赖 `esp-hal`、`embassy-executor`、`embassy-time` 等 Embassy 生态 crate。默认特性 `hw-esp32` 启用硬件相关依赖；可使用 `mock` 特性在 x86_64 下编译部分模块（如 `gate.rs`）的单元测试。

### 主机（host）

标准 Rust 项目，无需特殊工具链：

```bash
cd host
cargo build
```

### 运行

```bash
LISTEN_ADDR=0.0.0.0:8080 MQTT_BROKER=192.168.137.1 cargo run -p lightgate-host
```

环境变量：

- `LISTEN_ADDR` — Web 服务器监听地址（默认 `0.0.0.0:8080`）
- `MQTT_BROKER` — MQTT Broker 地址（默认 `192.168.137.1`）

### 测试

```bash
cargo test -p lightgate-host
```

固件侧当前不支持在 x86_64 运行完整测试（仅 `gate.rs` 等支持 mock 的模块可测）。

## MQTT Topic 约定

设备端通过 MQTT 发布传感器数据，topic 格式如下：

```
homeassistant/sensor/lightgate-{nonce}/{type}/state
```

其中：

- `{nonce}` — 设备启动时生成的随机后缀，避免与同网络内多设备冲突
- `{type}` — 数据类型，如 `speed`、`dt`、`temperature`、`humidity`、`state`

## 许可证

MIT
