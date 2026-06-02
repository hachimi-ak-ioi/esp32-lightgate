# Firmware Reliability Analysis — lightgate (ESP32-C6)

**Version:** 0.1.0
**Target:** ESP32-C6 (RISC-V single-core)
**RTOS:** Embassy (async executor, cooperative)
**Stack:** no_std + esp-rtos + esp-hal 1.1.0

---

## Table of Contents

1. [Watchdog Supervision](#1-watchdog-supervision)
2. [WiFi Reliability](#2-wifi-reliability)
3. [MQTT Reliability](#3-mqtt-reliability)
4. [Memory Safety](#4-memory-safety)
5. [Interrupt Safety](#5-interrupt-safety)
6. [Recommendations](#6-recommendations)

---

## 1. Watchdog Supervision

### 1.1 Mechanism Overview

The firmware implements a two-tier hardware watchdog hierarchy with a software supervisor ISR acting as the arbiter.

| Timer | Type | Timeout | Clock Source | Action | Fallback Role |
|-------|------|---------|-------------|--------|---------------|
| MWDT (TIMG0) | Main Watchdog Timer | 25 s | APB (presumed ~80 MHz derived) | ResetSystem | Primary recovery |
| RWDT (LP_WDT) | RTC Watchdog Timer | 40 s | RTC (slow, always-on) | ResetSystem | Backup if MWDT ISR or APB clock stalls |

### 1.2 MWDT — 25 s Timeout

**Configuration** (`src/bin/main.rs:328-332`):

```rust
timg0.wdt.set_timeout(MwdtStage::Stage0, Duration::from_secs(25));
// Stage0 action defaults to ResetSystem — no explicit set_stage_action needed
```

The 25 s window is chosen to exceed the longest possible gap between heartbeats from monitored tasks (gate task at 11 s). The MWDT is enabled only after all tasks have started (`main.rs:436-437`), preventing false resets during a cold-start transient.

**What triggers a reset:**
- The SYSTIMER ISR (`wdt_supervisor`) runs every 500 ms. It polls three `AtomicU32` heartbeat counters. If any monitored task has missed its deadline (counter unchanged for N consecutive ticks), the ISR **withholds** the feed. When the MWDT countdown reaches zero, the hardware asserts a system reset.
- The SYSTIMER ISR itself stalls or crashes — the feed never happens, MWDT fires.

### 1.3 RWDT — 40 s Timeout

**Configuration** (`src/bin/main.rs:334-339`):

```rust
rtc.rwdt.set_timeout(RwdtStage::Stage0, Duration::from_secs(40));
rtc.rwdt.set_stage_action(RwdtStage::Stage0, RwdtStageAction::ResetSystem);
```

The RWDT uses an independent RTC clock domain. This provides a fallback if:
- The MWDT APB clock stops or becomes unreliable (e.g., clock glitch).
- The `wdt_supervisor` ISR hangs or fails to execute (e.g., interrupt controller lockup).
- The MWDT itself becomes misconfigured.

The RWDT is enabled before the MWDT (`main.rs:434`). Once enabled, the RTC watchdog **cannot be disabled** by software — only a power-on reset stops it. This is intentional: it guarantees eventual recovery even if the main firmware logic is entirely corrupt.

### 1.4 SYSTIMER ISR Heartbeat — 500 ms Check Interval

**ISR priority:** `Priority::Priority3` (`src/bin/main.rs:96`).

**Heartbeat pattern:**

Each monitored task increments its `AtomicU32` counter once per main loop iteration using `fetch_add(1, Ordering::Relaxed)`:

| Counter | Task | Increment Location | Loop Period |
|---------|------|-------------------|-------------|
| `GATE_ALIVE` | `gate_task()` | `gate.rs:149` | Variable (10 s max edge timeout) |
| `DHT22_ALIVE` | `dht22_task()` | `main.rs:270` / `dht22_task()` | ~3.5 s (2 ms trigger + RMT capture + parse) |
| `MQTT_ALIVE` | `mqtt_task()` + `wifi_connect_and_wait()` | `mqtt.rs:202`, `mqtt.rs:295`, `mqtt.rs:143` | ~100-200 ms (actor tick loop) |

**ISR check logic** (`src/bin/main.rs:98-109`):

```
for each (counter, last, missed, max_missed):
    cur = counter.load(Relaxed)
    if cur != prev_last:
        last = cur, reset missed = 0
    else:
        missed += 1
        if missed >= max_missed: signal DEAD
all alive → feed MWDT + RWDT
any dead  → skip feed → MWDT fires
```

**Miss thresholds:**

| Task | Max Missed | Equivalent Wall Clock | Rationale |
|------|-----------|----------------------|-----------|
| GATE | 22 ticks | 11.0 s | 10 s edge timeout + 1 s margin |
| DHT22 | 9 ticks | 4.5 s | ~3.5 s read cycle + 1 s margin |
| MQTT | 8 ticks | 4.0 s | 3 s worst-case reconnect backoff + 1 s margin |

The ordering on `Relaxed` is safe because:
- `AtomicU32` access is atomic on RISC-V for aligned 32-bit loads/stores.
- The ISR **reads** the counters only; tasks **write** them. There is no RMW conflict between ISR and tasks — `fetch_add` is a single hardware instruction.
- A stale read (due to store-buffer delay) would at worst cause a false-positive miss, which recovers on the next 500 ms tick when the store becomes visible.

### 1.5 Failure Modes

| Failure Mode | Mechanism | MWDT Reaction | Recovery |
|-------------|-----------|--------------|----------|
| **Task stall** (blocked on mutex) | Counter stops incrementing | Miss threshold exceeded | Full reset via MWDT |
| **Task infinite loop** (non-cooperative) | Embassy executor cannot yield to other tasks; counter stops | Multi-task stall detected | Full reset via MWDT |
| **Deadlock** (e.g., `MQTT_MAILBOX.send()` blocked because Channel full) | Task blocks forever; counter stops | MQTT miss → reset | Full reset via MWDT |
| **ISR hang** (interrupt controller lockup) | Both MWDT and RWDT feeds stop | MWDT fires at 25 s; if APB clock gone, RWDT fires at 40 s | Full reset via RWDT |
| **Double fault** (panic in ISR) | `panic_handler` calls `software_reset()` | Immediate soft reset + WDT hardware reset if soft reset fails | Full reset |
| **Embassy executor panic** (unhandled panic in any task) | `panic_handler` logs, delays 2 s, then `software_reset()` | Soft reset; WDT disabled? No — WDT remains active, would fire if soft reset fails | Full reset |

### 1.6 Recovery

**Always a full system reset.** There is no partial recovery path. The watchdog supervisor does not attempt to kill and restart individual tasks — if any monitored task is unresponsive, the entire chip resets.

This is a deliberate design choice: on a single-core RISC-V MCU with a cooperative async executor, a stuck task cannot be preempted or terminated without hardware intervention. The reset brings the firmware back through a known-good initialization sequence.

**Observations:**
- The `panic_handler` (**`main.rs:66-78`**) implements a 2-second ROM-based delay (`ets_delay_us`) before calling `software_reset()`. This ensures JTAG console output is flushed before the chip reboots. The use of `ets_delay_us` (a ROM function) rather than an Embassy timer is correct — in a panic context no peripheral driver can be assumed functional.
- The SPEED actor and LED actor are **not monitored** by the WDT supervisor. A stall in either causes no system reset. The LED actor is a cosmetic subsystem; the SPEED actor merely forwards events. Their loss degrades functionality but does not brick the device.

---

## 2. WiFi Reliability

### 2.1 Initial Connection Sequence

The initial connection flows through three phases (`src/mqtt.rs`):

1. **Scan** (`wifi_scan`, `mqtt.rs:96-135`): `ctrl.scan_async()` discovers nearby APs and logs them. Scan failure is non-fatal — the firmware proceeds to connect regardless.

2. **Association** (`wifi_connect_and_wait`, `mqtt.rs:140-156`): Configures the station with SSID and WPA2 credentials, then enters a retry loop calling `ctrl.connect_async()` with a fixed 3-second delay on failure. Also sets TX power to ~10 dBm and `PowerSaveMode::Maximum` before the first association to reduce peak current draw on USB power.

3. **Network readiness** (`wait_for_network`, `mqtt.rs:159-176`): Polls `stack.is_link_up()` every 200 ms, then polls `stack.config_v4()` every 200 ms for DHCP lease acquisition.

**RSSI scanning:** The scan results are logged with a visual signal-strength bar but are **not used to select or rank APs**. The target AP is hardcoded by SSID (`WIFI_SSID = "genshin"`). This is acceptable for a single-AP deployment but offers no resilience against roaming or AP failure in a multi-AP setup.

### 2.2 Disconnection Detection

Disconnection is detected in the main MQTT loop (`mqtt.rs:204`):

```rust
if !controller.is_connected() {
    esp_println::println!("[wifi] DISCONNECTED, reconnecting...");
    // full reconnection sequence
}
```

This check runs once per MQTT actor invocation. The actor iterates at approximately 300 ms per loop (200 ms MQTT poll timeout + 100 ms mailbox receive timeout).

**Additional implicit detection:**
- The minimq session's `poll()` call returns `Err` when the TCP socket breaks.
- The TCP socket itself signals disconnection when keepalive ACKs are missed.

**No explicit RSSI monitoring** is implemented. The firmware does not track RSSI trends to predict imminent disconnection or trigger proactive reassociation.

### 2.3 Reconnection Strategy

**On WiFi disconnection** (`mqtt.rs:204-213`):
1. Call `wifi_connect_and_wait()` — loops with fixed 3-second retry
2. Call `wait_for_network()` — waits for link and DHCP
3. Log the new IP address
4. Wait 2 seconds
5. `continue` — re-enters the MQTT actor via the outer loop

**On MQTT session error** (`mqtt.rs:215-218`):
1. `mqtt_actor()` returns `Err(())`
2. Wait 3 seconds
3. Re-enter the outer loop, which checks `controller.is_connected()` and proceeds accordingly

**Retry characteristics:**
- WiFi connect retry: **infinite** — no max retry count
- Delay: **fixed at 3 seconds** — no exponential backoff
- The repeated `wifi_connect()` calls before each `connect_async()` attempt reconfigure the station, which is unnecessary but harmless (idempotent)

### 2.4 AP Not Available — Prolonged Outage

During an extended AP outage:
- The task enters `wifi_connect_and_wait()`, which loops indefinitely with 3-second pauses.
- `MQTT_ALIVE` is incremented once per loop iteration (`mqtt.rs:143`), keeping the MQTT alive counter within its 8-tick/4-second window. The watchdog does NOT fire.
- The DHT22 and gate tasks continue sampling independently — their data is lost (MQTT mailbox full), but the sensors keep running.
- Power draw stays elevated because the WiFi radio continuously scans and attempts association.

**No degradation or power-save mode for long outages.** The firmware does not distinguish between a temporary glitch and a 30-minute AP outage. A smarter approach might lengthen the retry interval progressively (or enter a deep-sleep survival mode), but this is not implemented.

### 2.5 Credential and Security Analysis

WiFi credentials are hardcoded at compile time (`mqtt.rs:37-38`). This means:
- A firmware binary leak exposes the network password.
- Changing credentials requires a full firmware reflash.
- No mechanism exists for over-the-air credential rotation.

The comment block at lines 30-35 acknowledges this limitation and recommends TLS + broker ACL for production. The current deployment is an unencrypted LAN.

---

## 3. MQTT Reliability

### 3.1 Connection Management

The MQTT actor (`mqtt_actor`, `mqtt.rs:223-349`) establishes a connection in these steps:

1. **Address resolution:** Tries `Ipv4Addr::from_str()` for the broker host. If that fails, falls back to DNS via `DnsSocket::query()`. DNS failure causes `mqtt_actor` to return `Err(())`.
2. **TCP socket:** Allocates `[0u8; 1024]` for both RX and TX buffers on the stack. Connects via `socket.connect((broker_ip, BROKER_PORT))`. Connection failure returns `Err(())`.
3. **MQTT CONNECT:** Uses `minimq::Session` with `ConfigBuilder::from_buffer(&mut mqtt_buf, 256)`. The buffer is 1024 bytes; the config claims 256 bytes of MQTT session state (topic aliases, pending ACKs). Keepalive interval is set to 10 seconds.

### 3.2 Disconnection Handling

**Clean vs dirty session:** Not explicitly configured — minimq defaults apply. The broker treats each connection as a fresh session. No persistent session state is maintained across reconnects.

**Will message:** **Not configured.** The firmware does not send a `WILL` message in the CONNECT packet. The broker (Mosquitto or similar) has no way to know this device has gone offline. Downstream consumers cannot distinguish between "no new data because the gate is idle" and "the device is dead."

### 3.3 Publish Queue

The publish queue is an `embassy_sync::channel::Channel` with capacity 8:

```rust
pub static MQTT_MAILBOX: Channel<CriticalSectionRawMutex, MqttPublish, 8> = Channel::new();
```

**Producers:**

| Producer | Messages | Delivery |
|----------|----------|----------|
| `speed_actor` | dt/state + speed/state (per event) | `try_send` — drops newest on full |
| `dht22_task` | temp/state + rh/state (per sample) | `try_send` — drops newest on full |
| `calibration` handler | cal/state (on command) | Direct `Session::publish()`, not through queue |

**Consumer:** `mqtt_actor` loop receives via `MQTT_MAILBOX.receive().await` with a 100 ms timeout.

**Overflow behavior:** All producers use `try_send()`. When the queue is full, the newest message is silently dropped. A log line is emitted (e.g., `[speed] MQTT mailbox full, dropping ...`). This is a **drop-newest** policy.

**Head-of-line blocking analysis:**
- The `receive()` blocks until a message is available or the 100 ms timeout expires.
- During a WiFi outage, the queue fills to 8 and then starts dropping.
- When WiFi recovers, the consumer drains the queue at network speed.
- Since the queue is small (8 slots), the drain is fast — bounded latency.

**Potential issue:** High event rates from two gate tasks could overflow the queue during a brief WiFi blip. Gate events that are dropped are permanently lost. The dt/state and speed/state events for the same gate crossing are sent as separate `try_send` calls, so it's possible that dt/state is delivered but speed/state is dropped, leaving an orphaned timestamp downstream.

### 3.4 Will Message Configuration

**Status: NOT IMPLEMENTED.**

The `minimq` crate supports will messages via `ConfigBuilder::will()`, but this firmware does not call it. There is no last-will-and-testament.

**Impact:**
- The home assistant (or broker-side automation) cannot detect device offline state via MQTT.
- A disconnected device continues showing stale "last seen" values without indication of disconnection.
- Recommended will topic: `homeassistant/sensor/lightgate-{nonce}/status` with payload `"offline"` and retain flag.

### 3.5 Reconnection — Topic Resubscription

When `mqtt_actor` re-enters after a disconnection, it:

1. Creates a **new TCP socket** and a **new `minimq::Session`**.
2. Calls `mqtt.connect()`.
3. **Subscribes** to `cmd/cal/set` and `cmd/cal/get` with `mqtt.subscribe()`.
4. Enters the actor loop.

**Resubscription is correct**: the subscribe call is inside the actor function, which runs from scratch on each (re)connection. There is no stale subscription state.

**Subscription failure handling:** If the subscribe call fails, `mqtt_actor` returns `Err(())`, which triggers a full reconnect cycle (WiFi + MQTT). This is safe but aggressive — a transient subscribe failure does not need a WiFi reset.

**QoS:** Both publish and subscribe use `QoS::AtMostOnce` (QoS 0). Messages are fire-and-forget:
- No retry on broker acknowledgment failure.
- Calibration command `cal/set` may be lost without the sender knowing.
- The ACK (cal/state publish) is also QoS 0 — a two-message race where both can be independently lost.

---

## 4. Memory Safety

### 4.1 `no_std` Environment — No Heap Fragmentation

The firmware uses `#![no_std]` throughout. All allocations come from a single fixed-size heap (`HEAP_SIZE = 65536` bytes, configured at `main.rs:143` and initialized at line 321 via `esp_alloc::heap_allocator!`).

**Allocations are limited to:**
- `alloc::format!` calls for MQTT client ID construction (`mqtt.rs:198`).
- `String::from(WIFI_PASS)` for WiFi password (`mqtt.rs:88`).
- DNS query internal buffers (via `embassy-net`).
- WiFi stack internal allocation (via `esp-radio` with "esp-alloc" feature).

**No heap fragmentation concern**: The heap is only used for ephemeral temporary strings that are promptly freed. There is no long-lived heap allocation pattern that would cause fragmentation. The largest persistent heap usage is the WiFi stack internal data structures.

### 4.2 Fixed Stack Sizes

Embassy tasks on the ESP32-C6 use a default stack size (typically 4096-8192 bytes per task). The firmware does **not** set explicit stack sizes via `#[embassy_executor::task(stack_size = ...)]`.

**Estimated per-task stack usage:**

| Task | Stack Allocation Estimate | Major Stack Consumers |
|------|--------------------------|----------------------|
| `gate_task` (x2) | ~2 KB | `LightGate::wait_edge` — 5-level debounce loop, local `Instant` |
| `led_task` | ~1 KB | `Ws2812::write` — LRU cache lookup, RMT transmit |
| `dht22_task` | ~2 KB | `Dht22::read` — `[PulseCode; 64]` buffer (64 * 8 = 512 B), parse logic |
| `speed_actor` | ~1 KB | Calibration arithmetic, MQTT format functions |
| `mqtt_task` | ~4 KB | `[u8; 1024]` TCP RX buffer, `[u8; 1024]` TCP TX buffer, `[u8; 1024]` MQTT session buffer (all on stack of `mqtt_actor`) |
| `net_task` | ~2 KB | Embassy network event loop |

**Stack pressure analysis:**
- The MQTT actor uses three 1 KB stack buffers (`sock_rx`, `sock_tx`, `mqtt_buf`). These are declared in the async function `mqtt_actor` and live across `.await` points. The compiler must preserve them across yields. With default embassy task stacks, this could be tight. An overflow would manifest as a stack overflow exception, which the `panic_handler` would catch and reset.
- The DHT22 task's `[PulseCode; 64]` buffer (512 B) is also large. Combined with the DHT22 struct itself (~20 B), this is manageable but a significant fraction of a 4 KB default stack.

**Recommendation:** Explicit stack sizes should be set for `mqtt_task` (suggested: 8192) and `dht22_task` (suggested: 4096) to avoid latent stack overflow risk.

### 4.3 Allocation Error Paths

| Alloc Call | Error Behavior | Safety |
|-----------|---------------|--------|
| `alloc::format!(...)` | Panics on allocation failure | The fixed heap (64 KB) rarely exhausts, but a panic is the only outcome. The panic handler resets the system. |
| `String::from(WIFI_PASS)` | Panics on allocation failure | Infrequent — called once per cold boot. |
| `esp_alloc::heap_allocator!` | Panics if heap region overlaps existing allocator | Fatal at init; no recovery. |
| `try_send` on channels | Returns `Err` — message dropped | Safe, logged. Non-fatal. |
| `try_into().unwrap_or(u32::MAX)` | Fallback value on conversion overflow | Safe — calibrated speed clamped to `u32::MAX`. |

**Observation:** The codebase relies on heap allocation succeeding. There is no graceful degradation on OOM — the system panics and resets. This is acceptable for a fixed-function device with a 64 KB heap provisioned for the maximum expected workload, but it means any unexpected heap growth (e.g., WiFi stack memory leak) eventually causes a watchdog-like reset.

### 4.4 Static Buffer Analysis

| Buffer | Size | Location | Overflow Risk |
|--------|------|----------|--------------|
| `sock_rx` | 1024 B | Stack in `mqtt_actor` | Bounded by TCP MSS. Safe. |
| `sock_tx` | 1024 B | Stack in `mqtt_actor` | Bounded by TCP MSS. Safe. |
| `mqtt_buf` | 1024 B (config claims 256) | Stack in `mqtt_actor` | `minimq` internal, bounded by session config. Safe. |
| `dht22_buffer` | 64 x `PulseCode` (512 B) | Stack in `Dht22::read` | DHT22 max 83 edges; 64 entries sufficient. Safe. |
| `ws2812_buffer` | 25 x `PulseCode` (200 B) | Heap/struct in `Ws2812` | Exactly 24 data bits + 1 end marker. Safe. |
| `topic()` output | `HString<64>` | Returned by value | All callers supply suffixes that fit. `allocate` payload is ~30 chars. Safe. |
| `payload` fields | `HString<32>` or `HString<64>` | Struct fields | Format functions (`fmt_dt`, `fmt_speed`, etc.) generate < 32 chars. Safe. |
| `SpeedQueue` | 4 slots | Static | Fixed channel, bounded. `try_send` prevents overflow. Safe. |
| `LED_MAILBOX` | 8 slots | Static | Fixed channel, bounded. `try_send` prevents overflow. Safe. |
| `MQTT_MAILBOX` | 8 slots | Static | Fixed channel, bounded. `try_send` prevents overflow. Safe. |

**Conclusion:** All buffers are either fixed-size arrays or fixed-capacity queues. No dynamic growth, no overflow danger at runtime. The `StaticCell` pattern for `StackResources` allocates exactly once at init — no double-init risk because the type is `!Copy` and `init()` panics on second call.

### 4.5 LRU Cache — Bounded Memory Usage

The WS2812 driver (`ws2812.rs:44-114`) implements a simple write-through LRU cache with `CACHE_SIZE = 3` entries. Each entry holds an `Rgb` color and `[PulseCode; PULSE_COUNT]` (25 elements).

**Memory footprint:** 3 x (3 + 25 x 8) = 3 x 203 bytes = 609 bytes, plus internal bookkeeping (freshness array, tick counter). Fixed and small.

**Correctness:** The cache uses a wrapping tick counter for freshness ordering. With 3 entries and a `u64` tick counter, wrap-around is not a practical concern (2^64 operations > device lifetime at 500 ms intervals). Insertion evicts the least-recently-used entry correctly. The lookup returns a value copy (array is `Copy`), avoiding lifetime issues.

**Cache coherence:** The cache is write-through — `insert()` is called only after a successful RMT transmit. This means a failed transmission does not poison the cache. However, the cache is not invalidated on RMT hardware errors; an eventual successful retransmission of a cached color would use previously cached (correct) pulses.

---

## 5. Interrupt Safety

### 5.1 ISR Priorities

| Interrupt Source | Priority | Vector | Purpose |
|-----------------|----------|--------|---------|
| `SYSTIMER_TARGET0` | `Priority3` | System timer alarm 0 | Heartbeat check + WDT feed |
| GPIO (edge-triggered) | Not used | — | Gate sensing uses embassy polling, not GPIO interrupts |
| RMT (RX/TX done) | Not used directly | — | Embassy `Async` layer manages RMT interrupts internally |
| SW_INTERRUPT0 | Default | Software interrupt | Passed to `esp_rtos::start()` for scheduler tick |

The SYSTIMER ISR runs at Priority 3 (of 3-5 available on ESP32-C6). This is a **medium priority** — high enough to preempt most task execution but not the highest. The RMT and GPIO interrupt handlers (if any) would be set by the `esp-hal` and `embassy` layer at unspecified priorities.

**Priority inversion risk:** The SYSTIMER ISR reads atomics that tasks write. If a task is preempted by the ISR mid-write to an atomic, the RISC-V LR/SC pair on `fetch_add` will fail and retry. This is harmless — the instruction set guarantees forward progress. No priority inversion is possible because the ISR never blocks or waits on shared resources.

### 5.2 Shared Data Protection

**ISR-accessed statics** (`main.rs:44-49` and `main.rs:44-50`):

| Static | Access Pattern | ISR Read? | Task Write? | Race? |
|--------|---------------|-----------|-------------|-------|
| `GATE_ALIVE` | `fetch_add(1, Relaxed)` by task; `load(Relaxed)` by ISR | Yes | Yes | Safe — single-copy atomic |
| `DHT22_ALIVE` | Same | Yes | Yes | Safe |
| `MQTT_ALIVE` | Same | Yes | Yes | Safe |
| `LAST_GATE`, `LAST_DHT22`, `LAST_MQTT` | `store(Relaxed)` by ISR; `load(Relaxed)` by ISR | Yes | No | Safe — single writer |
| `GATE_MISSED`, `DHT22_MISSED`, `MQTT_MISSED` | `fetch_add(1, Relaxed)` by ISR; comparison | Yes | No | Safe — single writer |

**All shared data uses `Ordering::Relaxed`.** This is correct:

- The ISR is the only writer to `LAST_*` and `*_MISSED` statics. There is no concurrent writer.
- The tasks are the only writers to `*_ALIVE` statics. The ISR only reads them.
- `Relaxed` ordering is sufficient because there is no required happens-before relationship: the ISR checks whether the counter changed since the last check, not that it observed the absolute latest value. A few hundred nanoseconds of store-buffer delay do not affect correctness — the missed threshold (8-22 ticks) is orders of magnitude larger than store-forwarding latency.
- No critical section or interrupt disable is needed.

### 5.3 ISR Latency: Worst-Case Analysis

The `wdt_supervisor` ISR performs:

1. Three atomic loads + comparisons + conditional stores (three `check_alive` calls).
2. If all alive: two register writes for MWDT feed (unlock + feed + lock), two for RWDT feed.
3. One register write to clear SYSTIMER target0 interrupt.

**Instruction count estimate:**
- Atomics: ~12-15 RISC-V instructions (LR/SC + branches).
- Register writes: ~10 instructions (load address, load value, store, fence-like operations).
- Interrupt entry/exit: ~20-30 instructions (save/restore registers, return-from-interrupt).

**Total:** ~50-70 instructions. At 160 MHz CPU clock: **~0.3-0.5 microseconds** total ISR execution time.

**Maximum latency to ISR invocation:**
- The SYSTIMER alarm fires. If the CPU is in a critical section with interrupts disabled (e.g., `embassy-sync` critical section for mutex operations), the ISR is pended. The longest critical section in Embassy is typically the `CriticalSectionRawMutex` lock/unlock, which disables interrupts for ~10-20 instructions (~0.1 us).
- Worst-case: ISR is pended during a long RMT DMA operation that disables interrupts? No — RMT does not disable interrupts globally; it uses its own peripheral interrupt.
- RISC-V does not allow nested maskable interrupts by default (unless `mstatus.MIE` is set in the handler). The ESP32-C6 interrupt controller supports nested interrupts, but `esp-hal` handlers do not re-enable global interrupts. So the SYSTIMER ISR cannot be preempted by another maskable interrupt.

**Worst-case ISR latency:** ~0.5 microseconds from hardware interrupt assertion to first instruction of ISR (pipeline refill + exception entry). With a 500 ms tick, this represents 0.0001% overhead.

### 5.4 Nested Interrupt Handling

The SYSTIMER ISR runs at Priority 3 with global interrupts disabled (standard RISCV handler convention in `esp-hal`). It does **not** re-enable interrupts, so there is no nesting.

Lower-priority interrupt handlers (e.g., RMT, GPIO from Embassy driver layer) do not preempt the SYSTIMER ISR. Higher-priority handlers (if any exist) would preempt it, but none are configured in this firmware.

**Edge case:** The `esp_hal::handler` macro does not save/restore the FPU context. The ISR does not use floating point, so this is safe.

---

## 6. Recommendations

### 6.1 Priority Fixes

| Severity | Issue | Impact | Recommendation |
|----------|-------|--------|---------------|
| **HIGH** | No MQTT Will message | Downstream systems cannot detect device offline state. Data consumers may interpret stale data as current. | Add `ConfigBuilder::will()` with topic `{prefix}/status` and payload `"offline"`. Add online status publish on CONNECT. |
| **HIGH** | Missing explicit stack sizes for `mqtt_task` and `dht22_task` | Stack overflow risk from three 1 KB buffers in `mqtt_actor` across `.await` points. | Set `#[embassy_executor::task(stack_size = 8192)]` on `mqtt_task` and `stack_size = 4096` on `dht22_task`. |
| **MEDIUM** | Fixed 3-second WiFi retry delay (no backoff) | Aggressive retry wastes power during prolonged AP outage; may stress AP with rapid association attempts. | Implement exponential backoff: 3 s → 6 s → 12 s → 30 s → 60 s cap, reset on first success. |
| **MEDIUM** | QoS 0 for calibration commands (`cal/set`) | Calibration commands can be silently lost. Operator has no confirmation the command was received (the ACK cal/state is also QoS 0). | Upgrade `cal/set` subscribe to QoS 1 (`Session::subscribe_exact`), and publish cal/state at QoS 1. |

### 6.2 Suggested Improvements

| Area | Improvement | Effort | Benefit |
|------|------------|--------|---------|
| Watchdog | Monitor SPEED and LED actors | Low | Detect stall in event-processing pipeline |
| Watchdog | Add telemetry topic for WDT miss counts | Low | Remote diagnostics of task health trends |
| WiFi | Use scan results for AP selection | Medium | Graceful roaming in multi-AP deployments |
| WiFi | RSSI trend monitoring + proactive reassociation | Medium | Predict disconnection before TCP timeout |
| WiFi | Configurable credentials via MQTT or NVS | High | Avoid reflash for credential changes |
| MQTT | Implement `cal/set` retry with idempotent ACK | Low | Guarantee calibration commands are applied |
| MQTT | Publish queue stats (dropped count) | Low | Monitor for mailbox overflow |
| Memory | Set explicit heap size via linker script | Low | Remove magic constant `HEAP_SIZE` |
| Panic | Record panic info to RTC memory before reset | Medium | Post-mortem crash analysis after reboot |
| Gate | Add minimum-object-length filter | Low | Reject speeds above theoretical maximum (e.g., dt < 50 us already, but add velocity cap) |

### 6.3 Monitoring and Diagnostics Additions

**Recommended new MQTT topics:**

| Topic | Payload | Interval | Retain |
|-------|---------|----------|--------|
| `{prefix}/status` | `"online"` / `"offline"` | On connect/disconnect | Yes |
| `{prefix}/diagnostics/heap_free` | `u32` (bytes) | 60 s | No |
| `{prefix}/diagnostics/wifi_rssi` | `i16` (dBm) | 30 s | No |
| `{prefix}/diagnostics/wdt_misses` | `JSON: {gate, dht22, mqtt}` | On threshold event | No |
| `{prefix}/diagnostics/uptime` | `u32` (seconds) | 60 s | No |

**Recommended logging additions:**
- Log MQTT mailbox drop count on each dropped message (increment a counter printed periodically, not per-drop to avoid log flooding).
- Log stack high-water mark after each task iteration (requires `esp-hal` stack watermark support on RISC-V).
- Log WiFi RSSI periodically (1-minute interval) in the net/mqtt task for trend analysis.

**System health aggregation:** A single `diagnostics/health` topic publishing a combined status bitfield every 60 seconds would allow Home Assistant (or any MQTT consumer) to assert "device is running normally" with a single sensor, without subscribing to all individual diagnostic topics.

---

## Appendix A: Task Dependency Graph

```
                         ┌──────────────┐
                         │ net_task     │  (drives embassy-net)
                         │ runner.run() │
                         └──────┬───────┘
                                │ provides Stack
                                ▼
┌──────────┐   events    ┌──────────────┐    MQTT    ┌──────────────┐
│ gate_task│──SPEED_QUEUE→│ speed_actor  │───MAILBOX──→│ mqtt_task    │────→ Broker
│  (x2)    │             │              │             │              │
└────┬─────┘             └──────────────┘             └──────────────┘
     │ LED_MAILBOX                                         ▲
     └────────────────────→┌──────────────┐                │
                          │ led_task     │              MQTT_MAILBOX
                          │              │                │
                          └──────────────┘     ┌──────────┴──────────┐
                                               │ dht22_task          │
                                               │ (temp/rh, 3s cycle) │
                                               └─────────────────────┘

WDT-monitored: gate_task, dht22_task, mqtt_task
Not monitored: speed_actor, led_task, net_task
```

## Appendix B: Event Timing Budgets

| Event | Typical Duration | Worst Case | WDT Margin |
|-------|-----------------|------------|-----------|
| Gate edge wait | <100 ms | 10.0 s | 11.0 s / 22 ticks |
| DHT22 read cycle | 3.0 s | 3.5 s | 4.5 s / 9 ticks |
| MQTT reconnect WiFi | 3-5 s | 3.0 s + infinite retry | 4.0 s / 8 ticks (reset on retry > 1) |
| MQTT actor tick | 300 ms | Depends on broker latency | N/A — per-iteration heartbeat |
| LED write | <1 ms (RMT DMA) | ~500 us | N/A — not monitored |

---

**Document generated from code analysis of commit `e0cc2c5`.**
**Author:** Embedded Firmware Reliability Specialist (automated analysis)
