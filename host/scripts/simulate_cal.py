#!/usr/bin/env python3
"""
LightGate 校准测试数据模拟器

两种模式:
  Mode A (文件直写): 生成 data/runs/*_cal.json, 用户在 calibrate.html 加载
  Mode B (MQTT 交互): 逐高度 MQTT 发 dt+speed, 用户 UI 手动 ready/confirm

依赖: pip install paho-mqtt (仅 Mode B)
"""

import argparse
import json
import os
import random
import sys
import time
from datetime import datetime

from _common import (
    Simulator, gauss_noise, noisy_dt, speed_to_dt_ms,
)


# ── 校准模型 ─────────────────────────────────────────────────────────

def calibrate_dt_meas(l_eff_um: float, tau_offset_ns: float,
                      v_true_ms: float, noise_pct: float) -> tuple[float, float]:
    """
    给定真实速度和校准参数，生成带噪声的 (dt_meas_us, v_meas_ms)。

    模型: dt_meas = L_eff / v_true + tau_offset + noise

    ESP32 calibration::apply():
      speed_mm_s = l_eff_um * 1e6 / (dt_us * 1000 − tau_offset_ns)
    反向求解:
      dt_meas_us = l_eff_um / v_true_ms + tau_offset_ns / 1000
    """
    dt_theory_us = l_eff_um / v_true_ms + tau_offset_ns / 1000.0
    dt_meas_us = max(noisy_dt(dt_theory_us / 1000.0, noise_pct) * 1000.0, 10.0)

    # 测量速度反算: v_meas = L_eff / (dt_meas − tau_offset/1000)
    v_meas_ms = l_eff_um / (dt_meas_us - tau_offset_ns / 1000.0)

    return dt_meas_us, v_meas_ms


def v_true_from_height(h_mm: float, g: float = 9.81) -> float:
    """自由落体真实速度 (m/s): v = √(2gh/1000)"""
    return (2.0 * g * h_mm / 1000.0) ** 0.5


# ── Mode A: 生成 run JSON 文件 ──────────────────────────────────────

def mode_a(args):
    """直接生成 fits run JSON 文件，无需 MQTT。"""
    heights = [h for h in args.heights]

    # 创建数据点
    points = []
    print(f"\n{'#':<4} {'h(mm)':<8} {'v_true(m/s)':<12} {'dt_meas(us)':<12} {'v_meas(m/s)':<12} "
          f"{'残差(us)':<10}")

    for i, h in enumerate(heights):
        v_true = v_true_from_height(h)
        dt_us, v_meas = calibrate_dt_meas(args.l_eff_um, args.tau_offset_ns,
                                          v_true, args.noise)

        points.append({
            "h_mm": h,
            "v_true_ms": v_true,
            "dt_meas_us": dt_us,
            "v_meas_ms": v_meas,
        })

        print(f"{i + 1:<4} {h:<8} {v_true:<12.3f} {dt_us:<12.1f} {v_meas:<12.3f} "
              f"{'--':<10}")

    return points


# ── Mode B: MQTT 交互 ───────────────────────────────────────────────

def mode_b(args):
    """逐高度发送 MQTT 消息，用户 UI 手动 ready/confirm。"""
    heights = [h for h in args.heights]
    gate = args.gate

    sim = Simulator(args.broker, args.port, dry_run=False)
    sim.connect()

    if not args.step:
        input("\n请打开 calibrate.html, 选择 gate, 然后按 Enter 开始...")

    for i, h in enumerate(heights):
        v_true = v_true_from_height(h)
        dt_us, v_meas = calibrate_dt_meas(args.l_eff_um, args.tau_offset_ns,
                                          v_true, args.noise)
        # dt 以 ms 为单位发送 (ESP32 speed_actor 行为)
        dt_ms = dt_us / 1000.0

        print(f"\n{'─' * 50}")
        print(f"[{i + 1}/{len(heights)}] h={h}mm  v_true={v_true:.3f}m/s")
        print(f"  → dt={dt_us:.1f}us ({dt_ms:.3f}ms)  v_meas={v_meas:.3f}m/s")
        print(f"{'─' * 50}")

        if args.step:
            input("  1) 在 UI 中输 h 点 [就绪], 按 Enter → 发送 MQTT 数据...")
        else:
            print(f"  1) 请在 UI 中输入 h={h}mm 并点击 [就绪]")
            input("     就绪后按 Enter → 发送 MQTT 数据...")

        # 仿真: 物块通过光电门 → 发 dt/state → speed/state
        sim.publish_gate_event(gate, v_meas, dt_ms, label=f"h={h}mm")

        if args.step:
            input("  2) 在 UI 中点 [确认] 或 [丢弃], 按 Enter 继续...")
        else:
            input("  2) 请在 UI 中点 [确认] 或 [丢弃], 然后按 Enter 继续...")

    print("\n" + "=" * 50)
    print("全部数据点发送完成！请在 UI 中点 [拟合] 查看结果。")
    sim.disconnect()


