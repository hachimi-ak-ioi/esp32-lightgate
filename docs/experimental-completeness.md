# LightGate Experimental Completeness Analysis

**Analyzed components:**
- `host/src/calibration.rs` -- Host-side OLS linear regression for calibration
- `host/src/momentum.rs` -- Momentum conservation state machine (4-slot dual-gate pairing)
- `esp32-hardware/src/gate.rs` -- ESP32 gate edge detection + debounce + speed calculation
- `esp32-hardware/src/calibration.rs` -- Per-gate calibration parameter storage and validation
- `host/scripts/simulate_cal.py` -- Calibration test data simulator (MQTT or file output)
- `host/scripts/simulate_momentum.py` -- Momentum experiment MQTT simulator (8-event elastic collision)
- `host/scripts/_common.py` -- Shared MQTT/physics utilities for simulators

---

## 1. Calibration Quality Analysis

### 1.1 Minimum N for 95% Confidence

The OLS fit in `host/src/calibration.rs` estimates two parameters:

```
dt_meas = L_eff * (1/v_true) + tau_offset
```

| N | Degrees of Freedom | 95% CI Multiplier (t\*) | Recommendation |
|---|--------------------|-------------------------|----------------|
| 2 | 0 | Not defined (exact fit) | Reject -- no uncertainty estimate possible |
| 3 | 1 | 12.706 | Informative but extremely wide |
| 4 | 2 | 4.303 | Marginal |
| 5 | 3 | 3.182 | Acceptable minimum |
| 6 | 4 | 2.776 | Reasonable |
| 11 | 9 | 2.262 | Good (N > 10 ideal) |
| 21 | 19 | 2.093 | Excellent |

**Rule enforced by code:** The `fit()` function returns `Err` when `n < 2`. The calibration simulator (`simulate_cal.py`) independently enforces `len(heights) >= 2`.

**Guideline:**
- N > 5 (minimum): usable, but individual outliers can dominate
- N > 10 (ideal): regression is robust to 1-2 outliers; confidence intervals are tight enough for experiment-grade work
- For production grading, the host should warn when N < 6

### 1.2 Height Range

The physical model uses **free-fall velocity**:

```
v_true = sqrt(2 * g * h / 1000)   [h in mm, g = 9.81 m/s^2, v in m/s]
```

| Height (mm) | v_true (m/s) | dt for L_eff=10mm (us) | Notes |
|-------------|--------------|-----------------------|-------|
| 50 | 0.99 | 10101 | Too slow; air drag negligible but tape measure error large |
| 100 | 1.40 | 7143 | Minimum practical height |
| 200 | 1.98 | 5051 | Good mid-range point |
| 500 | 3.13 | 3195 | Near upper bound for desktop setups |
| 1000 | 4.43 | 2257 | Requires ~1m drop tower |
| 2000 | 6.26 | 1597 | Requires 2m structure; approaching terminal velocity of small objects |

**Recommended range:** 0.1 m to 2.0 m (100 mm to 2000 mm).

- Below 0.1 m: measurement noise dominates (short drop, manual release timing errors, air drag proportionally larger).
- Above 2.0 m: impractical for benchtop setups; non-negligible air resistance (drag force proportional to v^2 increases to ~2% of weight at 6 m/s for typical light-gate flags).
- **Minimum spread:** The height set should span at least a 10x range (e.g. 100 mm to 1000 mm) to constrain both slope and intercept well. A narrow range (e.g. 100-200 mm) leaves tau_offset poorly determined.

### 1.3 Outlier Detection: Residual > 3-sigma Marking

The current `fit()` function computes residuals per point:

```rust
// host/src/calibration.rs lines 86-89
for &(v_true_ms, dt_us) in points {
    let x = 1.0 / v_true_ms;
    let dt_fit = l_eff_um * x + tau_offset_us;
    let r = dt_us - dt_fit;
    residuals_us.push(r);
    ...
}
```

**Current state:** Residuals are computed and returned in `FitResult.residuals_us`, but **no automated outlier rejection** is implemented. The caller must inspect residuals manually.

**Recommendation:** Add an outlier rejection pass:

