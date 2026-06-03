//! Shared protocol definitions for LightGate MQTT communication.
//!
//! This crate is `no_std` compatible and dependency-free, designed to be
//! used by both the ESP32-C6 firmware and the host application.
//!
//! # Topic naming convention
//!
//! All MQTT topics follow the pattern:
//!
//! ```text
//! {TOPIC_PREFIX}-{DEVICE_NONCE}/{suffix}
//! ```
//!
//! For gate-specific sensors:
//!
//! ```text
//! {TOPIC_PREFIX}-{DEVICE_NONCE}/gate{id}/{suffix}
//! ```

#![no_std]

extern crate alloc;

use alloc::string::String;
use core::fmt::Write;

// ── Device identity ─────────────────────────────────────────────────

/// Device identifier nonce.
///
/// Used to construct unique MQTT topics per device.
/// Must be a short hex string (default: `"a3f1"`).
pub const DEVICE_NONCE: &str = "a3f1";

/// MQTT topic prefix (without trailing dash or device nonce).
///
/// Full topic format: `{TOPIC_PREFIX}-{DEVICE_NONCE}/{suffix}`
pub const TOPIC_PREFIX: &str = "homeassistant/sensor/lightgate";

// ── Topic suffix constants ─────────────────────────────────────────

/// Gate speed state topic suffix (for use with `topic_for_gate`).
///
/// Full example: `homeassistant/sensor/lightgate-a3f1/gate0/speed/state`
pub const GATE_SPEED_TOPIC: &str = "speed/state";

/// Gate遮光时长 (dt) state topic suffix.
///
/// Full example: `homeassistant/sensor/lightgate-a3f1/gate0/dt/state`
pub const GATE_DT_TOPIC: &str = "dt/state";

/// Temperature state topic suffix.
///
/// Full example: `homeassistant/sensor/lightgate-a3f1/temp/state`
pub const TEMP_TOPIC: &str = "temp/state";

/// Relative humidity state topic suffix.
///
/// Full example: `homeassistant/sensor/lightgate-a3f1/rh/state`
pub const RH_TOPIC: &str = "rh/state";

/// Calibration state topic suffix.
///
/// Full example: `homeassistant/sensor/lightgate-a3f1/cal/state`
pub const CAL_STATE_TOPIC: &str = "cal/state";

/// Device status topic suffix (online/offline will message).
///
/// Full example: `homeassistant/sensor/lightgate-a3f1/status`
pub const STATUS_TOPIC: &str = "status";

/// Calibration set command topic suffix.
///
/// Full example: `homeassistant/sensor/lightgate-a3f1/cmd/cal/set`
pub const CMD_CAL_SET: &str = "cmd/cal/set";

/// Calibration get command topic suffix.
///
/// Full example: `homeassistant/sensor/lightgate-a3f1/cmd/cal/get`
pub const CMD_CAL_GET: &str = "cmd/cal/get";

// ── Payload format descriptions (documentation only) ───────────────

/// Format of speed payload: `"x.xx"` (m/s, rounded to 2 decimal places).
pub const SPEED_FORMAT: &str = "x.xx";

/// Format of dt (遮光时长) payload: `"xxx.xxx"` (ms, 3 decimal places).
pub const DT_FORMAT: &str = "xxx.xxx";

/// Format of combined speed+dt payload: `"speed,dt"`.
pub const SPEED_DT_FORMAT: &str = "speed,dt";

/// Format of x10-encoded value (temperature/humidity): `"xx.x"`.
pub const X10_FORMAT: &str = "xx.x";

// ── Topic helpers ─────────────────────────────────────────────────

/// Build a full MQTT topic for a device-level (non-gate) sensor or command.
///
/// # Examples
///
/// ```
/// use lightgate_protocol::*;
/// assert_eq!(topic_for_device("status"), "homeassistant/sensor/lightgate-a3f1/status");
/// assert_eq!(topic_for_device("cmd/cal/set"), "homeassistant/sensor/lightgate-a3f1/cmd/cal/set");
/// ```
pub fn topic_for_device(suffix: &str) -> String {
    let mut s = String::new();
    let _ = write!(s, "{}-{}/{}", TOPIC_PREFIX, DEVICE_NONCE, suffix);
    s
}

