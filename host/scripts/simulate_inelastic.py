#!/usr/bin/env python3
"""
LightGate 完全非弹性碰撞实验 — 测试数据模拟器

物理模型（碰后粘合）:
  A (m₁) 以 v₁ 运动，B (m₂) 静止。
  碰撞后粘合，共同速度 v_after = m₁/(m₁+m₂) · v₁

事件时序:
  A 通过 Gate 0 (碰前) → 碰撞粘合 → 粘合体 A+B 通过 Gate 1 (碰后)
  Gate 1 产生两对测量: A 遮光条对 + B 遮光条对 (自带冗余验证)

依赖: pip install paho-mqtt
"""

import argparse
import random
import sys
import time

from _common import (
    Simulator, gauss_noise, noisy_dt, noisy_speed, speed_to_dt_ms, topic,
)


def main():
    parser = argparse.ArgumentParser(
        description="LightGate 完全非弹性碰撞实验 - MQTT 测试数据模拟器",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="""
示例:
  # 默认参数 (等质量, v₁=0.5m/s)
  %(prog)s

  # 不等质量
  %(prog)s --m1 200 --m2 100 --v1 0.8

  # dry-run
  %(prog)s --dry-run

  # 交互模式
  %(prog)s --step
        """,
    )
    parser.add_argument("--broker", default="192.168.137.1",
                        help="MQTT broker 地址 (默认: 192.168.137.1)")
    parser.add_argument("--port", type=int, default=1883,
                        help="MQTT broker 端口 (默认: 1883)")
    parser.add_argument("--m1", type=float, default=150.0,
                        help="滑块 A 质量 (g, 默认: 150)")
    parser.add_argument("--m2", type=float, default=150.0,
                        help="滑块 B 质量 (g, 默认: 150)")
    parser.add_argument("--v1", type=float, default=0.500,
                        help="A 碰前速度大小 (m/s, 默认: 0.5)")
    parser.add_argument("--noise", type=float, default=3.0,
                        help="测量噪声 sigma (标称速度的%%, 默认: 3)")
    parser.add_argument("--gap-ms", type=int, default=120,
                        help="两遮光条间隔 (ms, 默认: 120, 须 < 500)")
    parser.add_argument("--gate-gap-ms", type=int, default=500,
                        help="Gate 0 到 Gate 1 的时间间隔 (ms, 默认: 500)")
    parser.add_argument("--after-gap-ms", type=int, default=80,
                        help="Gate 1 上 A 遮光条结束到 B 遮光条开始的间隔 (ms, 默认: 80)")
    parser.add_argument("--step", action="store_true",
                        help="交互模式: 每步按键确认后继续")
    parser.add_argument("--dry-run", action="store_true",
                        help="仅打印不发送 MQTT")
    parser.add_argument("--seed", type=int, default=None,
                        help="随机种子 (可复现)")

    args = parser.parse_args()

    if args.gap_ms >= 500:
        print("❌ --gap-ms 必须 < 500 (配对窗口)", file=sys.stderr); sys.exit(1)
    if args.after_gap_ms >= 500:
        print("❌ --after-gap-ms 必须 < 500 (配对窗口)", file=sys.stderr); sys.exit(1)
    if args.m1 <= 0 or args.m2 <= 0:
        print("❌ 质量必须 > 0", file=sys.stderr); sys.exit(1)
    if args.v1 <= 0:
        print("❌ v1 必须 > 0", file=sys.stderr); sys.exit(1)
    if args.noise < 0:
        print("❌ 噪声百分比不能为负", file=sys.stderr); sys.exit(1)

    if args.seed is not None:
        random.seed(args.seed)

    # ── 物理计算 ──
    m1_kg = args.m1 / 1000.0
    m2_kg = args.m2 / 1000.0
    v1 = args.v1

    # 动量守恒: m1·v1 = (m1+m2)·v_after
    v_after_theory = m1_kg / (m1_kg + m2_kg) * v1

    p_before = m1_kg * v1
    p_after_theory = (m1_kg + m2_kg) * v_after_theory
    ke_before = 0.5 * m1_kg * v1 * v1
    ke_after_theory = 0.5 * (m1_kg + m2_kg) * v_after_theory * v_after_theory
    ke_loss_pct = (ke_before - ke_after_theory) / ke_before * 100.0

    print("=" * 60)
    print("  LightGate 完全非弹性碰撞实验 — 测试数据模拟器")
    print("=" * 60)
    print(f"  配置: m₁={args.m1:.0f}g ({m1_kg:.3f}kg)  "
          f"m₂={args.m2:.0f}g ({m2_kg:.3f}kg)")
    print()
    print(f"  碰前: A 以 v₁ = {v1:.3f} m/s 通过 Gate 0")
    print(f"  碰后: 粘合体以 v_after = {v_after_theory:.3f} m/s 通过 Gate 1")
    print()
    print(f"  动量验证:")
    print(f"    p_before = {p_before:.4f} kg·m/s")
    print(f"    p_after  = {p_after_theory:.4f} kg·m/s  (理论)")
    print(f"    Δp = {abs(p_before - p_after_theory):.2e}  (应 ≈ 0)")
    print(f"  动能:")
    print(f"    KE_before = {ke_before:.4f} J")
    print(f"    KE_after  = {ke_after_theory:.4f} J")
    print(f"    KE 损失   = {ke_loss_pct:.1f}%")
    print()
    print(f"  事件时序:")
    print(f"    [1-2] A αβ → Gate 0 (间隔 {args.gap_ms}ms)")
    print(f"    [{args.gate_gap_ms}ms 碰撞+移动]")
    print(f"    [3-4] (A+B) A αβ → Gate 1 (间隔 {args.gap_ms}ms)")
    print(f"    [{args.after_gap_ms}ms 遮光条间距]")
    print(f"    [5-6] (A+B) B αβ → Gate 1 (间隔 {args.gap_ms}ms)")
    print(f"  测量噪声 σ = {args.noise:.1f}%")
    print(f"  MQTT broker  = {args.broker}:{args.port}")
    print()

    if args.dry_run:
        print("  [dry-run 模式 — 不会发送 MQTT 消息]")
    print()

    # ── 连接 MQTT ──
    sim = Simulator(args.broker, args.port, dry_run=args.dry_run)
    sim.connect()

    if args.step:
        input("按 Enter 开始发送模拟数据...")

    # ── 事件序列 ──────────────────────────────────────────────────
    seq = 0

    def step_wait(event_desc: str):
        nonlocal seq
        seq += 1
        if args.step:
            input(f"\n[{seq}/6] {event_desc} — 按 Enter 发送")
        else:
            print(f"\n[{seq}/6] {event_desc}")

    def send_pair(gate_id: int, v_theory: float, label: str):
        """Send two遮光条 for one slider, return pair average."""
        v_a = max(noisy_speed(v_theory, args.noise), 0.001)
        sim.publish_gate_event(gate_id, v_a,
                               noisy_dt(speed_to_dt_ms(v_a), args.noise),
                               label=f"{label} α")
        time.sleep(args.gap_ms / 1000.0)

        v_b = max(noisy_speed(v_theory, args.noise), 0.001)
        sim.publish_gate_event(gate_id, v_b,
                               noisy_dt(speed_to_dt_ms(v_b), args.noise),
                               label=f"{label} β")
        v_pair = (v_a + v_b) / 2.0
        return v_pair

    # ── Steps 1-2: A 碰前通过 Gate 0 → v₁ ──
    step_wait("A 碰前: 遮光条 α 通过 Gate 0")
    v1_pair = send_pair(0, v1, "A")
    print(f"  → v₁ ≈ {v1_pair:.3f} m/s")

    # ── 碰撞延迟 ──
    time.sleep(args.gate_gap_ms / 1000.0)
    if args.step:
        input(f"\n  [碰撞+移动 {args.gate_gap_ms}ms] 粘合体到达 Gate 1 — 按 Enter")
    else:
        print(f"\n  --- {args.gate_gap_ms}ms 后: 碰撞粘合，到达 Gate 1 ---")

    # ── Steps 3-4: 粘合体 A 遮光条 → Gate 1 → v_after_a ──
    step_wait("粘合体 (A+B): A 遮光条 α 通过 Gate 1")
    va_pair = send_pair(1, v_after_theory, "A'")
    print(f"  → v_after_a ≈ {va_pair:.3f} m/s")

    # ── 遮光条间距 ──
    time.sleep(args.after_gap_ms / 1000.0)
    if args.step:
        input(f"\n  [遮光条间距 {args.after_gap_ms}ms] B 遮光条到达 Gate 1 — 按 Enter")
    else:
        print(f"\n  --- {args.after_gap_ms}ms 后: B 遮光条到达 Gate 1 ---")

    # ── Steps 5-6: 粘合体 B 遮光条 → Gate 1 → v_after_b ──
    step_wait("粘合体 (A+B): B 遮光条 α 通过 Gate 1")
    vb_pair = send_pair(1, v_after_theory, "B'")
    print(f"  → v_after_b ≈ {vb_pair:.3f} m/s")

    # ── 结果摘要 ──
    v_after_avg = (va_pair + vb_pair) / 2.0
    pb_measured = m1_kg * v1_pair
    pa_measured = (m1_kg + m2_kg) * v_after_avg
    err = abs(pb_measured - pa_measured) / abs(pb_measured) * 100.0 if abs(pb_measured) > 1e-12 else None
    ke_b_measured = 0.5 * m1_kg * v1_pair * v1_pair
    ke_a_measured = 0.5 * (m1_kg + m2_kg) * v_after_avg * v_after_avg
    ke_loss_measured = (ke_b_measured - ke_a_measured) / ke_b_measured * 100.0 if ke_b_measured > 1e-15 else None
    consistency = abs(va_pair - vb_pair) / v_after_avg * 100.0 if v_after_avg > 1e-15 else None

    print()
    print("=" * 60)
    print("  实验数据发送完成！")
    print("=" * 60)
    print()
    print("  配对后速度 (含噪声):")
    print(f"    v₁        = {v1_pair:.3f} m/s  (理论: {v1:.3f})")
    print(f"    v_after_a (A'遮光条) = {va_pair:.3f} m/s  (理论: {v_after_theory:.3f})")
    print(f"    v_after_b (B'遮光条) = {vb_pair:.3f} m/s  (理论: {v_after_theory:.3f})")
    print(f"    v_after (平均)       = {v_after_avg:.3f} m/s")
    print()
    print("  动量验证 (含测量噪声):")
    print(f"    p_before = {pb_measured:.4f} kg·m/s")
    print(f"    p_after  = {pa_measured:.4f} kg·m/s")
    if err is not None:
        if err <= 5:
            print(f"    ✓ 误差 = {err:.2f}%  — 动量守恒良好")
        elif err <= 10:
            print(f"    ⚠ 误差 = {err:.2f}%  — 可接受")
        else:
            print(f"    ✗ 误差 = {err:.2f}%  — 偏差较大")
    print()
    print("  动能损失:")
    print(f"    KE_before = {ke_b_measured:.4f} J")
    print(f"    KE_after  = {ke_a_measured:.4f} J")
    if ke_loss_measured is not None:
        print(f"    KE 损失   = {ke_loss_measured:.1f}%  (理论: {ke_loss_pct:.1f}%)")
    print()
    print("  一致性检查 (v_after_a vs v_after_b):")
    if consistency is not None:
        if consistency < 2:
            print(f"    ✓ 一致 — 差异 {consistency:.2f}%")
        elif consistency < 5:
            print(f"    ⚠ 可接受 — 差异 {consistency:.2f}%")
        else:
            print(f"    ✗ 偏差较大 — 差异 {consistency:.2f}%")
    print()
    print("  提示: 碰后方向与碰前一致，无需切换符号")

    sim.disconnect()


if __name__ == "__main__":
    main()
