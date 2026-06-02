#!/usr/bin/env python3
"""
LightGate 动量守恒实验 — 测试数据模拟器

向 MQTT broker 发送模拟的光电门测速数据，遵循真实的弹性碰撞动量守恒
物理规律，并加入可配置的随机测量噪声。用于在没有真实 ESP32 硬件时
测试 host 端的动量守恒实验 UI。

数据流:
  m₁ 滑块 (Gate 0):  遮光条 α,β → 配对得 v₁  → 碰撞 → 遮光条 α,β → 配对得 v₁'
  m₂ 滑块 (Gate 1):  静止 (v₂=0)             → 碰撞 → 遮光条 α,β → 配对得 v₂'

弹性碰撞公式 (完全弹性):
  v₁' = (m₁ - m₂)/(m₁ + m₂) · v₁
  v₂' = 2·m₁/(m₁ + m₂) · v₁

MQTT 协议匹配 ESP32 固件:
  - 先发 dt/state (ms), 再发 speed/state (m/s)
  - topic 前缀: homeassistant/sensor/lightgate-a3f1/
  - QoS 0 (AtMostOnce)

依赖: pip install paho-mqtt
"""

import argparse
import random
import sys
import time

# paho-mqtt 仅在非 dry-run 模式下才需要
_mqtt = None


def _get_mqtt():
    global _mqtt
    if _mqtt is None:
        try:
            import paho.mqtt.client as _mqtt_mod
            _mqtt = _mqtt_mod
        except ImportError:
            print("请安装 paho-mqtt: pip install paho-mqtt", file=sys.stderr)
            sys.exit(1)
    return _mqtt

# ── MQTT 常量 (与 ESP32 固件一致) ─────────────────────────────────────
DEVICE_NONCE = "a3f1"
TOPIC_PREFIX = f"homeassistant/sensor/lightgate-{DEVICE_NONCE}"
QOS = 0

# 校准默认值 (L_eff = 10mm, tau = 0)
L_EFF_MM = 10.0  # 有效遮光条宽度


def topic(gate: int, suffix: str) -> str:
    """构建 MQTT topic."""
    return f"{TOPIC_PREFIX}/gate{gate}/{suffix}"


# ── 物理计算 ─────────────────────────────────────────────────────────
def elastic_collision(m1: float, m2: float, v1: float) -> tuple[float, float]:
    """
    完全弹性碰撞计算。

    Returns:
        (v1_prime, v2_prime) — 碰撞后两滑块的速度 (m/s)
    """
    v1p = (m1 - m2) / (m1 + m2) * v1
    v2p = 2.0 * m1 / (m1 + m2) * v1
    return v1p, v2p


def speed_to_dt_ms(speed_ms: float) -> float:
    """
    将校准后速度 (m/s) 反算为原始 dt (ms)。

    ESP32 speed_actor: speed_mm_s = L_eff_um * 1e6 / (dt_us * 1000)
    反解: dt_us = L_eff_um * 1000 / speed_mm_s
          dt_ms = dt_us / 1000 = L_eff_um / (1000 * speed_mm_s)
                = L_eff_mm / speed_mm_s * 1000
                = L_eff_mm / (speed_ms * 1000) * 1000
                = L_eff_mm / speed_ms
    """
    if speed_ms <= 0:
        return 0.0
    return L_EFF_MM / speed_ms


def gauss_noise(sigma: float) -> float:
    """均值为 0、标准差为 sigma 的高斯噪声 (Box-Muller)."""
    u1 = random.random()
    u2 = random.random()
    # 避免 log(0)
    while u1 < 1e-12:
        u1 = random.random()
    import math
    return sigma * math.sqrt(-2.0 * math.log(u1)) * math.cos(2.0 * math.pi * u2)


def noisy_speed(nominal: float, noise_pct: float) -> float:
    """给名义速度添加相对噪声 (sigma = noise_pct/100 * |nominal|)."""
    if nominal == 0:
        return 0.0
    sigma = abs(nominal) * noise_pct / 100.0
    return nominal + gauss_noise(sigma)


def noisy_dt(nominal_dt_ms: float, noise_pct: float) -> float:
    """给名义 dt 添加相对噪声."""
    if nominal_dt_ms <= 0:
        return nominal_dt_ms
    sigma = nominal_dt_ms * noise_pct / 100.0
    return max(nominal_dt_ms + gauss_noise(sigma), 0.001)


