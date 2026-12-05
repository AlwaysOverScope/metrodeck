use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::{HostError, HostResult};

/// Allowed environment variable prefixes for reading host-side provider tokens.
/// Prevents arbitrary host environment variables (e.g. `AWS_SECRET_ACCESS_KEY`,
/// `METRODECK_VAULT_PASSPHRASE` is not prefixed unless opted in — wait, we block
/// arbitrary env names outside these explicit infra prefixes).
pub const ALLOWED_SECRET_ENV_PREFIXES: &[&str] = &[
    "PVE_",
    "PROXMOX_",
    "CLOUD_",
    "METRODECK_",
    "AE_INFRA_",
];

/// Validate an SSH target (`host` or `user@host`).
/// Rejects leading `-` (SSH option injection), whitespace, control chars, and shell metacharacters.
pub fn validate_ssh_target(target: &str) -> HostResult<&str> {
    let t = target.trim();
    if t.is_empty() || t.len() > 255 {
        return Err(HostError::Config("invalid ssh_target: empty or too long".into()));
    }
    if t.starts_with('-') {
        return Err(HostError::Config(
            "invalid ssh_target: must not start with '-'".into(),
        ));
    }
    if t.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(HostError::Config(
            "invalid ssh_target: must not contain whitespace or control characters".into(),
        ));
    }

    let (user_opt, host) = match t.split_once('@') {
        Some((u, h)) => {
            if h.contains('@') {
                return Err(HostError::Config(
                    "invalid ssh_target: multiple '@' characters".into(),
                ));
            }
            (Some(u), h)
        }
        None => (None, t),
    };

    if let Some(user) = user_opt {
        if user.is_empty()
            || user.starts_with('-')
            || !user
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(HostError::Config(
                "invalid ssh_target: illegal characters in username".into(),
            ));
        }
    }

    if host.is_empty() || host.starts_with('-') {
        return Err(HostError::Config(
            "invalid ssh_target: invalid hostname".into(),
        ));
    }
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'_'))
    {
        return Err(HostError::Config(
            "invalid ssh_target: illegal characters in hostname".into(),
        ));
    }

    Ok(t)
}

/// Validate a systemd unit name (`^[A-Za-z0-9@._-]+\.service$`, no leading `-`, no `..`).
pub fn validate_systemd_unit(unit: &str) -> HostResult<&str> {
    if unit.is_empty() || unit.len() > 128 {
        return Err(HostError::Config(
            "invalid systemd_unit: empty or too long".into(),
        ));
    }
    if unit.starts_with('-') || unit.contains("..") {
        return Err(HostError::Config(
            "invalid systemd_unit: must not start with '-' or contain '..'".into(),
        ));
    }
    let Some(stem) = unit.strip_suffix(".service") else {
        return Err(HostError::Config(
            "invalid systemd_unit: must end with '.service'".into(),
        ));
    };
    if stem.is_empty()
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'_' | b'-'))
    {
        return Err(HostError::Config(
            "invalid systemd_unit: contains disallowed characters".into(),
        ));
    }
    Ok(unit)
}

/// Validate a local host systemd unit name.
/// Enforces `validate_systemd_unit` AND restricts unit names to managed service prefixes
/// (`metrodeck-`, `ae-`, `lockai`) so arbitrary system services (like `sshd.service`) cannot be stopped/started.
pub fn validate_local_systemd_unit(unit: &str) -> HostResult<&str> {
    let valid = validate_systemd_unit(unit)?;
    let allowed = valid.starts_with("metrodeck-")
        || valid.starts_with("ae-")
        || valid == "lockai.service"
        || valid.starts_with("lockai-")
        || valid.starts_with("lockai@");
    if !allowed {
        return Err(HostError::Config(format!(
            "disallowed local systemd_unit '{valid}': must be prefixed with 'metrodeck-', 'ae-', or 'lockai'"
        )));
    }
    Ok(valid)
}

/// Strict container runtime allowlist: only `"docker"` or `"podman"`.
pub fn validate_docker_runtime(runtime: &str) -> HostResult<&'static str> {
    match runtime {
        "docker" => Ok("docker"),
        "podman" => Ok("podman"),
        other => Err(HostError::Config(format!(
            "unsupported container runtime '{other}': must be 'docker' or 'podman'"
        ))),
    }
}