# ── 主入口 ───────────────────────────────────────────────────────────

def main():
    parser = argparse.ArgumentParser(
        description="LightGate 校准测试数据模拟器",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="""
示例:
  # Mode A — 生成 run JSON (直接加载验证拟合)
  %(prog)s --gate 0 --heights 100,200,300,400,500

  # Mode A + 指定校准参数
  %(prog)s --gate 1 --heights 100,200,300,400,500 \
    --l-eff-um 10200 --tau-offset-ns -120

  # Mode B — MQTT 交互测试采集流程
  %(prog)s --gate 0 --heights 150,250,350 \
    --broker 192.168.137.1 --interactive
        """,
    )
    # 通用
    parser.add_argument("--gate", type=int, default=0,
                        help="校准的 gate (0 或 1, 默认: 0)")
    parser.add_argument("--heights", type=str, default="100,200,300,400,500",
                        help="下落高度列表 (mm, 逗号分隔, 默认: 100,200,300,400,500)")
    parser.add_argument("--l-eff-um", type=float, default=10200.0,
                        help="模拟的真实 L_eff (um, 默认: 10200)")
    parser.add_argument("--tau-offset-ns", type=float, default=-120.0,
                        help="模拟的真实 tau_offset (ns, 默认: -120)")
    parser.add_argument("--noise", type=float, default=2.0,
                        help="测量噪声 σ (dt 的百分比, 默认: 2%%)")
    parser.add_argument("--seed", type=int, default=None,
                        help="随机种子 (可复现)")

    # Mode B 专用
    parser.add_argument("--interactive", action="store_true",
                        help="启用 Mode B (MQTT 交互, 否则 Mode A 生成文件)")
    parser.add_argument("--broker", default="192.168.137.1",
                        help="MQTT broker 地址 (默认: 192.168.137.1)")
    parser.add_argument("--port", type=int, default=1883,
                        help="MQTT broker 端口 (默认: 1883)")
    parser.add_argument("--step", action="store_true",
                        help="Mode B: 每步按键确认 (更细粒度控制)")

    args = parser.parse_args()

    if args.gate not in (0, 1):
        print("❌ --gate 必须为 0 或 1", file=sys.stderr); sys.exit(1)

    try:
        args.heights = [float(h.strip()) for h in args.heights.split(",") if h.strip()]
    except ValueError:
        print("❌ --heights 格式错误, 应为逗号分隔数字", file=sys.stderr); sys.exit(1)
    if len(args.heights) < 2:
        print("❌ 至少需要 2 个高度", file=sys.stderr); sys.exit(1)
    if any(h <= 0 for h in args.heights):
        print("❌ 高度必须为正数", file=sys.stderr); sys.exit(1)
    if args.noise < 0:
        print("❌ 噪声百分比不能为负", file=sys.stderr); sys.exit(1)

    if args.seed is not None:
        random.seed(args.seed)

    print("=" * 60)
    print("  LightGate 校准测试数据模拟器")
    print("=" * 60)
    print(f"  模拟 Gate {args.gate}")
    print(f"  真实参数: L_eff={args.l_eff_um:.0f}um  "
          f"τ_offset={args.tau_offset_ns:.1f}ns")
    print(f"  测噪 σ={args.noise:.1f}%")
    print(f"  高度 ({len(args.heights)}): "
          f"{', '.join(str(int(h)) for h in args.heights)}mm")
    print()

    if args.interactive:
        mode_b(args)
    else:
        points = mode_a(args)
        # ── 写入 run JSON ──
        now = datetime.now().strftime("%Y-%m-%d_%H%M%S")
        fn = f"{now}_gate{args.gate}_cal.json"
        path = os.path.join("data", "runs", fn)

        run = {
            "timestamp": now,
            "gate": args.gate,
            "data_points": points,
            "result": {
                "l_eff_um": args.l_eff_um,
                "tau_offset_ns": args.tau_offset_ns,
                "r_squared": 1.0,
                "residuals_us": [0.0] * len(points),
            },
        }

        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            json.dump(run, f, indent=2)

        print(f"\n✅ 已保存: {path}")
        print("   在 calibrate.html 的'历史校准'区点击加载即可查看拟合结果。")


if __name__ == "__main__":
    main()
