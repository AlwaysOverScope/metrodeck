//! Identify which managed Infra *is* the machine this daemon runs on, and repair sessions that
//! were recorded without one.
//!
//! Sessions spawned without an explicit host fall back to the `local-default` placeholder
//! (`engine::spawn_agent`). That placeholder is not a real host, so the Agents tab — which groups
//! by the stored `host_id` — shows those sessions as if they lived somewhere other than the
//! homelab box they are actually running on. The records are wrong, not the view.

use std::collections::HashSet;

use metrodeck_protocol::{ManagedInfraMode, ManagedInfraSpec};

use crate::state::AppState;

/// Placeholder host id used when a session is spawned without an explicit host or Infra.
pub const LOCAL_DEFAULT_HOST_ID: &str = "local-default";

/// The embedded "local hosted" Infra is never a real target — `engine::spawn_agent` already
/// filters it out when choosing one, so self-detection must ignore it too.
pub(crate) const EMBEDDED_LOCAL_INFRA_ID: &str = "local-pc";

/// Addresses that resolve to this machine.
///
/// Uses the address the kernel picks for the default route, which is the machine's primary LAN
/// address. Deliberately not every interface address: a host typically also owns docker/bridge
/// addresses (172.17.x, 172.19.x ...) that would match unrelated Infra records and make the
/// answer ambiguous.
fn local_address_candidates() -> HashSet<String> {
    let mut out = HashSet::new();
    out.insert("127.0.0.1".to_string());
    out.insert("localhost".to_string());
    out.insert("::1".to_string());
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        // Connecting a UDP socket only assigns a local address; no packet is sent.
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                out.insert(addr.ip().to_string());
            }
        }
    }
    out
}

/// Hostnames of every endpoint an Infra advertises.
fn endpoint_hosts(infra: &ManagedInfraSpec) -> Vec<String> {
    std::iter::once(infra.endpoint.clone())
        .chain(infra.endpoints.iter().map(|e| e.url.clone()))
        .filter_map(|url| host_of_url(&url))
        .collect()
}

/// Extract the host portion of `scheme://host:port/...`, without pulling in a URL parser.
pub(crate) fn host_of_url(url: &str) -> Option<String> {
    let rest = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url)
        .trim();
    let rest = rest.split('/').next()?;
    let rest = rest.rsplit_once('@').map(|(_, h)| h).unwrap_or(rest);
    let host = if let Some(end) = rest.strip_prefix('[') {
        // IPv6 literal: [::1]:8420
        end.split(']').next()?.to_string()
    } else {
        rest.split(':').next()?.to_string()
    };
    let host = host.trim().to_ascii_lowercase();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

/// Pick the Infra that represents this machine, if that can be determined unambiguously.
///
/// Returns `None` rather than guessing when several Infras match: attributing sessions to the
/// wrong host is worse than leaving them on the placeholder.
pub fn self_infra_id(state: &AppState) -> Option<String> {
    let locals = local_address_candidates();
    let infras = state.store.list_managed_infras().ok()?;
    select_self_infra(&infras, &locals)
}

pub(crate) fn select_self_infra(
    infras: &[ManagedInfraSpec],
    locals: &HashSet<String>,
) -> Option<String> {
    let mut matches: Vec<&ManagedInfraSpec> = infras
        .iter()
        .filter(|i| i.id != EMBEDDED_LOCAL_INFRA_ID)
        .filter(|i| endpoint_hosts(i).iter().any(|h| locals.contains(h)))
        .collect();

    if matches.len() > 1 {
        // A control plane is the machine itself; prefer it over anything it merely hosts.
        let control: Vec<&ManagedInfraSpec> = matches
            .iter()
            .copied()
            .filter(|i| i.mode == ManagedInfraMode::ControlPlane)
            .collect();
        if control.len() == 1 {
            return Some(control[0].id.clone());
        }
        matches = control;
    }

    match matches.as_slice() {
        [only] => Some(only.id.clone()),
        _ => None,
    }
}

