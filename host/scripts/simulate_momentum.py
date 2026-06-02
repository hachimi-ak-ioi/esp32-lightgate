#!/usr/bin/env python3
"""
LightGate 动量守恒实验 — 测试数据模拟器

物理模型（一维完全弹性碰撞，两体均可运动）:
  v₁' = (m₁−m₂)/(m₁+m₂)·v₁ + 2·m₂/(m₁+m₂)·v₂
  v₂' = 2·m₁/(m₁+m₂)·v₁ + (m₂−m₁)/(m₁+m₂)·v₂

事件时序（真实实验流程）:
  m₁,m₂ 同时释放 → 各通过对应光电门 → 碰撞 → 反弹各通过光电门

依赖: pip install paho-mqtt
"""

import argparse
import random
import sys
import time

from _common import (
    Simulator, gauss_noise, noisy_dt, noisy_speed, speed_to_dt_ms, topic,
)


# ── 物理计算 ─────────────────────────────────────────────────────────

def elastic_collision(m1: float, m2: float, v1: float, v2: float) -> tuple[float, float]:
    """
    一维完全弹性碰撞。两体均可有初速度，返回碰后速度 (v₁', v₂')。
    """
    total = m1 + m2
    v1p = (m1 - m2) / total * v1 + 2.0 * m2 / total * v2
    v2p = 2.0 * m1 / total * v1 + (m2 - m1) / total * v2
    return v1p, v2p


# ── 主流程 ───────────────────────────────────────────────────────────