```
1. Fit OLS on all N points
2. Compute residuals e_i
3. Compute sigma = sqrt(SS_res / (N - 2))
4. Mark point i as outlier if |e_i| > 3 * sigma
5. Optionally refit without outliers (with user confirmation)
```

The `test_outlier_effect` test confirms that a single outlier with 10x deviation degrades R^2 below 0.99, demonstrating the need for automated marking.

### 1.4 Uncertainty Propagation Formula

The measurement model and its variance:

**Measurement model:**
```
dt_meas = L_eff / v_true + tau_offset + epsilon    (epsilon ~ N(0, sigma^2))
```

**Fitted parameters (from OLS):**
```
L_eff_hat = (n*sum(xy) - sum(x)*sum(y)) / (n*sum(x^2) - (sum(x))^2)
tau_hat   = (sum(y) - L_eff_hat * sum(x)) / n
```

**Standard errors (homoskedastic assumption):**
```
sigma^2   = SS_res / (n - 2)                        (residual variance)
SE(L_eff) = sigma * sqrt(n / (n*sum(x^2) - (sum(x))^2))
SE(tau)   = sigma * sqrt(sum(x^2) / (n*sum(x^2) - (sum(x))^2))
```

**Velocity uncertainty (after calibration):**
For a single measurement with calibrated L_eff and tau:

```
v = L_eff / (dt_meas - tau)

sigma_v^2 / v^2 = (sigma_L / L_eff)^2
                + (sigma_dt / (dt_meas - tau))^2
                + (sigma_tau / (dt_meas - tau))^2
```

where sigma_L comes from the OLS SE(L_eff), sigma_tau from SE(tau), and sigma_dt is the gate timing resolution (1 us).

### 1.5 R-squared Interpretation Guidelines

The code computes:

```rust
r_squared = 1.0 - SS_res / SS_tot
```

| R^2 range | Interpretation | Action |
|-----------|---------------|--------|
| 0.999 - 1.000 | Excellent fit; model matches data within noise | Calibration accepted |
| 0.990 - 0.999 | Good fit; small systematic deviation | Investigate residuals for curvature (non-linear effects) |
| 0.950 - 0.990 | Moderate fit; significant scatter or mild curvature | Check for outliers, increase N, verify height accuracy |
| 0.800 - 0.950 | Poor fit; likely systematic error | Reject calibration; check setup (gate alignment, drop mechanism) |
| < 0.800 | Model invalid | Hardware issue; tau_offset or L_eff estimate unreliable |

**Important caveat:** With only 2 data points, R^2 = 1.0 exactly (zero degrees of freedom) -- this is meaningless and the code correctly returns a fit but the host should flag N=2 as non-credible.

### 1.6 Physical Sanity Bounds

The firmware in `esp32-hardware/src/calibration.rs` enforces:

```rust
pub fn is_valid(&self) -> bool {
    self.l_eff_um > 0
        && self.tau_offset_ns >= -1_000_000
        && self.tau_offset_ns <= 1_000_000
}
```

These firmware bounds are **very permissive** (allowing tau offsets up to +/-1000 us or 1 ms). The following tighter **physics-guided** bounds should be applied during data analysis:

| Parameter | Firmware Bound | Physics-Guided Bound | Rationale |
|-----------|---------------|---------------------|-----------|
| L_eff | > 0 (any positive) | [0.003, 0.050] m ([3000, 50000] um) | Typical IR gate gaps: 3-50 mm. Below 3 mm: sensor likely misaligned or direct contact. Above 50 mm: stray light, reduced SNR. |
| tau_offset | [-1000, +1000] us ([-1e6, 1e6] ns) | [-200, +200] us ([-200000, 200000] ns) | Sensor asymmetry from LED/detector pair is typically < 50 us. Above 200 us indicates a systematic issue (e.g. reflective mode misconfiguration, severe edge jitter). |

The test `test_typical_tau_offset_within_100_us` confirms typical values are well below +/-100 us.

---

## 2. Momentum Conservation Verification

### 2.1 Elastic Collision: Mass Ratio vs Velocity Ratio Matrix