/// Validate Docker/Podman container name (`^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$`).
pub fn validate_docker_name(name: &str) -> HostResult<&str> {
    if name.is_empty() || name.len() > 128 {
        return Err(HostError::Config(
            "invalid container_name: empty or too long".into(),
        ));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(HostError::Config(
            "invalid container_name: must start with an ASCII letter or digit".into(),
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(HostError::Config(
            "invalid container_name: contains disallowed characters".into(),
        ));
    }
    Ok(name)
}

/// Validate Docker/Podman image reference (no leading `-`, no whitespace/control chars).
pub fn validate_docker_image(image: &str) -> HostResult<&str> {
    if image.is_empty() || image.len() > 256 {
        return Err(HostError::Config(
            "invalid docker image: empty or too long".into(),
        ));
    }
    if image.starts_with('-') {
        return Err(HostError::Config(
            "invalid docker image: must not start with '-'".into(),
        ));
    }
    if image.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(HostError::Config(
            "invalid docker image: must not contain whitespace or control characters".into(),
        ));
    }
    if !image
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'@' | b'-'))
    {
        return Err(HostError::Config(
            "invalid docker image: contains disallowed characters".into(),
        ));
    }
    Ok(image)
}

/// Validate Docker `-p` publish_port spec (no leading `-`, no whitespace/control chars).
pub fn validate_docker_publish_port(port: &str) -> HostResult<&str> {
    if port.is_empty() || port.len() > 128 || port.starts_with('-') {
        return Err(HostError::Config(
            "invalid publish_port: empty, too long, or starts with '-'".into(),
        ));
    }
    if !port
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'/' | b'-' | b'[' | b']'))
    {
        return Err(HostError::Config(
            "invalid publish_port: contains disallowed characters".into(),
        ));
    }
    Ok(port)
}

/// Validate an environment variable name used for reading provider secrets.
/// Only allows explicit infra prefixes (`PVE_`, `PROXMOX_`, `CLOUD_`, `METRODECK_`, `AE_INFRA_`).
pub fn validate_secret_env_name(env_name: &str) -> HostResult<&str> {
    let trimmed = env_name.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(HostError::Config(
            "invalid secret env var name: empty or too long".into(),
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(HostError::Config(format!(
            "invalid secret env var name '{trimmed}': must match [A-Z0-9_]+"
        )));
    }
    if !ALLOWED_SECRET_ENV_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
    {
        return Err(HostError::Config(format!(
            "disallowed secret env var '{trimmed}': must start with one of {}",
            ALLOWED_SECRET_ENV_PREFIXES.join(", ")
        )));
    }
    Ok(trimmed)
}

/// Validate a Proxmox node name (`^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$`, no `..`).
pub fn validate_pve_node(node: &str) -> HostResult<&str> {
    if node.is_empty() || node.len() > 63 || node.contains("..") {
        return Err(HostError::Config(
            "invalid proxmox node: empty, too long, or contains '..'".into(),
        ));
    }
    let bytes = node.as_bytes();
    if !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(HostError::Config(format!(
            "invalid proxmox node '{node}': must match ^[A-Za-z0-9][A-Za-z0-9._-]{{0,62}}$"
        )));
    }
    Ok(node)
}

/// Validate a Proxmox `vm_type` (`"qemu"` or `"lxc"`).
pub fn validate_pve_vm_type(vm_type: &str) -> HostResult<&'static str> {
    match vm_type {
        "qemu" => Ok("qemu"),
        "lxc" => Ok("lxc"),
        other => Err(HostError::Config(format!(
            "invalid proxmox vm_type '{other}': must be 'qemu' or 'lxc'"
        ))),
    }
}

/// Validate a Proxmox VMID (positive integer / ASCII digits only).
pub fn validate_pve_vmid(val: &serde_json::Value, field: &str) -> HostResult<u64> {
    let parsed = if let Some(n) = val.as_u64() {
        Some(n)
    } else if let Some(s) = val.as_str() {
        if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
            s.parse::<u64>().ok()
        } else {
            None
        }
    } else {
        None
    };

    match parsed {
        Some(id) if id > 0 => Ok(id),
        _ => Err(HostError::Config(format!(
            "invalid proxmox {field}: must be a positive digits-only integer"
        ))),
    }
}

