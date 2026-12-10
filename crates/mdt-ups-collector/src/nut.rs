use mdt_sdk::{HealthState, UpsTelemetry};
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::{Component, Path};
use std::time::Duration;
use tokio::process::Command;

const UPSC_TIMEOUT: Duration = Duration::from_secs(15);
const SAFE_UPSC_ENV_VARS: &[&str] = &["PATH", "LANG", "LC_ALL"];

/// Validate a `upsc` executable path/name (non-empty, no leading `-`, no control chars, no `..`).
pub fn validate_upsc_bin(upsc_bin: &str) -> Result<&str> {
    let trimmed = upsc_bin.trim();
    if trimmed.is_empty() {
        bail!("invalid upsc_bin: must not be empty");
    }
    if trimmed.starts_with('-') {
        bail!("invalid upsc_bin: must not start with '-'");
    }
    if trimmed.chars().any(|c| c.is_control()) {
        bail!("invalid upsc_bin: must not contain control characters");
    }
    if Path::new(trimmed)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        bail!("invalid upsc_bin: must not contain '..' path traversal");
    }
    Ok(trimmed)
}

/// Validate a NUT UPS identifier (e.g. `cyberpower@localhost`): non-empty, no leading `-`,
/// no whitespace or control characters.
pub fn validate_ups_name(ups_name: &str) -> Result<&str> {
    let trimmed = ups_name.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        bail!("invalid ups_name: empty or too long");
    }
    if trimmed.starts_with('-') {
        bail!("invalid ups_name: must not start with '-'");
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        bail!("invalid ups_name: must not contain whitespace or control characters");
    }
    Ok(trimmed)
}

/// Parse raw stdout from NUT `upsc <ups_name>` into `UpsTelemetry`.
///
/// Typical `upsc` lines follow `key: value`, e.g.:
/// ```text
/// battery.charge: 100
/// battery.runtime: 2415
/// input.voltage: 121.4
/// ups.load: 24
/// ups.realpower: 165.0
/// ups.status: OL CHRG
/// ```
pub fn parse_upsc_output(raw: &str) -> UpsTelemetry {
    let mut kv: BTreeMap<&str, &str> = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once(':') {
            let key = key.trim();
            let value = value.trim();
            if !key.is_empty() && !value.is_empty() {
                kv.insert(key, value);
            }
        }
    }

    let status = kv.get("ups.status").copied().unwrap_or("").to_string();
    let battery_charge_pct = kv
        .get("battery.charge")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite());
    let battery_runtime_sec = kv
        .get("battery.runtime")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| v.round() as u64);
    let load_pct = kv
        .get("ups.load")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite());
    let input_voltage = kv
        .get("input.voltage")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite());

    // Prefer direct `ups.realpower`, then `ups.power`, then derive from `ups.realpower.nominal * load / 100`.
    let output_watts = kv
        .get("ups.realpower")
        .or_else(|| kv.get("ups.power"))
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .or_else(|| {
            let nominal = kv
                .get("ups.realpower.nominal")
                .or_else(|| kv.get("ups.power.nominal"))
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite())?;
            let load = load_pct?;
            let derived = ((nominal * (load / 100.0)) * 10.0).round() / 10.0;
            derived.is_finite().then_some(derived)
        });

    UpsTelemetry {
        status,
        battery_charge_pct,
        battery_runtime_sec,
        load_pct,
        input_voltage,
        output_watts,
    }
}

/// Derive an operational `HealthState` from NUT `UpsTelemetry`.
pub fn derive_ups_health(ups: &UpsTelemetry) -> HealthState {
    let tokens: Vec<&str> = ups.status.split_whitespace().collect();
    if tokens.is_empty() {
        return HealthState::Unknown;
    }

    let has = |flag: &str| tokens.iter().any(|t| t.eq_ignore_ascii_case(flag));

    if has("LB")
        || has("FSD")
        || has("OVER")
        || has("RB")
        || has("OFF")
        || ups.battery_charge_pct.is_some_and(|c| c < 20.0)
    {
        return HealthState::Critical;
    }

    if has("OB")
        || has("DISCHRG")
        || has("BYPASS")
        || has("TRIM")
        || has("BOOST")
        || ups.battery_charge_pct.is_some_and(|c| c < 50.0)
        || ups.load_pct.is_some_and(|l| l >= 85.0)
    {
        return HealthState::Warning;
    }

    if has("OL") {
        HealthState::Healthy
    } else {
        HealthState::Unknown
    }
}