The simulator (`simulate_momentum.py`) implements the 1D elastic collision solution:

```
v1' = (m1 - m2)/(m1 + m2) * v1 + 2*m2/(m1 + m2) * v2
v2' = 2*m1/(m1 + m2) * v1 + (m2 - m1)/(m1 + m2) * v2
```

In matrix form:

```
[v1']   =  [ (m1-m2)/(m1+m2)    2*m2/(m1+m2) ] [v1]
[v2']      [ 2*m1/(m1+m2)    (m2-m1)/(m1+m2) ] [v2]
```

**Special cases validated in code tests:**

| Test | m1 (g) | m2 (g) | v1 (m/s) | v2 (m/s) | v1' (m/s) | v2' (m/s) | Conservation result |
|------|--------|--------|----------|----------|-----------|-----------|-------------------|
| equal_mass_elastic | 50 | 50 | +1.0 | -1.0 | -1.0 | +1.0 | p_before = p_after = 0 |
| unequal_mass_elastic | 100 | 50 | +1.0 | 0.0 | +0.333 | +1.333 | p = 0.1 kg-m/s conserved |
| stationary_target | 50 | 50 | +2.0 | 0.0 | 0.0 | +2.0 | Full velocity swap |
| perfectly_inelastic | 50 | 50 | +2.0 | 0.0 | +1.0 (stick) | +1.0 (stick) | p conserved, KE halved |
| energy_conservation_elastic | 50 | 50 | +1.0 | -1.0 | -1.0 | +1.0 | KE conserved exactly |

**Verification criteria for a valid elastic collision experiment:**
- Relative momentum error < 5% (or better)
- KE mismatch < 5% (should be conserved for elastic)
- The ratio `v1' - v2' = -(v1 - v2)` (relative velocity reversal) should hold within experimental uncertainty

### 2.2 Inelastic Collision: KE Loss Verification

For a perfectly inelastic collision where the carts stick:

```
v_common = (m1*v1 + m2*v2) / (m1 + m2)
```

**KE loss fraction:**
```
KE_loss / KE_before = 1 - (v_common^2 * (m1 + m2)) / (m1*v1^2 + m2*v2^2)
```

For the equal-mass case with v2 = 0:
```
KE_loss / KE_before = 0.5   (50% of kinetic energy dissipated)
```

The `test_inelastic_collision` test confirms:
- Momentum conserved within machine epsilon
- KE_before = 2 * KE_after (50% loss) exactly
- error_pct is finite and reported

**Differentiator:** The key diagnostic distinguishing elastic from inelastic is KE conservation. The current `compute_momentum()` function only reports momentum error percentage. **Recommendation:** Add KE before/after to the `MomentumState` struct so the UI can display energy information.

### 2.3 1D Collision Assumption and Transverse Detection

The current design assumes purely 1D motion along the air track. Sources of transverse (non-axial) motion:

| Source | Effect | Mitigation |
|--------|--------|------------|
| Off-center release | Cart rotates, flag may not fully cover gate | Use guide rails; train users on centered release |
| Uneven air track | Cart drifts laterally | Level with bubble level; check before each run |
| Non-normal flag incidence | Effective L_eff appears shorter (cos(theta) factor) | Keep theta < 2 degrees (cos(2deg) = 0.9994, < 0.1% effect) |

**Cross-gate timing test:** The code has `detect_direction` logic (in `gate.rs` test section) that checks which gate triggers first. If an object triggers Gate1 before Gate0 when both should be Gate0-first, it indicates the object was released from the wrong side or the collision sent it backward unexpectedly. This is already surfaced in the UI via the sign toggle buttons.

**No transverse detection hardware exists** in the current setup. This is acceptable for an educational apparatus but should be documented as a limitation.

### 2.4 Air Track Leveling Sensitivity

The air track must be level to within approximately 0.1 degrees to avoid gravitational acceleration confounding the collision:

| Track tilt (deg) | Equivalent acceleration (m/s^2) | Effect on velocity over 0.5 m travel |
|------------------|-------------------------------|--------------------------------------|
| 0.0 | 0.00 | None (ideal) |
| 0.1 | 0.017 | v_change ~ 0.13 m/s (significant at v ~ 0.5 m/s) |
| 0.5 | 0.086 | v_change ~ 0.29 m/s (dominates at low speeds) |
| 1.0 | 0.171 | v_change ~ 0.41 m/s (unusable) |

