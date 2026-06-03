#!/usr/bin/env python3
"""
LightGate 阻尼衰减实验 — 测试数据模拟器

物理模型:
  滑块在气垫导轨两端之间反复反弹，速度随每次反弹按恢复系数 e 衰减。
  v_after_bounce = v_before_bounce * e_end

事件时序 (每半周期 4 条 MQTT 消息):
  → 方向: [Gate 0 α, Gate 0 β, Gate 1 α, Gate 1 β]
  ← 方向: [Gate 1 α, Gate 1 β, Gate 0 α, Gate 0 β]

5 次来回 = 10 个半周期 = 40 条 MQTT 消息 → 20 次通过 (配对)
"""

import argparse
import random
import sys
import time

from _common import (
    Simulator, gauss_noise, noisy_dt, noisy_speed, speed_to_dt_ms,
)


def main():
    parser = argparse.ArgumentParser(
        description="LightGate 阻尼衰减实验 — MQTT 测试数据模拟器",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="""
示例:
  # 默认参数 (6 次来回)
  %(prog)s

  # dry-run
  %(prog)s --dry-run

  # 交互模式, 3 次来回
  %(prog)s --bounces 3 --step
        """,
    )
    parser.add_argument("--broker", default="192.168.137.1",
                        help="MQTT broker 地址 (默认: 192.168.137.1)")
    parser.add_argument("--port", type=int, default=1883,
                        help="MQTT broker 端口 (默认: 1883)")
    parser.add_argument("--m1", type=float, default=200.0,
                        help="滑块质量 (g, 默认: 200)")
    parser.add_argument("--v0", type=float, default=0.800,
                        help="初始速度大小 (m/s, 默认: 0.8)")
    parser.add_argument("--e-left", type=float, default=0.90,
                        help="左端恢复系数 (默认: 0.90)")
    parser.add_argument("--e-right", type=float, default=0.92,
                        help="右端恢复系数 (默认: 0.92)")
    parser.add_argument("--bounces", type=int, default=6,
                        help="完整来回次数 (默认: 6)")
    parser.add_argument("--gate-gap-ms", type=int, default=600,
                        help="门间穿越时间 (ms, 默认: 600)")
    parser.add_argument("--gap-ms", type=int, default=120,
                        help="两遮光条间隔 (ms, 默认: 120, 须 < 500)")
    parser.add_argument("--noise", type=float, default=3.0,
                        help="测量噪声 sigma (标称速度的%%, 默认: 3)")
    parser.add_argument("--step", action="store_true",
                        help="交互模式: 每步按键确认后继续")
    parser.add_argument("--dry-run", action="store_true",
                        help="仅打印不发送 MQTT")
    parser.add_argument("--seed", type=int, default=None,
                        help="随机种子 (可复现)")

    args = parser.parse_args()

    if args.gap_ms >= 500:
        print("❌ --gap-ms 必须 < 500 (配对窗口)", file=sys.stderr); sys.exit(1)
    if args.m1 <= 0:
        print("❌ 质量必须 > 0", file=sys.stderr); sys.exit(1)
    if args.v0 <= 0:
        print("❌ v0 必须 > 0", file=sys.stderr); sys.exit(1)
    if not (0 < args.e_left <= 1 and 0 < args.e_right <= 1):
        print("❌ 恢复系数必须在 (0, 1]", file=sys.stderr); sys.exit(1)
    if args.bounces < 1:
        print("❌ 来回次数必须 >= 1", file=sys.stderr); sys.exit(1)
    if args.noise < 0:
        print("❌ 噪声百分比不能为负", file=sys.stderr); sys.exit(1)

    if args.seed is not None:
        random.seed(args.seed)

    # ── 打印理论摘要 ──
    half_cycles = args.bounces * 2
    total_passes = half_cycles * 2
    total_events = total_passes * 2  # each pass = 2遮光条

    print("=" * 60)
    print("  LightGate 阻尼衰减实验 — 测试数据模拟器")
    print("=" * 60)
    print(f"  配置: m₁={args.m1:.0f}g  v₀={args.v0:.3f} m/s")
    print(f"  左端 e={args.e_left:.2f}  右端 e={args.e_right:.2f}")
    print(f"  {args.bounces} 次来回 = {half_cycles} 个半周期")
    print(f"  共 {total_passes} 次通过 (需 {total_events} 条 MQTT 消息)")
    print()

    # ── 理论衰减序列 ──
    print("  理论速度序列 (每半周期末的速度):")
    v_current = args.v0
    e_l, e_r = args.e_left, args.e_right
    for hc in range(half_cycles):
        side = "→" if hc % 2 == 0 else "←"
        print(f"    半周期 {hc} ({side}):  v ≈ {v_current:.4f} m/s")
        if hc % 2 == 0:
            v_current *= e_r   # 碰到右端
        else:
            v_current *= e_l   # 碰到左端
    print()

    if args.dry_run:
        print("  [dry-run 模式 — 不会发送 MQTT 消息]")
    print()

    # ── 连接 MQTT ──
    sim = Simulator(args.broker, args.port, dry_run=args.dry_run)
    sim.connect()

    if args.step:
        input("按 Enter 开始发送模拟数据...")

    # ── 事件生成 ──
    seq = 0
    v_current = args.v0

    def step_wait(desc):
        nonlocal seq
        seq += 1
        if args.step:
            input(f"\n[{seq}/{total_events}] {desc} — 按 Enter 发送")
        else:
            print(f"\n[{seq}/{total_events}] {desc}")

    def send_pair(gate_id, v_theory, label):
        """Send two遮光条 events for one pass. Returns pair average speed."""
        v_a = max(noisy_speed(v_theory, args.noise), 0.001)
        sim.publish_gate_event(gate_id, v_a,
                               noisy_dt(speed_to_dt_ms(v_a), args.noise),
                               label=f"{label} α")
        time.sleep(args.gap_ms / 1000.0)

        v_b = max(noisy_speed(v_theory, args.noise), 0.001)
        sim.publish_gate_event(gate_id, v_b,
                               noisy_dt(speed_to_dt_ms(v_b), args.noise),
                               label=f"{label} β")
        return (v_a + v_b) / 2.0

    measured_passes = []  # list of (gate, speed, direction_theory)

    for hc in range(half_cycles):
        going_right = (hc % 2 == 0)

        if going_right:
            step_wait(f"半周期 {hc} (→): Gate 0 α (遮光条)")
            v0_pair = send_pair(0, v_current, "→ Gate0")
            step_wait(f"半周期 {hc} (→): Gate 0 β (遮光条)")
            measured_passes.append((0, v0_pair, +1))

            time.sleep(args.gate_gap_ms / 1000.0)

            step_wait(f"半周期 {hc} (→): Gate 1 α (遮光条)")
            v1_pair = send_pair(1, v_current, "→ Gate1")
            step_wait(f"半周期 {hc} (→): Gate 1 β (遮光条)")
            measured_passes.append((1, v1_pair, +1))

            v_current *= args.e_right  # 右端反弹
        else:
            step_wait(f"半周期 {hc} (←): Gate 1 α (遮光条)")
            v1_pair = send_pair(1, v_current, "← Gate1")
            step_wait(f"半周期 {hc} (←): Gate 1 β (遮光条)")
            measured_passes.append((1, v1_pair, -1))

            time.sleep(args.gate_gap_ms / 1000.0)

            step_wait(f"半周期 {hc} (←): Gate 0 α (遮光条)")
            v0_pair = send_pair(0, v_current, "← Gate0")
            step_wait(f"半周期 {hc} (←): Gate 0 β (遮光条)")
            measured_passes.append((0, v0_pair, -1))

            v_current *= args.e_left  # 左端反弹

    # ── 结果摘要 ──
    print()
    print("=" * 60)
    print("  实验数据发送完成！")
    print("=" * 60)
    print(f"  共 {len(measured_passes)} 次通过 ({total_events} 条 MQTT 消息)")
    print()

    print("  测量速度序列:")
    for i, (g, v, d) in enumerate(measured_passes):
        arrow = "→" if d > 0 else "←"
        print(f"    pass {i:2d}: Gate {g}  v = {v:.3f} m/s  {arrow}")

    # 反弹分析
    print()
    print("  反弹分析 (host 端自动计算):")
    bounce_idx = 1
    e_r_values = []
    e_l_values = []
    for i in range(1, len(measured_passes)):
        g_prev, v_prev, _ = measured_passes[i-1]
        g_cur, v_cur, _ = measured_passes[i]
        if g_prev == g_cur:
            e_measured = v_cur / v_prev if v_prev > 1e-15 else 0
            label = f"右端#{bounce_idx}" if g_cur == 1 else f"左端#{bounce_idx}"
            theory_e = args.e_right if g_cur == 1 else args.e_left
            print(f"    {label}: v_before={v_prev:.3f} v_after={v_cur:.3f}  e={e_measured:.4f}  (理论: {theory_e:.2f})")
            bounce_idx += 1
            if g_cur == 1:
                e_r_values.append(e_measured)
            else:
                e_l_values.append(e_measured)

    if e_r_values:
        avg_er = sum(e_r_values) / len(e_r_values)
        print(f"    e_right (Gate 1, 平均) = {avg_er:.4f}  (理论: {args.e_right:.2f})")
    if e_l_values:
        avg_el = sum(e_l_values) / len(e_l_values)
        print(f"    e_left (Gate 0, 平均)  = {avg_el:.4f}  (理论: {args.e_left:.2f})")

    print()
    print("  提示: 方向自动推断 (默认首次为 →)，如需翻转使用前端「⇄ 翻转方向」按钮")

    sim.disconnect()


if __name__ == "__main__":
    main()
