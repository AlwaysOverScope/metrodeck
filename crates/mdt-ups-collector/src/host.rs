use mdt_sdk::{ComputeTelemetry, HealthState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// Parsed memory metrics from `/proc/meminfo` (in MiB).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemInfo {
    pub total_mb: u64,
    pub available_mb: u64,
    pub used_mb: u64,
}

/// Parsed 1m / 5m / 15m load averages from `/proc/loadavg`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadAvg {
    pub one: f64,
    pub five: f64,
    pub fifteen: f64,
}

/// Single thermal zone reading from `/sys/class/thermal/thermal_zone*`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThermalReading {
    pub zone: String,
    pub kind: String,
    pub temp_c: f64,
}

/// Combined host metrics snapshot collected from Linux sysfs/procfs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HostMetrics {
    pub compute: ComputeTelemetry,
    pub loadavg: Option<LoadAvg>,
    pub cpu_cores: usize,
    pub thermal_zones: Vec<ThermalReading>,
}

/// Parse `/proc/meminfo` contents into total/available/used MiB.
pub fn parse_meminfo(contents: &str) -> Option<MemInfo> {
    let mut values_kb: BTreeMap<&str, u64> = BTreeMap::new();
    for line in contents.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let kb = rest
            .split_whitespace()
            .next()
            .and_then(|num| num.parse::<u64>().ok());
        if let Some(val) = kb {
            values_kb.insert(key.trim(), val);
        }
    }

    let total_kb = *values_kb.get("MemTotal")?;
    let available_kb = values_kb.get("MemAvailable").copied().unwrap_or_else(|| {
        let free = values_kb.get("MemFree").copied().unwrap_or(0);
        let buffers = values_kb.get("Buffers").copied().unwrap_or(0);
        let cached = values_kb.get("Cached").copied().unwrap_or(0);
        free.saturating_add(buffers).saturating_add(cached)
    });

    let used_kb = total_kb.saturating_sub(available_kb);
    Some(MemInfo {
        total_mb: total_kb / 1024,
        available_mb: available_kb / 1024,
        used_mb: used_kb / 1024,
    })
}

/// Parse `/proc/loadavg` contents into 1m, 5m, and 15m load averages.
pub fn parse_loadavg(contents: &str) -> Option<LoadAvg> {
    let mut parts = contents.split_whitespace();
    let one: f64 = parts.next()?.parse().ok()?;
    let five: f64 = parts.next()?.parse().ok()?;
    let fifteen: f64 = parts.next()?.parse().ok()?;
    if !(one.is_finite() && five.is_finite() && fifteen.is_finite()) {
        return None;
    }
    Some(LoadAvg { one, five, fifteen })
}

/// Parse `/proc/uptime` contents into integer uptime seconds.
pub fn parse_uptime(contents: &str) -> Option<u64> {
    let first = contents.split_whitespace().next()?;
    let secs: f64 = first.parse().ok()?;
    if secs.is_finite() && secs >= 0.0 {
        Some(secs.floor() as u64)
    } else {
        None
    }
}

/// Parse a raw `/sys/class/thermal/thermal_zone*/temp` value (typically millidegrees Celsius).
pub fn parse_thermal_temp_c(raw: &str) -> Option<f64> {
    let parsed: f64 = raw.trim().parse().ok()?;
    if !parsed.is_finite() {
        return None;
    }
    let temp_c = if parsed.abs() > 1000.0 {
        parsed / 1000.0
    } else {
        parsed
    };
    if (-50.0..=200.0).contains(&temp_c) {
        Some((temp_c * 10.0).round() / 10.0)
    } else {
        None
    }
}

/// Read all thermal zones under `/sys/class/thermal` (or a custom directory for testing).
pub fn read_thermal_zones(sys_thermal_dir: &Path) -> Vec<ThermalReading> {
    let Ok(entries) = fs::read_dir(sys_thermal_dir) else {
        return Vec::new();
    };
    let mut readings = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("thermal_zone") {
            continue;
        }
        let zone_path = entry.path();
        let Ok(raw_temp) = fs::read_to_string(zone_path.join("temp")) else {
            continue;
        };
        let Some(temp_c) = parse_thermal_temp_c(&raw_temp) else {
            continue;
        };
        let kind = fs::read_to_string(zone_path.join("type"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "unknown".to_string());
        readings.push(ThermalReading {
            zone: name,
            kind,
            temp_c,
        });
    }
    readings.sort_by(|a, b| a.zone.cmp(&b.zone));
    readings
}