**Conclusion:** The track must be leveled such that the vertical component of gravity over the inter-gate distance (< 0.5 m) produces a velocity change less than the measurement noise (typically 2-3%). This requires tilt < 0.1 degrees, achievable with a standard bubble level (0.05 deg/m graduation).

---

## 3. Error Budget

### 3.1 Velocity Error Budget Table

Each source contributes to uncertainty in the measured velocity. The fractional velocity error is:

```
sigma_v / v = sqrt(sum_i (s_i)^2)   where s_i = fractional contribution of source i
```

| Source | Typical Value | Effect on v | Effect on p (momentum) | Notes |
|--------|---------------|-------------|----------------------|-------|
| **L_eff uncertainty** | +/- 0.3 mm (3% of 10 mm) | +/- 3% | +/- 3% | Dominant systematic error; comes from OLS calibration SE(L_eff). At R^2 > 0.999 with N >= 10, this drops to +/- 0.1 mm (+/- 1%). |
| **tau offset uncertainty** | +/- 5 us | +/- 1% at 1 m/s (dt ~ 10 ms) | +/- 1% | Error is inversely proportional to dt (faster = worse). At 2 m/s: +/- 2%; at 0.5 m/s: +/- 0.5%. |
| **SYSTIMER drift** | 50 ppm (ESP32-C6 internal RC oscillator) | Negligible (< 0.005%) | Negligible | The 50 ppm drift over a 10 ms measurement window is 0.5 us -- far below the 1 us timing resolution. Can be ignored. |
| **Gate timing resolution** | 1 us (SYSTIMER tick) | Negligible (< 0.01% at 1 m/s) | Negligible | 1 us / 10000 us = 0.01%. Only matters at very high speeds (e.g. 20 m/s: 1 us / 500 us = 0.2%). |
| **Air resistance** | ~ 0.5% at 2 m/s for typical flag | +/- 0.5% | +/- 0.5% | Drag force F_drag = 0.5 * rho * C_d * A * v^2. At 2 m/s and typical flag area ~ 1 cm^2, drag ~ 0.5% of weight for a 50 g cart. Doubles every sqrt(2) in v. |
| **Flag width tolerance** | +/- 0.1 mm (1% of 10 mm) | +/- 1% | +/- 1% | Physical manufacturing tolerance on the flag. Dominates for slow speeds where dt is long. |

### 3.2 Combined Uncertainty

| Speed Regime | Dominant Error | Total sigma_v / v (typical) |
|-------------|---------------|---------------------------|
| Slow (v < 0.5 m/s) | Flag width tolerance | ~ 1.5% |
| Moderate (0.5 - 2.0 m/s) | L_eff uncertainty + flag tolerance | ~ 3.2% |
| Fast (2.0 - 6.0 m/s) | Air resistance + tau offset | ~ 3.4% |

**Baseline expectation:** Momentum conservation should hold to within **3-5%** for a well-calibrated system with N >= 10 calibration points, proper leveling, and the target at rest.

---

## 4. Edge Cases

### 4.1 Single Gate Event

**Code coverage:** `test_single_gate_event` confirms that a lone speed event on a gate does not produce a pair.

**Behavior:** The event is buffered in `pending[g]` as `(timestamp, speed)`. If no second event arrives within `PAIR_WINDOW` (500 ms), the pending value expires and is replaced by the next event.

**Risk:** If a cart has one flag strip break off, the system will continuously buffer and timeout single events without ever completing. The experiment should detect this and warn the user (e.g. "Only 1 event from Gate X; check flag strips").

### 4.2 Simultaneous Trigger (Wrong Event Order)

**Code coverage:** `test_wrong_event_order` verifies that Gate 1 firing before Gate 0 still correctly pairs and assigns v2 to the Gate 1 pair.

**Behavior:** Each gate maintains independent `pending` buffers. The order of slot assignment depends only on the number of completed pairs per gate, not on absolute wall-clock ordering.

