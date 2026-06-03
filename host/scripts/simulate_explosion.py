#!/usr/bin/env python3
"""
LightGate 爆炸分离实验 — 测试数据模拟器

物理模型（动量守恒，初始静止）:
  两滑块初始静止 (p=0)，弹簧释放后反向弹开。
  m₁·v₁ + m₂·v₂ = 0  →  v₂ = -(m₁/m₂)·v₁

事件时序:
  弹簧释放 → m₁ 通过 Gate 0, m₂ 通过 Gate 1（各两个遮光条配对）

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
        description="LightGate 爆炸分离实验 - MQTT 测试数据模拟器",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="""
示例:
  # 默认参数 (m₁=m₂=150g, v₁=0.5m/s)
  %(prog)s

  # 不等质量
  %(prog)s --m1 200 --m2 100 --v1 0.8

  # Gate 1 先触发
  %(prog)s --first-gate 1

  # dry-run
  %(prog)s --dry-run

  # 交互模式 (每步按回车)
  %(prog)s --step
        """,
    )
    parser.add_argument("--broker", default="192.168.137.1",
                        help="MQTT broker 地址 (默认: 192.168.137.1)")
    parser.add_argument("--port", type=int, default=1883,
                        help="MQTT broker 端口 (默认: 1883)")
    parser.add_argument("--m1", type=float, default=150.0,
                        help="滑块 m₁ 质量 (g, 默认: 150)")
    parser.add_argument("--m2", type=float, default=150.0,
                        help="滑块 m₂ 质量 (g, 默认: 150)")
    parser.add_argument("--v1", type=float, default=0.500,
                        help="m₁ 弹开后速度大小 (m/s, 默认: 0.5)"
                             " — v₂ 由动量守恒自动算出")
    parser.add_argument("--first-gate", type=int, default=0, choices=[0, 1],
                        help="哪个门先触发 (0 或 1, 默认: 0)")
    parser.add_argument("--gate-gap-ms", type=int, default=300,
                        help="两门之间时间间隔 (ms, 默认: 300)")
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
    # 动量守恒: m1*v1 + m2*v2 = 0 → v2 = -(m1/m2)*v1
    v2_theory = -(m1_kg / m2_kg) * v1

    ke1 = 0.5 * m1_kg * v1 * v1
    ke2 = 0.5 * m2_kg * v2_theory * v2_theory
    ke_total = ke1 + ke2
    velocity_ratio = v1 / abs(v2_theory)
    mass_ratio = m2_kg / m1_kg

    p_total_theory = m1_kg * v1 + m2_kg * v2_theory  # should be ~0

    # 确定哪个门对应哪个滑块
    gate_m1 = 0      # Gate 0 ↔ m1 (v1)
    gate_m2 = 1      # Gate 1 ↔ m2 (v2)
    first_gate = args.first_gate
    if first_gate == 0:
        first_label = "Gate 0 (m₁)"
        second_label = "Gate 1 (m₂)"
        first_gate_id, second_gate_id = 0, 1
        first_v_theory, second_v_theory = v1, abs(v2_theory)
        first_m_label, second_m_label = "m₁", "m₂"
    else:
        first_label = "Gate 1 (m₂)"
        second_label = "Gate 0 (m₁)"
        first_gate_id, second_gate_id = 1, 0
        first_v_theory, second_v_theory = abs(v2_theory), v1
        first_m_label, second_m_label = "m₂", "m₁"

    print("=" * 60)
    print("  LightGate 爆炸分离实验 — 测试数据模拟器")
    print("=" * 60)
    print(f"  配置: m₁={args.m1:.0f}g ({m1_kg:.3f}kg)  "
          f"m₂={args.m2:.0f}g ({m2_kg:.3f}kg)")
    print()
    print(f"  弹开速度 (弹簧释放):")
    print(f"    v₁ = {v1:+.3f} m/s (→ Gate 0)")
    print(f"    v₂ = {v2_theory:+.3f} m/s (→ Gate 1)")
    print()
    print(f"  动量验证:")
    print(f"    p_total (理论) = {p_total_theory:.2e} kg·m/s  (应 ≈ 0)")
    print(f"  动能分布:")
    print(f"    KE₁ = {ke1:.4f} J    KE₂ = {ke2:.4f} J    总计 = {ke_total:.4f} J")
    print(f"  速度比 |v₁|/|v₂| = {velocity_ratio:.3f}  ≈  m₂/m₁ = {mass_ratio:.3f}")
    print()
    print(f"  事件顺序: {first_label} 先触发 → 等 {args.gate_gap_ms}ms → {second_label} 后触发")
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
            input(f"\n[{seq}/4] {event_desc} — 按 Enter 发送")
        else:
            print(f"\n[{seq}/4] {event_desc}")

    # 存储配对结果
    results: dict[int, float] = {}

    def send_pair(gate_id: int, v_theory: float, m_label: str):
        """发送同一滑块的两个遮光条，返回配对平均速度。"""
        v_a = max(noisy_speed(v_theory, args.noise), 0.001)
        sim.publish_gate_event(gate_id, v_a,
                               noisy_dt(speed_to_dt_ms(v_a), args.noise),
                               label=f"{m_label} α")
        time.sleep(args.gap_ms / 1000.0)

        v_b = max(noisy_speed(v_theory, args.noise), 0.001)
        sim.publish_gate_event(gate_id, v_b,
                               noisy_dt(speed_to_dt_ms(v_b), args.noise),
                               label=f"{m_label} β")
        v_pair = (v_a + v_b) / 2.0
        v_name = "v₁" if gate_id == 0 else "v₂"
        print(f"  → {v_name} ≈ {v_pair:.3f} m/s  (α={v_a:.3f}, β={v_b:.3f})")
        results[gate_id] = v_pair
        return v_pair

    # ── 第一门 ──
    desc = f"{first_m_label} 弹开: 通过 {first_label}"
    step_wait(f"{first_m_label} 弹开: 遮光条 α 通过 {first_label}")
    send_pair(first_gate_id, first_v_theory, first_m_label)

    # ── 两门间隔 ──
    time.sleep(args.gate_gap_ms / 1000.0)
    if args.step:
        input(f"\n  [间隔 {args.gate_gap_ms}ms] {second_label} 即将触发 — 按 Enter")
    else:
        print(f"\n  --- {args.gate_gap_ms}ms 后 ---")

    # ── 第二门 ──
    step_wait(f"{second_m_label} 弹开: 遮光条 α 通过 {second_label}")
    send_pair(second_gate_id, second_v_theory, second_m_label)

    # ── 结果摘要 ──
    v1_pair = results.get(0, 0.0)
    v2_pair = results.get(1, 0.0)

    # 测得的动量（需要符号：v2 是反方向的）
    p_measured = m1_kg * v1_pair + m2_kg * (-v2_pair)
    vr_measured = v1_pair / v2_pair if v2_pair > 1e-12 else None
    mr = m2_kg / m1_kg
    ratio_err = abs(vr_measured - mr) / mr * 100.0 if vr_measured and mr > 1e-15 else None

    ke1_measured = 0.5 * m1_kg * v1_pair * v1_pair
    ke2_measured = 0.5 * m2_kg * v2_pair * v2_pair
    ke_total_measured = ke1_measured + ke2_measured

    print()
    print("=" * 60)
    print("  实验数据发送完成！")
    print("=" * 60)
    print()
    print("  配对后速度 (含噪声):")
    print(f"    v₁ = {v1_pair:.3f} m/s  (理论: {v1:.3f})")
    print(f"    v₂ = {v2_pair:.3f} m/s  (理论: {abs(v2_theory):.3f})")
    print()
    print("  动量验证 (含测量噪声):")
    print(f"    p_total (测得) = {p_measured:.4f} kg·m/s  (理论: 0)")
    abs_p = abs(p_measured)
    if abs_p < 0.01:
        print(f"    ✓ 动量守恒良好 (|p| = {abs_p:.4f})")
    elif abs_p < 0.05:
        print(f"    ⚠ 动量偏差可接受 (|p| = {abs_p:.4f})")
    else:
        print(f"    ✗ 动量偏差较大 (|p| = {abs_p:.4f})")
    print()
    print("  动能分布:")
    print(f"    KE₁ = {ke1_measured:.4f} J  (理论: {ke1:.4f})")
    print(f"    KE₂ = {ke2_measured:.4f} J  (理论: {ke2:.4f})")
    print(f"    KE_total = {ke_total_measured:.4f} J")
    print()
    print("  速度比验证:")
    if vr_measured:
        print(f"    |v₁|/|v₂| = {vr_measured:.3f}  (测得)  vs  m₂/m₁ = {mr:.3f}")
        if ratio_err is not None:
            print(f"    偏差 = {ratio_err:.2f}%")
    print()
    print("  提示:")
    print("    ⚠ v₂ 方向与 v₁ 相反，请在 UI 中点击 v₂ 旁的 [+] 切换为 [−]")

    sim.disconnect()


if __name__ == "__main__":
    main()