/// Validate a URL path segment identifier (e.g. `sandbox_id`, `session_id`, `request_id`).
/// Allows only ASCII alphanumeric, `_`, and `-` (no `/`, `?`, `#`, `..`, whitespace).
pub fn validate_path_id<'a>(field: &str, id: &'a str) -> HostResult<&'a str> {
    if id.is_empty() || id.len() > 128 {
        return Err(HostError::Config(format!(
            "invalid {field}: empty or too long"
        )));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(HostError::Config(format!(
            "invalid {field}: must contain only ASCII alphanumeric, '_' or '-'"
        )));
    }
    Ok(id)
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    // 169.254.0.0/16 (link-local / cloud IMDS)
    if ip.is_link_local() {
        return true;
    }
    // 100.100.100.200 (Alibaba Cloud metadata)
    if ip == Ipv4Addr::new(100, 100, 100, 200) {
        return true;
    }
    // 0.0.0.0/8 (unspecified / current network)
    if ip.octets()[0] == 0 {
        return true;
    }
    false
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    let segs = ip.segments();
    // fe80::/10 (link-local)
    if (segs[0] & 0xffc0) == 0xfe80 {
        return true;
    }
    // fd00:ec2::254 (AWS IPv6 IMDS)
    if ip == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254) {
        return true;
    }
    if ip.is_unspecified() {
        return true;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(v4);
    }
    false
}

fn is_blocked_host_str(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "metadata.google.internal" | "metadata.goog" | "metadata" | "instance-data"
    ) {
        return true;
    }
    let unbracketed = lower
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&lower);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => is_blocked_ipv4(v4),
            IpAddr::V6(v6) => is_blocked_ipv6(v6),
        };
    }
    false
}

fn is_loopback_host(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower == "localhost" {
        return true;
    }
    let unbracketed = lower
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&lower);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        return ip.is_loopback();
    }
    false
}