**Real-world scenario:** Two carts released simultaneously with near-identical speeds may trigger both gates within the same microsecond window. The pairing logic is safe: each event goes to the appropriate gate's pending buffer, and the first pair from each gate occupies the "before" slot.

### 4.3 Velocity Near Zero

**Code coverage:**
- `test_speed_zero_dt_returns_zero` in `gate.rs` (dt = 0 -> v = 0)
- `test_stationary_target` in `momentum.rs` (v2 = 0)

**Behavior:**
- `apply()` in `esp32-hardware/src/calibration.rs`: if `dt_real_ns <= 0`, returns 0.
- `speed_mm_s()` in `gate.rs`: if dt_ns <= 0, returns 0.
- `feed_speed()` in `momentum.rs`: rejects speed <= 0.0 with `return (None, self.state())`.

**Risk:** A stationary cart (v = 0) cannot be measured via the gate timing method. The system relies on `set_speed("v2", 0.0)` for this case. The UI must provide a way to manually set zero velocity.

### 4.4 Extreme Velocity

**Code coverage:** `test_extreme_velocity` tests v = 10 m/s with both set_speed and feed_speed.

**Behavior:**
- At very high speeds, dt = L_eff / v becomes very small. For v = 10 m/s and L_eff = 10 mm: dt = 1000 us. The 220 us debounce delay then represents 22% of the total occlusion time, potentially causing a significant timing offset.
- The `speed_mm_s` function uses saturating arithmetic to prevent overflow (tested by `test_speed_large_leff_does_not_panic`).

**Warning:** The debounce delay (220 us) introduces a systematic bias at high speeds that is **not fully corrected by tau_offset**. The `wait_edge` function applies debounce after detecting the edge, which adds a constant delay to both enter and exit edge timestamps. If both edges have identical debounce delay, they cancel. If not, a residual offset remains that the calibration's tau_offset captures only partially.

### 4.5 Vibration

**Code coverage:** `test_debounce_glitch_on_third_sample` in `gate.rs`.

**Mechanism:** The edge detection pipeline implements a multi-level validation:

```
Armed -> EdgeDetected -> Debouncing (220 us settle) -> Confirmed (5 samples x 20 us) -> Fired
                                                                     |
                                                              SampleMismatch -> Clear
```

A glitch during the 5-sample confirmation window causes the edge to be rejected (`EdgeState::Clear`). The gate loop then restarts from `Armed`.

**Limitation:** If a vibration event is long enough (e.g. the cart bounces on the track), it could produce a valid-looking edge followed by a false exit. The system would record the bounce as a separate pass event. The pairing window (500 ms) provides some protection: if the spurious event is far enough from the real event, it will timeout unpaired.

### 4.6 Temperature Effects

**SYSTIMER drift:** The ESP32-C6's internal RC oscillator has a temperature coefficient of approximately 50 ppm / degree C. A 10-degree lab temperature swing (15 to 25 C) produces ~500 ppm shift. Over a 10 ms measurement, this is 5 us -- comparable to the tau_offset uncertainty.

**L_eff thermal expansion:** The gate frame (typically 3D printed PLA or aluminum) has CTE of ~ 20-25 ppm/C for aluminum, 50-80 ppm/C for PLA. A 10-mm gap changes by 0.5-0.8 um per degree C, negligible.

**Recommendation:** Let the ESP32 warm up for at least 5 minutes before performing calibration (allowing the internal oscillator to stabilize). This is a standard practice.

### 4.7 Power Cycle

**Behavior:** Calibration parameters are stored in memory (`static CAL_GATE0`, `CAL_GATE1` in `esp32-hardware/src/calibration.rs`) with defaults `(L_eff = 10000 um, tau = 0 ns)`. These defaults reset on power cycle.

**Risk:** If the user calibrates and then power-cycles, all calibration data is lost. The system falls back to nominal values, producing incorrect velocity readings without warning.

**Recommendation:** Implement non-volatile storage (NVS) for calibration parameters so they survive power cycles. The ESP32-C6 supports NVS via `esp_storage` / `nvs_flash`. A quick check: read from NVS on boot; if absent, use defaults; if present, restore.

