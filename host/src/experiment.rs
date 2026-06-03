//! 配对实验通用类型和模板方法 trait。
//!
//! 三个碰撞实验（动量守恒、爆炸分离、完全非弹性碰撞）共享相同的
//! 速度配对逻辑：每道光电门产生两次 speed 事件，在 PAIR_WINDOW 时间
//! 内配对取平均作为一次有效速度。
//!
//! 本模块通过 `PairingExperiment` trait 的模板方法模式消除重复代码。

use std::time::{Duration, Instant};

/// 同一门连续两次遮光视为同一滑块通过的最大时间间隔
pub const PAIR_WINDOW: Duration = Duration::from_millis(500);

/// 事件日志最大行数（超出时截断旧条目，防止内存无限增长）
pub const MAX_LOG_LINES: usize = 200;

/// 实验阶段
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    /// 未开始
    Idle,
    /// 实验中——等待数据
    Running,
    /// 采集完成
    Complete,
}

/// 配对实验通用 trait —— 模板方法模式。
///
/// # 模板方法：`feed_speed_impl`
///
/// 实现了通用的速度配对逻辑：
/// 1. 检查实验状态是否为 `Running`
/// 2. 校验输入（gate_id、speed_ms 的有效性）
/// 3. 查询该门的待配对缓冲（pending）
/// 4. 如果在 `PAIR_WINDOW` 内 → 配对成功 → 调用 `on_paired` → 自增配对计数 → `check_complete`
/// 5. 如果超时 → 日志记录旧值超时，新值作为待配对
/// 6. 如果无待配对 → 设置 pending
///
/// # 子类职责
///
/// 子类只需实现：
/// - 访问器方法（`phase`、`pending_info`、`log_messages`、`gate_pair_count` 等）
/// - `on_paired`：配对成功后分配平均速度到具体槽位
/// - `check_complete`：检查是否所有槽位已填满
pub trait PairingExperiment {
    /// 配对成功时返回的事件类型
    type PairedEvent;

    // ── 访问器（子类必须实现） ──

    fn phase(&self) -> Phase;
    fn pending_info(&self, gate: u8) -> Option<(Instant, f64)>;
    fn set_pending_info(&mut self, gate: u8, value: Option<(Instant, f64)>);
    fn log_messages_mut(&mut self) -> &mut Vec<String>;
    fn gate_pair_count(&self, gate: u8) -> u8;
    fn set_gate_pair_count(&mut self, gate: u8, count: u8);
    /// 每个门允许的最大配对数量
    fn max_pairs_per_gate(&self, gate: u8) -> u8;
    /// 每个门对应的滑块标签文字（用于日志）
    fn gate_slider_label(&self, gate: u8) -> &'static str;

    // ── 子类钩子 ──

    /// 配对成功后调用：将平均速度值分配到对应槽位并记录日志。
    ///
    /// # 参数
    /// - `gate_id`: 光电门 ID (0 或 1)
    /// - `avg_speed`: 两次原始速度的平均值
    /// - `raw`: [pending_speed, current_speed]
    ///
    /// # 返回值
    /// - `Some(event)` — 配对成功，event 通过 `feed_speed_impl` 返回
    /// - `None` — 配对被忽略（模板方法已处理额外配对检测，通常不会返回 None）
    fn on_paired(
        &mut self,
        gate_id: u8,
        avg_speed: f64,
        raw: [f64; 2],
    ) -> Option<Self::PairedEvent>;

    /// 检查实验是否完成，若完成则将 phase 设为 `Complete` 并记录日志。
    fn check_complete(&mut self);

    // ── 默认方法 ──

    /// 添加一条带时间戳的日志
    fn add_log(&mut self, text: String) {
        let ts = chrono::Local::now().format("%H:%M:%S").to_string();
        let msgs = self.log_messages_mut();
        msgs.push(format!("{} {}", ts, text));
        if msgs.len() > MAX_LOG_LINES {
            let excess = msgs.len() - MAX_LOG_LINES;
            msgs.drain(0..excess);
        }
    }

    /// 通用配对逻辑（模板方法）。
    ///
    /// # 返回值
    /// - `Some(event)` — 配对成功（由 `on_paired` 创建）
    /// - `None` — 未配对（等待下一次事件）、超出最大配对数量或状态非 Running
    fn feed_speed_impl(
        &mut self,
        gate_id: u8,
        speed_ms: f64,
        now: Instant,
    ) -> Option<Self::PairedEvent> {
        // 仅 Running 状态处理
        if self.phase() != Phase::Running {
            return None;
        }
        if gate_id > 1 || !speed_ms.is_finite() || speed_ms <= 0.0 {
            return None;
        }

        // 检查是否有待配对的 speed
        if let Some((pending_ts, pending_speed)) = self.pending_info(gate_id) {
            let elapsed = now
                .checked_duration_since(pending_ts)
                .unwrap_or(Duration::ZERO);

            if elapsed <= PAIR_WINDOW && pending_speed > 0.0 {
                let avg = (pending_speed + speed_ms) / 2.0;

                // 检查是否超出该门最大配对数量
                if self.gate_pair_count(gate_id) >= self.max_pairs_per_gate(gate_id) {
                    self.set_pending_info(gate_id, None);
                    self.add_log(format!("⚠️ Gate{} 额外配对忽略", gate_id));
                    return None;
                }

                // 清除 pending（配对成功）
                self.set_pending_info(gate_id, None);

                // 调用子类特定逻辑分配槽位
                if let Some(event) = self.on_paired(gate_id, avg, [pending_speed, speed_ms]) {
                    self.set_gate_pair_count(gate_id, self.gate_pair_count(gate_id) + 1);
                    self.check_complete();
                    return Some(event);
                }
                return None;
            } else {
                // 超时 — 丢弃旧值，新值将作为新的 pending
                self.add_log(format!(
                    "⏰ Gate{} 配对超时 (间隔 {:.0}ms)，丢弃旧值 {:.3}",
                    gate_id,
                    elapsed.as_millis(),
                    pending_speed,
                ));
            }
        }

        // 没有待配对值（或超时后），记录当前值为待配对
        let slider = self.gate_slider_label(gate_id);
        self.add_log(format!(
            "← 收到 {} → Gate{}: {:.3} m/s",
            slider, gate_id, speed_ms
        ));
        self.set_pending_info(gate_id, Some((now, speed_ms)));
        None
    }
}
