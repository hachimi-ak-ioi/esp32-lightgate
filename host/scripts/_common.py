"""
LightGate 模拟器共用模块 — MQTT 常量、物理工具函数、Simulator 类。
由 simulate_momentum.py 和 simulate_cal.py 共用。
"""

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
L_EFF_MM = 10.0


def topic(gate: int, suffix: str) -> str:
    """构建 MQTT topic: homeassistant/sensor/lightgate-a3f1/gate{N}/{suffix}"""
    return f"{TOPIC_PREFIX}/gate{gate}/{suffix}"


# ── 物理工具 ─────────────────────────────────────────────────────────

def gauss_noise(sigma: float) -> float:
    """均值为 0、标准差为 sigma 的高斯噪声 (Box-Muller)."""
    u1 = random.random()
    u2 = random.random()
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
    """给名义 dt (ms) 添加相对噪声."""
    if nominal_dt_ms <= 0:
        return nominal_dt_ms
    sigma = nominal_dt_ms * noise_pct / 100.0
    return max(nominal_dt_ms + gauss_noise(sigma), 0.001)


def speed_to_dt_ms(speed_ms: float) -> float:
    """
    将校准后速度 (m/s) 反算为原始 dt (ms)。

    dt_ms = L_eff_mm / speed_ms
    """
    if speed_ms <= 0:
        return 0.0
    return L_EFF_MM / speed_ms


# ── MQTT Simulator 类 ────────────────────────────────────────────────

class Simulator:
    """MQTT 发布器，封装连接/发布/断开。支持 dry-run 模式。"""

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
        模拟一次遮光条通过事件。

        ESP32 格式:
          - dt/state: "dt_ms"（向后兼容）
          - speed/state: "speed_ms,dt_ms"（组合格式）
        """
        dt_topic = topic(gate, "dt/state")
        speed_topic = topic(gate, "speed/state")

        dt_str = f"{dt_ms:.3f}"
        combined = f"{speed_ms:.3f},{dt_ms:.3f}"

        if self.dry_run:
            tag = f"  [{label}]" if label else ""
            print(f"[dry-run]{tag} gate{gate} dt={dt_str}ms → speed={speed_ms:.3f}m/s  [combined]")
            return

        # 先发 dt/state，再发 speed/state（与 ESP32 一致）
        info = self.client.publish(dt_topic, dt_str, qos=QOS)
        info.wait_for_publish(timeout=2.0)

        info = self.client.publish(speed_topic, combined, qos=QOS)
        info.wait_for_publish(timeout=2.0)

        tag = f"  [{label}]" if label else ""
        print(f"✓{tag} gate{gate} dt={dt_str}ms → speed={speed_ms:.3f}m/s")