---

## 5. Monte Carlo Approach

### 5.1 Methodology

A proper Monte Carlo simulation verifies the calibration regression by:

1. **Choose ground truth:** Set known L_eff and tau_offset values (e.g., L_eff = 10200 um, tau = -120 ns from the simulator defaults).
2. **Generate synthetic data:** For N heights in [100, 2000] mm, compute v_true = sqrt(2*g*h). Compute dt_clean = L_eff/v_true + tau_offset/1000.
3. **Inject measurement noise:** Add Gaussian noise with sigma = noise_pct * dt_clean / 100 (the simulator uses 2% by default).
4. **Fit the regression:** Run the OLS fit, record L_eff_hat, tau_hat, R^2.
5. **Repeat:** Run M = 1000 independent trials (each with fresh noise).
6. **Analyze recovery statistics:**

| Metric | Formula | Interpretation |
|--------|---------|----------------|
| Bias(L_eff) | mean(L_eff_hat) - L_eff_true | Systematic error in L_eff estimate; should be near 0 |
| RMSE(L_eff) | sqrt(mean((L_eff_hat - L_eff_true)^2)) | Total uncertainty including bias and variance |
| Coverage(95%) | fraction of trials where |L_eff_hat - L_eff_true| < 1.96 * SE | Should be ~95% if SE estimates are correct |
| tau bias | mean(tau_hat) - tau_true | Systematic error in tau; should be near 0 |

### 5.2 Current Implementation

The `test_noisy_data` test in `host/src/calibration.rs` already implements a single-pass version:

```rust
// 50 points, 2% Gaussian noise, L_eff = 10000 um
// Asserts relative error < 2%
```

This validates the regression at one noise level but does not analyze the statistical distribution. The Python simulator (`simulate_cal.py`) generates one dataset per invocation.

### 5.3 Recommended Monte Carlo Script

A standalone Python script `monte_carlo_calibration.py` should:

```
For N in [3, 5, 10, 20, 50]:
  For noise_pct in [0.5, 1.0, 2.0, 5.0]:
    Run 1000 trials:
      1. Generate N heights spaced log-uniform in [100, 2000] mm
      2. Add Gaussian noise at noise_pct
      3. Fit OLS, record L_eff, tau, R^2
      4. Check: |L_eff - true| < 2 * SE(L_eff) ?
      5. Check: |tau  - true| < 2 * SE(tau) ?
    Report: bias, RMSE, coverage probability for L_eff and tau
```

**Expected results:**
- With N = 5 and 2% noise: L_eff recovered to within ~5% in 95% of trials
- With N = 10 and 2% noise: L_eff recovered to within ~2% in 95% of trials
- With N = 20 and 2% noise: L_eff recovered to within ~1% in 95% of trials
- tau_offset requires N >= 10 for reliable recovery (needs data spanning a wide speed range)

### 5.4 Existing Code: Noise Model

The `_common.py` module provides the noise generation:

```python
def gauss_noise(sigma):
    """Box-Muller transform for Gaussian noise"""
    u1, u2 = random(), random()
    while u1 < 1e-12: u1 = random()
    return sigma * sqrt(-2.0 * log(u1)) * cos(2.0 * pi * u2)

def noisy_dt(nominal_dt_ms, noise_pct):
    """Adds relative Gaussian noise, floor at 0.001 ms"""
    sigma = nominal_dt_ms * noise_pct / 100.0
    return max(nominal_dt_ms + gauss_noise(sigma), 0.001)
```

This is the same model used by both simulators, so Monte Carlo results transfer directly to measured data.

---

## 6. Recommendations

### 6.1 Calibration Procedure Improvements

