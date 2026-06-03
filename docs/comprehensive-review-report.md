# LightGate 全面审查报告 (已排除安全性和多客户端问题)

> 审查日期: 2026-06-03
> 代理数量: 107 | 工具调用: 1,951
> 完整数据: `review-findings.json`

---

## 执行摘要

已排除：安全性问题（凭据管理、认证、TLS 等）+ WebSocket 多客户端重复处理问题

| 指标 | 数值 |
|------|------|
| **总发现** | 106 |
| **已确认** | 106 |
| **排除项** | 安全 + 多客户端 + CI/CD |

```
CRITICAL █████ 2   ⚠️ 需立即处理
HIGH     █████████████████████████████████ 19  🚨 需尽快处理
MEDIUM   █████████████████████████████████████████████████████████ 37  📋 计划处理
LOW      ████████████████████████████████████████████████████████████████ 39  💡 改进建议
INFO     ████████████ 9  📖 信息项
```

## 2 个 CRITICAL 问题

### 1. README.md 完全缺失
- **文件**: `README.md`
- **类别**: documentation
- **描述**: 新开发者无法了解项目用途、硬件要求、构建方式
- **建议**: 创建 README.md，包含项目描述、硬件要求、仓库结构、构建说明、运行方式、引脚定义

### 2. 前端 JS 5 路重复代码
- **文件**: `host/static/momentum.js` (及所有实验 JS 文件)
- **类别**: architecture | maintainability
- **描述**: 5 个实验 JS 文件各自独立重复 `connectWS()`, `cleanupWS()`, `api()`, `setMqttStatus()` 等辅助函数
- **建议**: 抽取共享模块 `lightgate-common.js`，实验页面各 `<script>` 引用

## 19 个 HIGH 问题

### 架构 (5)
| ID | 问题 | 文件 | 建议 |
|----|------|------|------|
| ARC-001 | 两个独立 crate 无 workspace，无共享协议库 | 根目录 | 创建 Cargo workspace，抽取 `lightgate-protocol` 共享 crate |
| ARC-003 | 动量/爆炸/非弹性实验状态机大量重复 | `host/src/momentum.rs` | 抽取 `PairingExperiment<T>` 泛型 trait |
| F019 | 前端 JS 5 文件重复 connectWS/api | `static/momentum.js` | 抽取 `lightgate-common.js` |
| F027 | WiFi/MQTT 配置硬编码且无覆盖机制 | `esp32-hardware/src/mqtt.rs:36` | 添加 `cfg.toml` 编译时配置或 provisioning 模式 |
| ARCH-001 | onclick HTML 属性导致全局函数污染 | `static/momentum.js:378` | 替换为 addEventListener |

### Bug (5)
| ID | 问题 | 文件 | 建议 |
|----|------|------|------|
| EH-001 | 校准保存失败静默忽略，API 返回 200 OK | `host/src/web.rs:933` | 检查 Result 并返回适当错误状态 |
| EH-002 | calibration::set() 接受无效 MQTT 参数 | `esp32-hardware/src/calibration.rs:68` | 存储前调用 `is_valid()` 验证 |
| FINDING-002 | Broadcast 频道数据丢失可损坏实验数据 | `host/src/mqtt.rs:243` | 增加容量或改用 per-client mpsc |
| DHT22-001 | DHT22 CRC 错误不重试 | `esp32-hardware/src/bin/main.rs:265` | 添加 2 次立即重试 |
| CSS-001 | .btn-warn 在 HTML 中使用但 CSS 未定义 | `static/damping.html:29` | 补充 CSS 定义 |

### 性能 (2)
| ID | 问题 | 文件 | 建议 |
|----|------|------|------|
| FINDING-003 | 持有 async Mutex 时执行同步阻塞 I/O | `host/src/web.rs:919` | 复制数据后释放锁再写文件 |
| PERF-09 | WS 广播无扇出，每连接 O(n) 处理 | `host/src/web.rs:1001` | 引入 aggregator 任务，序列化一次后扇出 |