def main():
    parser = argparse.ArgumentParser(
        description="LightGate 动量守恒实验 - MQTT 测试数据模拟器",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="""
示例:
  # 默认参数 (m₁=m₂=150g, 各 0.5m/s 相向释放)
  %(prog)s

  # 不等质量弹性碰撞
  %(prog)s --m1 200 --m2 100 --v1 0.6 --v2 0.4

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
                        help="m₁ 碰前速度大小 (m/s, 默认: 0.5)")
    parser.add_argument("--v2", type=float, default=0.500,
                        help="m₂ 碰前速度大小 (m/s, 默认: 0.5, 从对面释放)")
    parser.add_argument("--noise", type=float, default=3.0,
                        help="测量噪声 σ (标称速度的百分比, 默认: 3%%)")
    parser.add_argument("--gap-ms", type=int, default=120,
                        help="两遮光条间隔 (ms, 默认: 120, 须 < 500)")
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
    if args.v1 <= 0 or args.v2 <= 0:
        print("❌ 速度必须 > 0", file=sys.stderr); sys.exit(1)
    if args.noise < 0:
        print("❌ 噪声百分比不能为负", file=sys.stderr); sys.exit(1)

    if args.seed is not None:
        random.seed(args.seed)

    # ── 计算碰撞理论值 ──
    m1_kg = args.m1 / 1000.0
    m2_kg = args.m2 / 1000.0
    v1 = args.v1
    v2 = args.v2
    v2_neg = -args.v2

    v1p_theory, v2p_theory = elastic_collision(m1_kg, m2_kg, v1, v2_neg)

    p_before = m1_kg * v1 + m2_kg * v2_neg
    p_after_theory = m1_kg * v1p_theory + m2_kg * v2p_theory
    p_diff_theory = abs(p_before - p_after_theory) / abs(p_before) * 100.0 if abs(p_before) > 1e-12 else 0.0

    sign_v1p = -1 if v1p_theory < 0 else 1
    sign_v2p = -1 if v2p_theory < 0 else 1

    print("=" * 60)
    print("  LightGate 动量守恒实验 — 测试数据模拟器")
    print("=" * 60)
    print(f"  配置: m₁={args.m1:.0f}g ({m1_kg:.3f}kg)  "
          f"m₂={args.m2:.0f}g ({m2_kg:.3f}kg)")
    print()
    print(f"  碰前 (相向释放):")
    print(f"    v₁ = {v1:.3f} m/s (→ Gate0)     v₂ = {v2:.3f} m/s (→ Gate1)")
    print(f"  碰后 (反弹):")
    print(f"    v₁'= {v1p_theory:+.3f} m/s       v₂'= {v2p_theory:+.3f} m/s")
    print()
    print(f"  碰前动量 p  = {p_before:.4f} kg·m/s")
    print(f"  碰后理想 p' = {p_after_theory:.4f} kg·m/s  (Δ={p_diff_theory:.2e}%)")
    print(f"  测量噪声 σ  = {args.noise:.1f}%")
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
            input(f"\n[{seq}/8] {event_desc} — 按 Enter 发送")
        else:
            print(f"\n[{seq}/8] {event_desc}")

    # ── Event 1-2: m₁ 碰前通过 Gate 0 → V1 ──
    step_wait("m₁ 碰前: 遮光条 α 通过 Gate 0")
    v1a = max(noisy_speed(v1, args.noise), 0.001)
    sim.publish_gate_event(0, v1a, noisy_dt(speed_to_dt_ms(v1a), args.noise), label="m₁ α")
    time.sleep(args.gap_ms / 1000.0)

    step_wait("m₁ 碰前: 遮光条 β 通过 Gate 0")
    v1b = max(noisy_speed(v1, args.noise), 0.001)
    sim.publish_gate_event(0, v1b, noisy_dt(speed_to_dt_ms(v1b), args.noise), label="m₁ β")
    v1_pair = (v1a + v1b) / 2.0
    print(f"  → v₁ ≈ {v1_pair:.3f} m/s  (α={v1a:.3f}, β={v1b:.3f})")

    time.sleep(0.3)

    # ── Event 3-4: m₂ 碰前通过 Gate 1 → V2 ──
    step_wait("m₂ 碰前: 遮光条 α 通过 Gate 1")
    v2a = max(noisy_speed(v2, args.noise), 0.001)
    sim.publish_gate_event(1, v2a, noisy_dt(speed_to_dt_ms(v2a), args.noise), label="m₂ α")
    time.sleep(args.gap_ms / 1000.0)

    step_wait("m₂ 碰前: 遮光条 β 通过 Gate 1")
    v2b = max(noisy_speed(v2, args.noise), 0.001)
    sim.publish_gate_event(1, v2b, noisy_dt(speed_to_dt_ms(v2b), args.noise), label="m₂ β")
    v2_pair = (v2a + v2b) / 2.0
    print(f"  → v₂ ≈ {v2_pair:.3f} m/s  (α={v2a:.3f}, β={v2b:.3f})")

    # ── 碰撞 ──
    time.sleep(1.0)
    if args.step:
        input("[碰撞] 两滑块碰撞 — 按 Enter 继续")
    else:
        print("\n[碰撞] 两滑块弹性碰撞...")

    # ── Event 5-6: m₁ 碰后反弹通过 Gate 0 → V1P ──
    step_wait("m₁ 碰后: 遮光条 α 通过 Gate 0 (反弹)")
    v1pa = max(noisy_speed(abs(v1p_theory), args.noise), 0.001)
    sim.publish_gate_event(0, v1pa, noisy_dt(speed_to_dt_ms(v1pa), args.noise), label="m₁' α")
    time.sleep(args.gap_ms / 1000.0)

    step_wait("m₁ 碰后: 遮光条 β 通过 Gate 0 (反弹)")
    v1pb = max(noisy_speed(abs(v1p_theory), args.noise), 0.001)
    sim.publish_gate_event(0, v1pb, noisy_dt(speed_to_dt_ms(v1pb), args.noise), label="m₁' β")
    v1p_pair = (v1pa + v1pb) / 2.0
    print(f"  → v₁'≈ {v1p_pair:.3f} m/s  (α={v1pa:.3f}, β={v1pb:.3f})")

    time.sleep(0.3)

    # ── Event 7-8: m₂ 碰后反弹通过 Gate 1 → V2P ──
    step_wait("m₂ 碰后: 遮光条 α 通过 Gate 1 (反弹)")
    v2pa = max(noisy_speed(abs(v2p_theory), args.noise), 0.001)
    sim.publish_gate_event(1, v2pa, noisy_dt(speed_to_dt_ms(v2pa), args.noise), label="m₂' α")
    time.sleep(args.gap_ms / 1000.0)

    step_wait("m₂ 碰后: 遮光条 β 通过 Gate 1 (反弹)")
    v2pb = max(noisy_speed(abs(v2p_theory), args.noise), 0.001)
    sim.publish_gate_event(1, v2pb, noisy_dt(speed_to_dt_ms(v2pb), args.noise), label="m₂' β")
    v2p_pair = (v2pa + v2pb) / 2.0
    print(f"  → v₂'≈ {v2p_pair:.3f} m/s  (α={v2pa:.3f}, β={v2pb:.3f})")

    print()
    print("=" * 60)
    print("  实验数据发送完成！")
    print("=" * 60)
    print()
    print("  配对后速度 (含噪声):")
    print(f"    v₁  = {v1_pair:.3f} m/s  (理论: {v1:.3f})")
    print(f"    v₁' = {v1p_pair:.3f} m/s  (理论: {abs(v1p_theory):.3f})")
    print(f"    v₂  = {v2_pair:.3f} m/s  (理论: {v2:.3f})")
    print(f"    v₂' = {v2p_pair:.3f} m/s  (理论: {abs(v2p_theory):.3f})")
    print()
    print("  动量验证 (含测量噪声):")
    pb_measured = m1_kg * v1_pair - m2_kg * v2_pair
    pa_measured = m1_kg * v1p_pair * sign_v1p + m2_kg * v2p_pair * sign_v2p
    err = abs(pb_measured - pa_measured) / abs(pb_measured) * 100.0 if abs(pb_measured) > 1e-12 else None
    d_p = abs(pb_measured - pa_measured)
    print(f"    p_前 = {pb_measured:.4f} kg·m/s")
    print(f"    p_后 = {pa_measured:.4f} kg·m/s")
    if err is not None:
        print(f"    相对误差 ≈ {err:.2f}%  (噪声)")
    else:
        print(f"    |Δp| = {d_p:.4f} kg·m/s  (噪声, p_前≈0)")
    print()
    print("  提示:")
    if v1p_theory < 0:
        print("    ⚠ v₁' 理论为负 (反弹), 请在 UI 中点 v₁' 旁的 [±] 切换为 −")
    if v2p_theory < 0:
        print("    ⚠ v₂' 理论为负 (反弹), 请在 UI 中点 v₂' 旁的 [±] 切换为 −")

    sim.disconnect()


if __name__ == "__main__":
    main()