/// Build a full MQTT topic for a gate-specific sensor.
///
/// # Examples
///
/// ```
/// use lightgate_protocol::*;
/// assert_eq!(
///     topic_for_gate(0, "speed/state"),
///     "homeassistant/sensor/lightgate-a3f1/gate0/speed/state"
/// );
/// assert_eq!(
///     topic_for_gate(1, "dt/state"),
///     "homeassistant/sensor/lightgate-a3f1/gate1/dt/state"
/// );
/// ```
pub fn topic_for_gate(gate_id: u8, suffix: &str) -> String {
    let mut s = String::new();
    let _ = write!(
        s,
        "{}-{}/gate{}/{}",
        TOPIC_PREFIX, DEVICE_NONCE, gate_id, suffix
    );
    s
}

// ── Tests ──────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_nonce_is_hex() {
        assert!(!DEVICE_NONCE.is_empty());
        for ch in DEVICE_NONCE.chars() {
            assert!(ch.is_ascii_hexdigit());
        }
    }

    #[test]
    fn topic_prefix_non_empty() {
        assert!(!TOPIC_PREFIX.is_empty());
        assert!(!TOPIC_PREFIX.ends_with('-'));
        assert!(!TOPIC_PREFIX.ends_with('/'));
    }

    #[test]
    fn topic_for_device_status() {
        let t = topic_for_device("status");
        assert_eq!(t, "homeassistant/sensor/lightgate-a3f1/status");
    }

    #[test]
    fn topic_for_device_cmd_cal_set() {
        let t = topic_for_device("cmd/cal/set");
        assert_eq!(t, "homeassistant/sensor/lightgate-a3f1/cmd/cal/set");
    }

    #[test]
    fn topic_for_device_cmd_cal_get() {
        let t = topic_for_device("cmd/cal/get");
        assert_eq!(t, "homeassistant/sensor/lightgate-a3f1/cmd/cal/get");
    }

    #[test]
    fn topic_for_device_cal_state() {
        let t = topic_for_device("cal/state");
        assert_eq!(t, "homeassistant/sensor/lightgate-a3f1/cal/state");
    }

    #[test]
    fn topic_for_device_temp() {
        let t = topic_for_device("temp/state");
        assert_eq!(t, "homeassistant/sensor/lightgate-a3f1/temp/state");
    }

    #[test]
    fn topic_for_device_rh() {
        let t = topic_for_device("rh/state");
        assert_eq!(t, "homeassistant/sensor/lightgate-a3f1/rh/state");
    }

    #[test]
    fn topic_for_gate_speed() {
        let t = topic_for_gate(0, "speed/state");
        assert_eq!(t, "homeassistant/sensor/lightgate-a3f1/gate0/speed/state");
    }

    #[test]
    fn topic_for_gate_dt() {
        let t = topic_for_gate(1, "dt/state");
        assert_eq!(t, "homeassistant/sensor/lightgate-a3f1/gate1/dt/state");
    }

    #[test]
    fn topic_for_gate_speed_uses_constants() {
        let t0 = topic_for_gate(0, GATE_SPEED_TOPIC);
        assert_eq!(t0, "homeassistant/sensor/lightgate-a3f1/gate0/speed/state");

        let t1 = topic_for_gate(1, GATE_DT_TOPIC);
        assert_eq!(t1, "homeassistant/sensor/lightgate-a3f1/gate1/dt/state");
    }

    #[test]
    fn topic_for_device_uses_constants() {
        let t = topic_for_device(STATUS_TOPIC);
        assert_eq!(t, "homeassistant/sensor/lightgate-a3f1/status");

        let t = topic_for_device(TEMP_TOPIC);
        assert_eq!(t, "homeassistant/sensor/lightgate-a3f1/temp/state");

        let t = topic_for_device(RH_TOPIC);
        assert_eq!(t, "homeassistant/sensor/lightgate-a3f1/rh/state");

        let t = topic_for_device(CAL_STATE_TOPIC);
        assert_eq!(t, "homeassistant/sensor/lightgate-a3f1/cal/state");
    }

    #[test]
    fn device_topic_contains_nonce() {
        let t = topic_for_device("test");
        assert!(t.contains(DEVICE_NONCE));
    }

    #[test]
    fn gate_topic_contains_nonce() {
        let t = topic_for_gate(0, "test");
        assert!(t.contains(DEVICE_NONCE));
    }
}