# ── MQTT 发布 ────────────────────────────────────────────────────────
class Simulator:
    def __init__(self, broker: str, port: int, dry_run: bool = False):
        self.broker = broker
        self.port = port
        self.dry_run = dry_run
        self.client = None
        self.connected = False

    def connect(self):
        if self.dry_run:
            print("[dry-run] 跳过 MQTT 连接")
            return
        mqtt_mod = _get_mqtt()
        self.client = mqtt_mod.Client(mqtt_mod.CallbackAPIVersion.VERSION2,
                                      client_id=f"lightgate-sim-{DEVICE_NONCE}")
        self.client.on_connect = self._on_connect

        print(f"连接到 MQTT broker {self.broker}:{self.port}...")
        self.client.connect(self.broker, self.port, keepalive=15)
        self.client.loop_start()

        # 等待连接
        for _ in range(50):
            if self.connected:
                break
            time.sleep(0.1)
        if not self.connected:
            print("❌ MQTT 连接超时", file=sys.stderr)
            sys.exit(1)
        print("✓ MQTT 已连接")

    def _on_connect(self, client, userdata, flags, reason_code, properties):
        if reason_code == 0:
            self.connected = True
            print("  broker 响应: connected OK")
        else:
            print(f"  broker 响应: error code={reason_code}", file=sys.stderr)
            self.connected = False

    def disconnect(self):
        if self.client:
            self.client.loop_stop()
            self.client.disconnect()
        print("MQTT 已断开")

    def publish_gate_event(self, gate: int, speed_ms: float, dt_ms: float, label: str = ""):
        """
        模拟一次遮光条通过事件：先发 dt/state，再发 speed/state。
        ESP32 speed_actor 先发 dt 后发 speed，host 的 dt 缓存依赖此顺序。
        """
        dt_topic = topic(gate, "dt/state")
        speed_topic = topic(gate, "speed/state")

        dt_str = f"{dt_ms:.3f}"
        speed_str = f"{speed_ms:.3f}"

        if self.dry_run:
            tag = f"  [{label}]" if label else ""
            print(f"[dry-run]{tag} gate{gate} dt={dt_str}ms → speed={speed_str}m/s")
            return

        # ⚠️ 先 dt 后 speed (与 ESP32 一致)
        info = self.client.publish(dt_topic, dt_str, qos=QOS)
        info.wait_for_publish(timeout=2.0)

        info = self.client.publish(speed_topic, speed_str, qos=QOS)
        info.wait_for_publish(timeout=2.0)

        tag = f"  [{label}]" if label else ""
        print(f"✓{tag} gate{gate} dt={dt_str}ms → speed={speed_str}m/s")


