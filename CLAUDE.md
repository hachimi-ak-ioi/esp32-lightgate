# LightGate 项目工作区指南

## 工作区概览

本项目包含两个独立的 Rust crate，位于同一工作区内：

- **`esp32-hardware/`** — no_std 嵌入式固件，运行在 ESP32-C6（RISC-V）上，使用 Embassy RTOS
- **`host/`** — 标准 Rust 服务器，基于 Axum Web 框架，管理实验状态机与 MQTT 通信

两个 crate 无直接代码依赖，通过 MQTT 进行跨平台通信。

## 构建命令

### 固件

```bash
cd esp32-hardware
cargo build
```

要求：nightly Rust 工具链 + `riscv32imac-unknown-none-elf` target。

```bash
rustup target add riscv32imac-unknown-none-elf
```

### 主机

```bash
cd host
cargo build
```

标准 Rust 工具链即可，无需特殊 target。

## 测试命令

```bash
cd host && cargo test
# 或从工作区根目录：
cargo test -p lightgate-host
```

**固件测试限制**：固件目标为 RISC-V 嵌入式平台，不支持在 x86_64 运行大部分测试。仅有 `gate.rs` 等支持 `mock` 特性的模块可通过 `--features mock` 在本机构建并测试。

## 代码风格

- Rust Edition 2024
- 全局 deny 属性：`clippy::mem_forget`、`clippy::large_stack_frames`
- 固件侧 `#![no_std]`，禁止标准库；使用 `heapless` 字符串等零堆分配数据结构
- 主机侧使用标准 `std`，选用 `tokio` 异步运行时

## WDT（看门狗）设计

固件采用三级看门狗策略：

| 看门狗 | 超时时间 | 说明 |
|--------|----------|------|
| MWDT（主看门狗） | 25 s | 主循环任务喂狗 |
| RWDT（RTC 看门狗） | 40 s | RTC 域独立看门狗，兜底保护 |
| SYSTIMER Alarm0 ISR | 500 ms | 周期性中断，检测三个 `AtomicU32` 心跳变量的活性 |

三个 `AtomicU32` 心跳计数器由不同优先级的任务各自递增，ISR 内检查所有心跳是否按时更新，任一停滞即触发系统复位。

## 关键文件

| 文件 | 说明 |
|------|------|
| `esp32-hardware/src/bin/main.rs` | 固件入口，硬件初始化、任务初始化和 WDT 配置 |
| `host/src/web.rs` | Web 服务器路由、WebSocket 处理、校准会话管理 |

## 实验状态机

主机侧每个实验类型对应独立的状态机模块：

- `host/src/momentum.rs` — 动量守恒实验
- `host/src/explosion.rs` — 爆炸分离实验
- `host/src/inelastic.rs` — 完全非弹性碰撞实验
- `host/src/damping.rs` — 阻尼衰减实验
- `host/src/calibration.rs` — 光闸校准

## 通信架构

```
ESP32-C6 (固件) ──MQTT──→ Mosquitto Broker ──MQTT──→ host (Axum 服务器)
                                                            │
                                                     WebSocket
                                                            │
                                                     前端 (浏览器)
```

ESP32-C6 发布传感器数据到 MQTT Broker；主机订阅这些 topic，驱动实验状态机，并通过 WebSocket 将实时数据推送到浏览器前端。