### 测试 (2)
| ID | 问题 | 文件 | 建议 |
|----|------|------|------|
| FINDING-003 | WebSocket 测试缺双向命令-响应验证 | `host/src/web.rs:1563` | 添加完整 round-trip 测试 |
| FINDING-004 | damping 超时测试实际为死代码 | `host/src/damping.rs:559` | 引入 Clock trait 支持 mock 时间 |

### 代码质量 (1)
| ID | 问题 | 文件 | 建议 |
|----|------|------|------|
| F010 | 手动范围检查可改用 RangeInclusive | `esp32-hardware/src/dht22.rs:192` | 替换为 `contains()` |

### 文档 (3)
| ID | 问题 | 文件 | 建议 |
|----|------|------|------|
| F002 | CLAUDE.md 完全缺失 | `CLAUDE.md` | 创建工作指南，含构建/测试命令 |
| F003 | HTTP API 端点无文档注释 | `host/src/web.rs:262` | 为所有 API 端点添加 doc comment |
| F004 | WebSocket 消息格式未记录 | `host/src/web.rs:1156` | 记录所有 WS 消息类型和 JSON schema |

### 前端 (1)
| ID | 问题 | 文件 | 建议 |
|----|------|------|------|
| WS-001 | WebSocket 无心跳/ping-pong | `static/momentum.js:11` | 添加 30s ping / 5s 超时自动重连 |

---

## 模块健康度评分

| 文件 | 评分 | 主要问题 |
|------|------|---------|
| `esp32-hardware/src/bin/main.rs` | B | WDT 正确性 |
| `esp32-hardware/src/gate.rs` | **A** | 设计良好，测试充分 |
| `esp32-hardware/src/dht22.rs` | C | CRC 不重试，手动范围检查 |
| `esp32-hardware/src/mqtt.rs` | B | 配置硬编码无覆盖机制 |
| `esp32-hardware/src/ws2812.rs` | B+ | 少量风格问题 |
| `esp32-hardware/src/calibration.rs` | C | set() 无输入验证 |
| `host/src/web.rs` | **D** | God module, 阻塞 I/O 持有锁, 文档缺失 |
| `host/src/mqtt.rs` | C | 大量死代码, broadcast 丢失 |
| `host/src/momentum.rs` | B | 状态机可抽取通用 trait |
| `host/src/explosion.rs` | C | 测试覆盖不足 |
| `host/src/inelastic.rs` | C | 测试覆盖不足 |
| `host/src/damping.rs` | C | 超时测试死代码 |
| `host/src/calibration.rs` | B+ | 少量改进空间 |
| `host/src/storage.rs` | B | 少量错误处理改进 |
| `host/static/*.js` | **D** | 5 路重复, WS 无心跳 |
| `docs/` | B | 技术文档存在，但缺 README/CLAUDE |
| `/` (根目录) | **F** | README/CLAUDE.md/CI 全缺 |

---

## 优先修复建议

```
P0 🔴 创建 README.md
P0 🔴 前端 JS 去重 → lightgate-common.js

P1 🟠 抽取 Cargo workspace + lightgate-protocol 共享库
P1 🟠 实验状态机抽取 PairingExperiment<T> trait
P1 🟠 修复 calibration::set() 缺少输入验证
P1 🟠 修复校准保存失败静默忽略
P1 🟠 DHT22 CRC 错误添加重试
P1 🟠 修复持有 async Mutex 时进行阻塞 I/O
P1 🟠 Broadcast channel 防丢失处理
P1 🟠 创建 CLAUDE.md
P1 🟠 HTTP API 端点添加文档注释
P1 🟠 WebSocket 消息格式文档化

P2 🟡 WebSocket 添加心跳检测
P2 🟡 WebSocket 测试添加双向验证
P2 🟡 替换 onclick 为 addEventListener
P2 🟡 补充 CSS .btn-warn 定义
P2 🟡 damping 超时测试重构
P2 🟡 WiFi/MQTT 配置提取到 cfg.toml
```