# ── 主流程 ───────────────────────────────────────────────────────────
def main():
    parser = argparse.ArgumentParser(
        description="LightGate 动量守恒实验 - MQTT 测试数据模拟器",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="""
示例:
  # 默认参数 (m₁=m₂=150g, v₁=0.5m/s, 5%% 噪声)
  %(prog)s

  # 不等质量弹性碰撞
  %(prog)s --m1 200 --m2 100 --v1 0.6

  # 大噪声、自定义 broker、dry-run
  %(prog)s --broker 10.0.0.5 --noise 8 --dry-run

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
                        help="m₁ 碰前速度 (m/s, 默认: 0.5)")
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

    # 验证
    if args.gap_ms >= 500:
        print("❌ --gap-ms 必须 < 500 (配对窗口)", file=sys.stderr)
        sys.exit(1)
    if args.m1 <= 0 or args.m2 <= 0:
        print("❌ 质量必须 > 0", file=sys.stderr)
        sys.exit(1)
    if args.v1 <= 0:
        print("❌ 初速度 v1 必须 > 0", file=sys.stderr)
        sys.exit(1)
    if args.noise < 0:
        print("❌ 噪声百分比不能为负", file=sys.stderr)
        sys.exit(1)

    if args.seed is not None:
        random.seed(args.seed)

    # ── 计算碰撞理论值 ──
    m1_kg = args.m1 / 1000.0
    m2_kg = args.m2 / 1000.0
    v1 = args.v1
    v2 = 0.0  # m₂ 初始静止

    v1p_theory, v2p_theory = elastic_collision(m1_kg, m2_kg, v1)

    # 碰撞前动量
    p_before = m1_kg * v1 + m2_kg * v2
    # 碰撞后理论动量
    p_after_theory = m1_kg * abs(v1p_theory) + m2_kg * v2p_theory
    # 理论误差 (完全弹性应为 0)
    p_diff_theory = abs(p_before - p_after_theory) / p_before * 100.0 if p_before > 0 else 0.0

    print("=" * 60)
    print("  LightGate 动量守恒实验 — 测试数据模拟器")
    print("=" * 60)
    print(f"  配置: m₁={args.m1:.0f}g ({m1_kg:.3f}kg)  "
          f"m₂={args.m2:.0f}g ({m2_kg:.3f}kg)")
    print()
    print(f"  碰撞前: v₁ = {v1:.3f} m/s      v₂ = {v2:.3f} m/s (静止)")
    print(f"  碰撞后: v₁'= {v1p_theory:+.3f} m/s    v₂'= {v2p_theory:.3f} m/s")
    print()
    print(f"  碰撞前动量 p  = {p_before:.4f} kg·m/s")
    print(f"  碰撞后理想 p' = {p_after_theory:.4f} kg·m/s  (Δ={p_diff_theory:.2e}%)")
    print(f"  测量噪声 σ    = {args.noise:.1f}% (标称速度)")
    print(f"  遮光条间隔    = {args.gap_ms} ms  "
          f"(配对窗口 500 ms)")
    print(f"  MQTT broker   = {args.broker}:{args.port}")
    print()

    if args.dry_run:
        print("  [dry-run 模式 — 不会发送 MQTT 消息]")
    print()

    # ── 连接 MQTT ──
    sim = Simulator(args.broker, args.port, dry_run=args.dry_run)
    sim.connect()

    if args.step:
        input("按 Enter 开始发送模拟数据...")
    else:
        print("3 秒后开始发送...\n")
        time.sleep(3)

    # ── 事件序列 ──────────────────────────────────────────────────
    seq = 0

    def step_wait(event_desc: str):
        """等待间隔或交互确认."""
        nonlocal seq
        seq += 1
        if args.step:
            input(f"\n[{seq}/8] {event_desc} — 按 Enter 发送")
        else:
            print(f"\n[{seq}/8] {event_desc}")

    # ── Event 1-2: m₁ 碰前通过 Gate 0 (遮光条 α, β) → 配对得 v₁ ──
    step_wait("m₁ 碰前: 遮光条 α 通过 Gate 0")

    v1a = max(noisy_speed(v1, args.noise), 0.001)
    dt1a = noisy_dt(speed_to_dt_ms(v1a), args.noise)
    sim.publish_gate_event(0, v1a, dt1a, label="m₁ α")

    time.sleep(args.gap_ms / 1000.0)

    step_wait("m₁ 碰前: 遮光条 β 通过 Gate 0")
    v1b = max(noisy_speed(v1, args.noise), 0.001)
    dt1b = noisy_dt(speed_to_dt_ms(v1b), args.noise)
    sim.publish_gate_event(0, v1b, dt1b, label="m₁ β")
    v1_pair = (v1a + v1b) / 2.0
    print(f"  → 配对平均 v₁ ≈ {v1_pair:.3f} m/s  (α={v1a:.3f}, β={v1b:.3f})")

    # 碰撞延时
    time.sleep(1.0)

    # ── Event 3-4: m₁ 碰后通过 Gate 0 (反弹，速度方向相反) ──
    step_wait("m₁ 碰后: 遮光条 α 通过 Gate 0 (反弹)")
    v1pa = max(noisy_speed(abs(v1p_theory), args.noise), 0.001)
    dt1pa = noisy_dt(speed_to_dt_ms(v1pa), args.noise)
    sim.publish_gate_event(0, v1pa, dt1pa, label="m₁' α")

    time.sleep(args.gap_ms / 1000.0)

    step_wait("m₁ 碰后: 遮光条 β 通过 Gate 0 (反弹)")
    v1pb = max(noisy_speed(abs(v1p_theory), args.noise), 0.001)
    dt1pb = noisy_dt(speed_to_dt_ms(v1pb), args.noise)
    sim.publish_gate_event(0, v1pb, dt1pb, label="m₁' β")
    v1p_pair = (v1pa + v1pb) / 2.0
    print(f"  → 配对平均 v₁'≈ {v1p_pair:.3f} m/s  "
          f"(α={v1pa:.3f}, β={v1pb:.3f})")
    print(f"  ⚠ 注意: 若 m₁ 反弹方向与碰前相反，需在 UI 点击 [±] 切换符号")

    time.sleep(1.0)

    # ── Event 5-6: m₂ 碰前通过 Gate 1 (遮光条 α, β) → 配对得 v₂ ──
    # 碰前 m₂ 静止，但遮光条仍会触发光电门（速度约 0，含测量噪声）
    step_wait("m₂ 碰前: 遮光条 α 通过 Gate 1 (静止)")
    v2a = max(noisy_speed(v2, args.noise), 0.001)
    dt2a = noisy_dt(speed_to_dt_ms(v2a) if v2a > 0.01 else 9999.0, args.noise)
    sim.publish_gate_event(1, v2a, dt2a, label="m₂ α")

    time.sleep(args.gap_ms / 1000.0)

    step_wait("m₂ 碰前: 遮光条 β 通过 Gate 1 (静止)")
    v2b = max(noisy_speed(v2, args.noise), 0.001)
    dt2b = noisy_dt(speed_to_dt_ms(v2b) if v2b > 0.01 else 9999.0, args.noise)
    sim.publish_gate_event(1, v2b, dt2b, label="m₂ β")
    v2_pair = (v2a + v2b) / 2.0
    print(f"  → 配对平均 v₂ ≈ {v2_pair:.3f} m/s  (α={v2a:.3f}, β={v2b:.3f})")

    time.sleep(1.0)

    # ── Event 7-8: m₂ 碰后通过 Gate 1 (被撞后向前运动) → 配对得 v₂' ──
    step_wait("m₂ 碰后: 遮光条 α 通过 Gate 1")
    v2pa = max(noisy_speed(v2p_theory, args.noise), 0.001)
    dt2pa = noisy_dt(speed_to_dt_ms(v2pa), args.noise)
    sim.publish_gate_event(1, v2pa, dt2pa, label="m₂' α")

    time.sleep(args.gap_ms / 1000.0)

    step_wait("m₂ 碰后: 遮光条 β 通过 Gate 1")
    v2pb = max(noisy_speed(v2p_theory, args.noise), 0.001)
    dt2pb = noisy_dt(speed_to_dt_ms(v2pb), args.noise)
    sim.publish_gate_event(1, v2pb, dt2pb, label="m₂' β")
    v2p_pair = (v2pa + v2pb) / 2.0
    print(f"  → 配对平均 v₂'≈ {v2p_pair:.3f} m/s  "
          f"(α={v2pa:.3f}, β={v2pb:.3f})")

    print()
    print("=" * 60)
    print("  实验数据发送完成！")
    print("=" * 60)
    print()
    print("  配对后速度 (噪声样本):")
    print(f"    v₁  = {v1_pair:.3f} m/s  (理论: {v1:.3f})")
    print(f"    v₁' = {v1p_pair:.3f} m/s  (理论: {abs(v1p_theory):.3f})")
    print(f"    v₂  = {v2_pair:.3f} m/s  (理论: {v2:.1f} 静止)")
    print(f"    v₂' = {v2p_pair:.3f} m/s  (理论: {v2p_theory:.3f})")
    print()
    print("  动量验证 (含测量噪声):")
    # 使用配对平均值和符号计算动量
    sign_v1p = -1.0 if v1p_theory < 0 else 1.0  # 理论反弹方向
    pb_measured = m1_kg * v1_pair + m2_kg * v2_pair
    pa_measured = m1_kg * v1p_pair * sign_v1p + m2_kg * v2p_pair
    err = abs(pb_measured - pa_measured) / abs(pb_measured) * 100.0 if abs(pb_measured) > 1e-12 else 0.0
    print(f"    p_前 = {pb_measured:.4f} kg·m/s")
    print(f"    p_后 = {pa_measured:.4f} kg·m/s")
    print(f"    实验误差 ≈ {err:.2f}%  (纯粹由测量噪声引起)")
    print()
    print("  提示: 请确认 host 端 UI 中的 v₁' 符号是否正确")
    if v1p_theory < 0:
        print("        (v₁' 理论为负，需在 UI 中点击 [±] 切换为 −)")
        print(f"        正确的 v₁' 符号方向应为: {'+' if sign_v1p > 0 else '−'}")

    sim.disconnect()


if __name__ == "__main__":
    main()