/// Collect live host telemetry from Linux `/proc` and `/sys/class/thermal`.
pub fn collect_host_metrics() -> HostMetrics {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    let mem = fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| parse_meminfo(&s));
    let loadavg = fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| parse_loadavg(&s));
    let uptime_sec = fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| parse_uptime(&s));
    let thermal_zones = read_thermal_zones(Path::new("/sys/class/thermal"));

    let cpu_usage_pct = loadavg.as_ref().map(|l| {
        let pct = (l.one / cpu_cores as f64) * 100.0;
        ((pct.clamp(0.0, 100.0)) * 10.0).round() / 10.0
    });
    let max_temp = thermal_zones
        .iter()
        .map(|z| z.temp_c)
        .reduce(f64::max);

    let compute = ComputeTelemetry {
        cpu_usage_pct,
        memory_used_mb: mem.as_ref().map(|m| m.used_mb),
        memory_total_mb: mem.as_ref().map(|m| m.total_mb),
        disk_used_gb: None,
        disk_total_gb: None,
        temperature_c: max_temp,
        uptime_sec,
        active_vms: None,
        ..Default::default()
    };

    HostMetrics {
        compute,
        loadavg,
        cpu_cores,
        thermal_zones,
    }
}

/// Derive a `HealthState` for a Linux homelab host from its `ComputeTelemetry`.
pub fn derive_host_health(compute: &ComputeTelemetry) -> HealthState {
    let mem_pct = match (compute.memory_used_mb, compute.memory_total_mb) {
        (Some(used), Some(total)) if total > 0 => Some((used as f64 / total as f64) * 100.0),
        _ => None,
    };

    if compute.temperature_c.is_some_and(|t| t >= 90.0)
        || mem_pct.is_some_and(|m| m >= 95.0)
    {
        return HealthState::Critical;
    }

    if compute.temperature_c.is_some_and(|t| t >= 75.0)
        || mem_pct.is_some_and(|m| m >= 85.0)
        || compute.cpu_usage_pct.is_some_and(|c| c >= 90.0)
    {
        return HealthState::Warning;
    }

    if compute.memory_total_mb.is_some()
        || compute.uptime_sec.is_some()
        || compute.cpu_usage_pct.is_some()
    {
        HealthState::Healthy
    } else {
        HealthState::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_meminfo_with_memavailable() {
        let sample = "\
MemTotal:       32768000 kB
MemFree:         4096000 kB
MemAvailable:   20480000 kB
Buffers:          512000 kB
Cached:         12288000 kB
";
        let mem = parse_meminfo(sample).unwrap();
        assert_eq!(mem.total_mb, 32000);
        assert_eq!(mem.available_mb, 20000);
        assert_eq!(mem.used_mb, 12000);
    }

    #[test]
    fn parses_proc_loadavg_and_uptime() {
        let load = parse_loadavg("1.42 0.98 0.75 2/412 19843\n").unwrap();
        assert!((load.one - 1.42).abs() < 1e-6);
        assert!((load.five - 0.98).abs() < 1e-6);
        assert!((load.fifteen - 0.75).abs() < 1e-6);

        let up = parse_uptime("123456.78 987654.32\n").unwrap();
        assert_eq!(up, 123_456);
    }

    #[test]
    fn parses_thermal_millidegrees_and_derives_health() {
        assert_eq!(parse_thermal_temp_c("48500\n"), Some(48.5));
        assert_eq!(parse_thermal_temp_c("52.3"), Some(52.3));

        let healthy = ComputeTelemetry {
            cpu_usage_pct: Some(22.0),
            memory_used_mb: Some(8000),
            memory_total_mb: Some(32000),
            temperature_c: Some(46.0),
            uptime_sec: Some(5000),
            ..Default::default()
        };
        assert_eq!(derive_host_health(&healthy), HealthState::Healthy);

        let hot = ComputeTelemetry {
            temperature_c: Some(92.0),
            ..healthy
        };
        assert_eq!(derive_host_health(&hot), HealthState::Critical);
    }
}