/// Execute `upsc <ups_name>` and parse its output into `UpsTelemetry`.
pub async fn collect_ups_telemetry(upsc_bin: &str, ups_name: &str) -> Result<UpsTelemetry> {
    let bin = validate_upsc_bin(upsc_bin)?;
    let name = validate_ups_name(ups_name)?;

    let mut cmd = Command::new(bin);
    cmd.env_clear().kill_on_drop(true);
    for key in SAFE_UPSC_ENV_VARS {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }
    cmd.arg(name);

    let output = tokio::time::timeout(UPSC_TIMEOUT, cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("'{bin} {name}' timed out after {}s", UPSC_TIMEOUT.as_secs()))?
        .with_context(|| format!("spawn '{bin} {name}'"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "'{bin} {name}' failed ({}): {}",
            output.status,
            stderr.trim()
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_upsc_output(&stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_typical_cyberpower_nut_upsc_output() {
        let sample = "\
battery.charge: 100
battery.charge.low: 10
battery.charge.warning: 20
battery.mfr.date: CPS
battery.runtime: 2415
battery.runtime.low: 300
battery.type: PbAcid
battery.voltage: 27.1
device.mfr: CPS
device.model: CP1500PFCLCD
driver.name: usbhid-ups
input.voltage: 121.4
input.voltage.nominal: 120
ups.load: 24
ups.realpower.nominal: 900
ups.status: OL
";
        let ups = parse_upsc_output(sample);
        assert_eq!(ups.status, "OL");
        assert_eq!(ups.battery_charge_pct, Some(100.0));
        assert_eq!(ups.battery_runtime_sec, Some(2415));
        assert_eq!(ups.load_pct, Some(24.0));
        assert_eq!(ups.input_voltage, Some(121.4));
        // Derived from 900W nominal * 24% load = 216.0W
        assert_eq!(ups.output_watts, Some(216.0));
        assert_eq!(derive_ups_health(&ups), HealthState::Healthy);
    }

    #[test]
    fn parses_on_battery_and_low_battery_critical_states() {
        let on_battery = "\
ups.status: OB DISCHRG
battery.charge: 72
battery.runtime: 940
ups.load: 35
ups.realpower: 312.5
input.voltage: 0.0
";
        let ob = parse_upsc_output(on_battery);
        assert_eq!(ob.status, "OB DISCHRG");
        assert_eq!(ob.output_watts, Some(312.5));
        assert_eq!(derive_ups_health(&ob), HealthState::Warning);

        let low_batt = "\
ups.status: OB LB
battery.charge: 12
battery.runtime: 120
ups.load: 40
";
        let lb = parse_upsc_output(low_batt);
        assert_eq!(derive_ups_health(&lb), HealthState::Critical);
    }

    #[test]
    fn handles_malformed_and_partial_upsc_output_gracefully() {
        let partial = "\
# comment line
not-a-kv-line
ups.status: OL CHRG
battery.charge: not_a_number
battery.runtime: 1800.4
";
        let ups = parse_upsc_output(partial);
        assert_eq!(ups.status, "OL CHRG");
        assert_eq!(ups.battery_charge_pct, None);
        assert_eq!(ups.battery_runtime_sec, Some(1800));
        assert_eq!(ups.load_pct, None);
        assert_eq!(derive_ups_health(&ups), HealthState::Healthy);
    }

    #[test]
    fn nut_validators_reject_flags_and_control_chars() {
        assert!(validate_upsc_bin("upsc").is_ok());
        assert!(validate_upsc_bin("/usr/bin/upsc").is_ok());
        assert!(validate_upsc_bin("-V").is_err());
        assert!(validate_upsc_bin("upsc\n--help").is_err());
        assert!(validate_upsc_bin("../upsc").is_err());

        assert!(validate_ups_name("cyberpower@localhost").is_ok());
        assert!(validate_ups_name("-l").is_err());
        assert!(validate_ups_name("ups\0evil").is_err());
        assert!(validate_ups_name("ups name").is_err());
    }

    #[test]
    fn rejects_non_finite_derived_output_watts() {
        let overflow_sample = "\
ups.status: OL
ups.load: 100
ups.realpower.nominal: 1e308
";
        let ups = parse_upsc_output(overflow_sample);
        assert_eq!(ups.output_watts, None);
    }
}