/// Validate a remote infrastructure endpoint URL (Proxmox API, Cloud VM webhooks).
/// Requires `https://`, rejects embedded credentials, and blocks cloud metadata / link-local IPs.
pub fn validate_https_endpoint(raw: &str) -> HostResult<String> {
    let parsed = reqwest::Url::parse(raw.trim())
        .map_err(|e| HostError::Config(format!("invalid endpoint URL: {e}")))?;
    if parsed.scheme() != "https" {
        return Err(HostError::Config(format!(
            "endpoint URL must use https:// (got '{}')",
            parsed.scheme()
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(HostError::Config(
            "endpoint URL must not contain embedded credentials".into(),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| HostError::Config("endpoint URL missing host".into()))?;
    if is_blocked_host_str(host) {
        return Err(HostError::Config(format!(
            "endpoint host '{host}' is blocked (metadata/link-local address)"
        )));
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

/// Validate a `lock-ai` daemon endpoint URL.
/// Enforces `https://` for all non-loopback hosts; permits `http://` only for loopback
/// (`localhost`, `127.0.0.0/8`, `::1`). Always blocks metadata/link-local IPs.
pub fn validate_lockai_endpoint(raw: &str) -> HostResult<String> {
    let parsed = reqwest::Url::parse(raw.trim())
        .map_err(|e| HostError::Config(format!("invalid lock-ai endpoint URL: {e}")))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(HostError::Config(
            "lock-ai endpoint URL must not contain embedded credentials".into(),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| HostError::Config("lock-ai endpoint URL missing host".into()))?;
    if is_blocked_host_str(host) {
        return Err(HostError::Config(format!(
            "lock-ai endpoint host '{host}' is blocked (metadata/link-local address)"
        )));
    }
    match parsed.scheme() {
        "https" => {}
        "http" if is_loopback_host(host) => {}
        "http" => {
            return Err(HostError::Config(format!(
                "non-loopback lock-ai endpoint '{host}' must use https://"
            )));
        }
        other => {
            return Err(HostError::Config(format!(
                "unsupported lock-ai endpoint scheme '{other}'"
            )));
        }
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ssh_target_validation_blocks_injection() {
        assert!(validate_ssh_target("operator@10.20.0.50").is_ok());
        assert!(validate_ssh_target("homelab.local").is_ok());
        assert!(validate_ssh_target("-oProxyCommand=id").is_err());
        assert!(validate_ssh_target("user@-evil").is_err());
        assert!(validate_ssh_target("user@host;id").is_err());
        assert!(validate_ssh_target("user@host id").is_err());
        assert!(validate_ssh_target("user@host$(whoami)").is_err());
    }

    #[test]
    fn systemd_unit_validation_enforces_charset_and_local_allowlist() {
        assert!(validate_systemd_unit("lockai.service").is_ok());
        assert!(validate_systemd_unit("metrodeck-worker@1.service").is_ok());
        assert!(validate_systemd_unit("lockai.service; rm -rf /").is_err());
        assert!(validate_systemd_unit("-f.service").is_err());
        assert!(validate_systemd_unit("../sshd.service").is_err());
        assert!(validate_systemd_unit("lockai.timer").is_err());

        // Local allowlist blocks arbitrary system services
        assert!(validate_local_systemd_unit("lockai.service").is_ok());
        assert!(validate_local_systemd_unit("metrodeck-daemon.service").is_ok());
        assert!(validate_local_systemd_unit("ae-daemon.service").is_ok());
        assert!(validate_local_systemd_unit("sshd.service").is_err());
        assert!(validate_local_systemd_unit("systemd-journald.service").is_err());
    }

    #[test]
    fn docker_validation_blocks_flag_and_runtime_injection() {
        assert_eq!(validate_docker_runtime("docker").unwrap(), "docker");
        assert_eq!(validate_docker_runtime("podman").unwrap(), "podman");
        assert!(validate_docker_runtime("/bin/sh").is_err());
        assert!(validate_docker_runtime("bash").is_err());

        assert!(validate_docker_name("lockai-node1").is_ok());
        assert!(validate_docker_name("--privileged").is_err());
        assert!(validate_docker_name("bad name").is_err());

        assert!(validate_docker_image("ghcr.io/lock-ai/lock-ai:latest").is_ok());
        assert!(validate_docker_image("--entrypoint=/bin/sh").is_err());
        assert!(validate_docker_image("img\nevil").is_err());
    }

    #[test]
    fn secret_env_allowlist_blocks_arbitrary_env_vars() {
        assert!(validate_secret_env_name("PVE_API_SECRET").is_ok());
        assert!(validate_secret_env_name("PROXMOX_TOKEN").is_ok());
        assert!(validate_secret_env_name("CLOUD_WEBHOOK_TOKEN").is_ok());
        assert!(validate_secret_env_name("METRODECK_HOST_TOKEN").is_ok());
        assert!(validate_secret_env_name("AE_INFRA_TOKEN").is_ok());

        assert!(validate_secret_env_name("AWS_SECRET_ACCESS_KEY").is_err());
        assert!(validate_secret_env_name("HOME").is_err());
        assert!(validate_secret_env_name("OPENAI_API_KEY").is_err());
        assert!(validate_secret_env_name("PVE_bad-name").is_err());
    }

    #[test]
    fn endpoint_validation_blocks_http_and_metadata_ssrf() {
        assert!(validate_https_endpoint("https://proxmox.lan:8006/api2/json").is_ok());
        assert!(validate_https_endpoint("http://proxmox.lan:8006/api2/json").is_err());
        assert!(validate_https_endpoint("https://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_https_endpoint("https://[fe80::1]/api").is_err());
        assert!(validate_https_endpoint("https://[fd00:ec2::254]/latest").is_err());
        assert!(validate_https_endpoint("https://100.100.100.200/latest").is_err());
        assert!(validate_https_endpoint("https://metadata.google.internal/computeMetadata").is_err());

        assert!(validate_lockai_endpoint("http://127.0.0.1:7700").is_ok());
        assert!(validate_lockai_endpoint("http://localhost:7700").is_ok());
        assert!(validate_lockai_endpoint("http://[::1]:7700").is_ok());
        assert!(validate_lockai_endpoint("https://10.20.0.50:7700").is_ok());
        assert!(validate_lockai_endpoint("http://10.20.0.50:7700").is_err());
        assert!(validate_lockai_endpoint("https://169.254.169.254").is_err());
    }

    #[test]
    fn proxmox_and_lockai_path_segments_reject_traversal() {
        assert!(validate_pve_node("pve-01.lan").is_ok());
        assert!(validate_pve_node("../access/users").is_err());
        assert!(validate_pve_node("-bad").is_err());

        assert_eq!(validate_pve_vm_type("qemu").unwrap(), "qemu");
        assert_eq!(validate_pve_vm_type("lxc").unwrap(), "lxc");
        assert!(validate_pve_vm_type("qemu/../../access").is_err());

        assert_eq!(validate_pve_vmid(&json!(201), "vmid").unwrap(), 201);
        assert_eq!(validate_pve_vmid(&json!("201"), "vmid").unwrap(), 201);
        assert!(validate_pve_vmid(&json!("201/../status"), "vmid").is_err());
        assert!(validate_pve_vmid(&json!(0), "vmid").is_err());

        assert!(validate_path_id("sandbox_id", "sbx_01-abc").is_ok());
        assert!(validate_path_id("sandbox_id", "../admin").is_err());
        assert!(validate_path_id("session_id", "s1?foo=bar").is_err());
        assert!(validate_path_id("session_id", "s1#frag").is_err());
    }
}