/// Re-attribute sessions recorded against the `local-default` placeholder to the Infra that is
/// actually this machine. Idempotent; returns how many records were repaired.
pub fn backfill_local_default_sessions(state: &AppState) -> usize {
    let Some(self_id) = self_infra_id(state) else {
        tracing::debug!(
            "no single Infra matches this machine's address; leaving `local-default` sessions alone"
        );
        return 0;
    };
    let Ok(sessions) = state.store.list_agent_sessions() else {
        return 0;
    };

    let mut repaired = 0usize;
    for mut spec in sessions {
        let placeholder = spec.host_id.trim().is_empty() || spec.host_id == LOCAL_DEFAULT_HOST_ID;
        if !placeholder || spec.infra_id.is_some() {
            continue;
        }
        spec.host_id = self_id.clone();
        spec.infra_id = Some(self_id.clone());
        spec.updated_at = chrono::Utc::now();
        let entity_id = spec.entity_id.clone();
        let project_id = spec.project_id.clone();
        if state.store.upsert_agent_session(spec).is_ok() {
            repaired += 1;
            let _ = state.store.append_event(
                "agent.host_reattributed",
                Some(entity_id.clone()),
                project_id,
                serde_json::json!({
                    "agent_id": entity_id,
                    "from_host_id": LOCAL_DEFAULT_HOST_ID,
                    "to_host_id": self_id,
                    "reason": "session runs on this machine but was recorded without a host",
                }),
            );
        }
    }

    if repaired > 0 {
        tracing::info!(
            repaired,
            self_infra = %self_id,
            "re-attributed sessions recorded against the `local-default` placeholder"
        );
    }
    repaired
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrodeck_protocol::{
        HealthState, InfraAuthMode, InfraConnectivityMode, InfraEndpointCandidate,
        InfraEndpointKind, SessionAllocationMode,
    };
    use std::collections::BTreeMap;

    fn infra(id: &str, mode: ManagedInfraMode, endpoint: &str) -> ManagedInfraSpec {
        ManagedInfraSpec {
            id: id.into(),
            name: id.into(),
            mode,
            endpoint: endpoint.into(),
            endpoints: vec![InfraEndpointCandidate {
                kind: InfraEndpointKind::Lan,
                url: endpoint.into(),
                priority: 10,
            }],
            connectivity: InfraConnectivityMode::LanOnly,
            auth_mode: InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: Vec::new(),
            has_credentials: false,
            health: HealthState::Healthy,
            version: None,
            last_seen_at: None,
            setup_state: None,
            setup_error: None,
            setup_steps: Vec::new(),
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: Vec::new(),
            metadata: BTreeMap::new(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    fn locals(addrs: &[&str]) -> HashSet<String> {
        addrs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn extracts_host_from_every_endpoint_shape() {
        assert_eq!(host_of_url("http://192.168.77.95:8430").as_deref(), Some("192.168.77.95"));
        assert_eq!(host_of_url("https://box.local/api").as_deref(), Some("box.local"));
        assert_eq!(host_of_url("http://[::1]:8420").as_deref(), Some("::1"));
        assert_eq!(host_of_url("192.168.1.9:8420").as_deref(), Some("192.168.1.9"));
        assert_eq!(host_of_url("").as_deref(), None);
    }

    #[test]
    fn identifies_this_machine_without_guessing_when_ambiguous() {
        let homelab = infra("homelab-5ee2ef81", ManagedInfraMode::ControlPlane, "http://192.168.77.95:8430");
        let embedded = infra("local-pc", ManagedInfraMode::LocalHosted, "http://172.19.0.1:8420");
        let remote = infra("other-box", ManagedInfraMode::HostNode, "http://10.0.0.7:8430");

        // The machine's own LAN address identifies it.
        assert_eq!(
            select_self_infra(
                &[homelab.clone(), embedded.clone(), remote.clone()],
                &locals(&["192.168.77.95"])
            )
            .as_deref(),
            Some("homelab-5ee2ef81")
        );

        // The embedded local-hosted Infra is never the answer, even though its address is local.
        assert_eq!(
            select_self_infra(&[embedded.clone()], &locals(&["172.19.0.1"])),
            None
        );

        // Nothing matches: leave sessions on the placeholder rather than inventing a host.
        assert_eq!(
            select_self_infra(&[homelab.clone(), remote.clone()], &locals(&["192.168.99.1"])),
            None
        );

        // Two equally plausible matches and no single control plane: refuse to guess.
        let second_node = infra("spare-node", ManagedInfraMode::HostNode, "http://192.168.77.95:8431");
        assert_eq!(
            select_self_infra(&[remote, second_node.clone()], &locals(&["192.168.77.95"])).as_deref(),
            Some("spare-node"),
            "a single match is still unambiguous"
        );
        let third = infra("another-node", ManagedInfraMode::HostNode, "http://192.168.77.95:8432");
        assert_eq!(
            select_self_infra(&[second_node, third], &locals(&["192.168.77.95"])),
            None,
            "two host nodes on this address is ambiguous; do not pick one"
        );
    }
}