| Recommendation | Priority | Effort | Impact |
|---------------|----------|--------|--------|
| **Automatic outlier rejection** in host `fit()` function (3-sigma residual check) | High | Low (1 day) | Prevents single bad measurement from corrupting calibration |
| **N >= 6 minimum** enforced with a warning | High | Low (hours) | Prevents undetermined fits |
| **R^2 threshold check** after fit (warn if < 0.99) | Medium | Low (hours) | Catches systematic issues early |
| **NVS persistence** for calibration params on ESP32 | High | Medium (2-3 days) | Survives power cycles |
| **Asymmetric confidence intervals** via bootstrap | Low | Medium (3 days) | More accurate than OLS SE when residuals are non-Gaussian |
| **Weighted least squares** (weight by 1/v^2 to handle heteroskedasticity) | Medium | Medium (2 days) | More accurate at high speeds where noise is proportionally larger |

### 6.2 Diagnostics to Add

| Diagnostic | Where | Purpose |
|------------|-------|---------|
| Residual vs. fitted plot data in JSON response | `host/src/calibration.rs` FitResult | Visual outlier identification |
| Q-Q plot data for residual normality check | Host calibration API | Validate Gaussian noise assumption |
| Cook's distance for each calibration point | Host calibration API | Identify influential points |
| Calibration validity timestamp + experiment count | ESP32 calibration `/state` | Track calibration age |
| Built-in gravity check: measure g from linear fit of v^2 vs 2h | Host calibration API | Self-consistency check -- should yield 9.81 +/- 0.1 m/s^2 |

### 6.3 Automated Checks (to add to state machine)

| Check | Location | Trigger | Action |
|-------|----------|---------|--------|
| Single-event timeout warning | `momentum.rs` feed_speed | 2 consecutive timeouts on same gate without any pair | Show "Check flag strips" user alert |
| Cross-gate timing sanity | Host or UI | |v1 - v2| > 10 m/s | Show "Speed mismatch: verify collision setup" |
| Empty calibration warning | `calibration.rs` apply() | L_eff within 1% of default (10000) and R^2 not computed | Show "Using default calibration -- no calibration performed" |
| Momentum conservation fail | `momentum.rs` compute_momentum | error_pct > 10% | Show "Large momentum discrepancy: check track leveling, mass values, and direction signs" |

### 6.4 Momentum Experiment Enhancements

| Enhancement | Priority | Justification |
|-------------|----------|---------------|
| **Add KE before/after** to `MomentumState` struct | High | Currently only momentum error is reported; KE is the key differentiator between elastic and inelastic. The test code already computes it -- surface it to the UI. |
| **Velocity consistency check** (v1 and v2 raw pair values should match within ~5%) | Medium | If the two flag strips give very different speeds for the same pass, the flag may be damaged or the cart rotating. |
| **Elasticity classification** (elastic vs inelastic based on KE ratio) | Medium | Auto-classify the collision type and display "Elastic (KE conserved within X%)" or "Inelastic (KE loss = Y%)". |
| **Support for more than 2 pairs per gate** (if a cart oscillates and passes multiple times) | Low | Current design discards extra pairs. Could buffer them for post-experiment analysis. |

### 6.5 Documentation / User Guidance

| Topic | Audience | Format |
|-------|----------|--------|
| How to choose heights for calibration | Student/TA | Short text in UI: "Use 5-10 heights between 10 cm and 100 cm" |
| Interpreting R^2 | Student | "R^2 > 0.99 means your data fits the model well; lower values suggest measurement problems" |
| Sign convention for momentum | Student | Diagram showing positive direction convention with the two-gate layout |
| Air track leveling procedure | TA | Step-by-step: place cart at center, adjust feet until it stays stationary for 5 seconds |
| When to re-calibrate | TA | "After changing gates, after physical impacts, or if R^2 drops below 0.95 on a verification run" |

---

## Summary of Analysis

The LightGate system has a solid foundation: the OLS calibration is correctly implemented with good test coverage, the momentum state machine handles the dual-gate dual-flag pairing correctly, and the simulation scripts enable end-to-end testing. Key gaps to address are:

1. **No automated outlier rejection** in calibration fitting
2. **No NVS persistence** for calibration parameters (lost on power cycle)
3. **KE information not surfaced** in momentum experiment state
4. **No minimum-N warning** for credible calibration
5. **No automated diagnostics** (residual plots, Cook's distance, gravity consistency check)

With these additions, the system would transition from a working prototype to a robust educational physics apparatus suitable for classroom use.
