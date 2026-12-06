//! Least-privilege Policy Prover for `metrodeck`.
//!
//! Security invariants:
//! - Default posture is strictly `Deny` (`metrodeck` starts least-permissible).
//! - Explicit `Deny` rules always override `RequireApproval` and `Allow` rules.
//! - Expired temporary grants (`expires_at <= now`) are ignored automatically.
//! - External tools declare their required permissions, but cannot self-grant them.

use metrodeck_protocol::{
    PermissionRule, PolicyDecision, PolicyEffect, ToolDefinition, ToolTransport,
};
use chrono::{DateTime, Utc};

/// Context for evaluating whether a subject may invoke a capability.
#[derive(Debug, Clone)]
pub struct EvalContext<'a> {
    pub entity_id: Option<&'a str>,
    pub entity_kind: Option<&'a str>,
    pub role: Option<&'a str>,
    pub project_id: Option<&'a str>,
    pub capability: &'a str,
}

/// Stateless evaluator operating over the current set of persisted `PermissionRule`s
/// and optional `ToolDefinition` defaults.
pub struct PolicyProver;

impl PolicyProver {
    /// Evaluate a capability request against active rules and optional tool defaults.
    ///
    /// Precedence (fail-closed):
    /// 0. If a tool definition is supplied and disabled (`!tool.enabled`) -> `Deny`
    /// 1. Any matching non-expired `Deny` rule -> `Deny`
    /// 2. Any matching non-expired `RequireApproval` rule -> `RequireApproval`
    /// 3. Any matching non-expired `Allow` rule -> `Allow`
    /// 4. If a tool definition is supplied and enabled:
    ///    - If `tool.default_effect == RequireApproval` -> `RequireApproval`
    ///    - If `tool.default_effect == Allow` AND `tool.transport == ToolTransport::Builtin`
    ///      AND `!tool.declared_permissions.requires_operator_opt_in` -> `Allow`
    ///      (external tools cannot self-authorize via `default_effect: Allow` without an explicit policy rule)
    /// 5. Otherwise -> `Deny` (least-permissible default)
    pub fn evaluate(
        ctx: &EvalContext<'_>,
        rules: &[PermissionRule],
        tool: Option<&ToolDefinition>,
        now: DateTime<Utc>,
    ) -> PolicyDecision {
        if let Some(t) = tool {
            if !t.enabled {
                return PolicyDecision {
                    effect: PolicyEffect::Deny,
                    matched_rule_id: None,
                    reason: format!("tool '{}' is registered but disabled", t.name),
                };
            }
        }

        let mut matched_require_approval: Option<&PermissionRule> = None;
        let mut matched_allow: Option<&PermissionRule> = None;

        for rule in rules {
            if let Some(exp) = rule.expires_at {
                if exp <= now {
                    continue;
                }
            }
            if !subject_matches(&rule.subject, ctx) {
                continue;
            }
            if !glob_matches(&rule.capability, ctx.capability) {
                continue;
            }

            match rule.effect {
                PolicyEffect::Deny => {
                    return PolicyDecision {
                        effect: PolicyEffect::Deny,
                        matched_rule_id: Some(rule.id.clone()),
                        reason: if rule.reason.is_empty() {
                            format!("explicitly denied by rule {}", rule.id)
                        } else {
                            rule.reason.clone()
                        },
                    };
                }
                PolicyEffect::RequireApproval => {
                    if matched_require_approval.is_none() {
                        matched_require_approval = Some(rule);
                    }
                }
                PolicyEffect::Allow => {
                    if matched_allow.is_none() {
                        matched_allow = Some(rule);
                    }
                }
            }
        }

        if let Some(rule) = matched_require_approval {
            return PolicyDecision {
                effect: PolicyEffect::RequireApproval,
                matched_rule_id: Some(rule.id.clone()),
                reason: if rule.reason.is_empty() {
                    format!("approval required by rule {}", rule.id)
                } else {
                    rule.reason.clone()
                },
            };
        }

        if let Some(rule) = matched_allow {
            return PolicyDecision {
                effect: PolicyEffect::Allow,
                matched_rule_id: Some(rule.id.clone()),
                reason: if rule.reason.is_empty() {
                    format!("allowed by rule {}", rule.id)
                } else {
                    rule.reason.clone()
                },
            };
        }

        if let Some(t) = tool {
            match t.default_effect {
                PolicyEffect::RequireApproval => {
                    return PolicyDecision {
                        effect: PolicyEffect::RequireApproval,
                        matched_rule_id: None,
                        reason: format!("tool '{}' requires operator approval by default", t.name),
                    };
                }
                PolicyEffect::Allow
                    if t.transport == ToolTransport::Builtin
                        && !t.declared_permissions.requires_operator_opt_in =>
                {
                    return PolicyDecision {
                        effect: PolicyEffect::Allow,
                        matched_rule_id: None,
                        reason: format!("tool '{}' explicitly allows low-risk invocation", t.name),
                    };
                }
                _ => {}
            }
        }

        PolicyDecision {
            effect: PolicyEffect::Deny,
            matched_rule_id: None,
            reason: format!(
                "default deny (least-permissible posture): no active allow rule for capability '{}'",
                ctx.capability
            ),
        }
    }
}

fn subject_matches(pattern: &str, ctx: &EvalContext<'_>) -> bool {
    let p = pattern.trim();
    if !p.is_empty() && p.bytes().all(|b| b == b'*') {
        return true;
    }
    let lower = p.to_ascii_lowercase();
    if let Some(target) = lower.strip_prefix("entity:") {
        return ctx.entity_id.map(|v| glob_matches(target, v)).unwrap_or(false);
    }
    if let Some(target) = lower.strip_prefix("kind:") {
        return ctx.entity_kind.map(|v| glob_matches(target, v)).unwrap_or(false);
    }
    if let Some(target) = lower.strip_prefix("role:") {
        return ctx.role.map(|v| glob_matches(target, v)).unwrap_or(false);
    }
    if let Some(target) = lower.strip_prefix("project:") {
        return ctx.project_id.map(|v| glob_matches(target, v)).unwrap_or(false);
    }
    ctx.entity_id
        .map(|v| glob_matches(&lower, v))
        .unwrap_or(false)
}

/// Simple wildcard glob matching supporting `*` (matches zero or more chars).
pub fn glob_matches(pattern: &str, candidate: &str) -> bool {
    let p = pattern.trim().to_ascii_lowercase();
    let c = candidate.trim().to_ascii_lowercase();
    if p == "*" {
        return true;
    }
    let parts: Vec<&str> = p.split('*').collect();
    if parts.len() == 1 {
        return p == c;
    }
    let mut rest = c.as_str();
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if i == 0 {
            if let Some(r) = rest.strip_prefix(part) {
                rest = r;
            } else {
                return false;
            }
        } else if i == parts.len() - 1 {
            if !rest.ends_with(part) {
                return false;
            }
            rest = "";
        } else if let Some(idx) = rest.find(part) {
            rest = &rest[idx + part.len()..];
        } else {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn default_deny_when_no_rules() {
        let ctx = EvalContext {
            entity_id: Some("agent-1"),
            entity_kind: Some("agent"),
            role: Some("worker"),
            project_id: Some("proj-contract-a"),
            capability: "invoice.send",
        };
        let d = PolicyProver::evaluate(&ctx, &[], None, Utc::now());
        assert_eq!(d.effect, PolicyEffect::Deny);
    }

    #[test]
    fn explicit_deny_overrides_allow_and_expired_grants_ignored() {
        let now = Utc::now();
        let rules = vec![
            PermissionRule {
                id: "allow-proj".into(),
                subject: "project:proj-contract-a".into(),
                capability: "invoice.*".into(),
                effect: PolicyEffect::Allow,
                expires_at: None,
                reason: "allow invoice tools for contract a".into(),
            },
            PermissionRule {
                id: "deny-send".into(),
                subject: "*".into(),
                capability: "invoice.send".into(),
                effect: PolicyEffect::Deny,
                expires_at: None,
                reason: "agents may never directly send invoices without human approval".into(),
            },
            PermissionRule {
                id: "expired-stt".into(),
                subject: "entity:agent-1".into(),
                capability: "stt.transcribe".into(),
                effect: PolicyEffect::Allow,
                expires_at: Some(now - Duration::seconds(10)),
                reason: "expired".into(),
            },
        ];

        let draft_ctx = EvalContext {
            entity_id: Some("agent-1"),
            entity_kind: Some("agent"),
            role: Some("worker"),
            project_id: Some("proj-contract-a"),
            capability: "invoice.create_draft",
        };
        assert_eq!(
            PolicyProver::evaluate(&draft_ctx, &rules, None, now).effect,
            PolicyEffect::Allow
        );

        let send_ctx = EvalContext {
            capability: "invoice.send",
            ..draft_ctx.clone()
        };
        assert_eq!(
            PolicyProver::evaluate(&send_ctx, &rules, None, now).effect,
            PolicyEffect::Deny
        );

        let stt_ctx = EvalContext {
            capability: "stt.transcribe",
            ..draft_ctx
        };
        assert_eq!(
            PolicyProver::evaluate(&stt_ctx, &rules, None, now).effect,
            PolicyEffect::Deny
        );
    }

    fn sample_tool(transport: ToolTransport, enabled: bool, default_effect: PolicyEffect, opt_in: bool) -> ToolDefinition {
        use metrodeck_protocol::DeclaredToolPermissions;
        ToolDefinition {
            name: "custom.action".into(),
            provider_id: "ext-provider".into(),
            version: "0.1.0".into(),
            category: "custom".into(),
            description: "test".into(),
            args_hint: "{}".into(),
            transport,
            endpoint: "http://127.0.0.1:9999".into(),
            args: Vec::new(),
            auth_token: None,
            timeout_ms: 5_000,
            default_effect,
            expose_to_lockai: false,
            declared_permissions: DeclaredToolPermissions {
                lockai_capabilities: Vec::new(),
                required_domains: Vec::new(),
                required_secrets: Vec::new(),
                requires_operator_opt_in: opt_in,
            },
            review_workflow: None,
            compatibility: Default::default(),
            compatibility_report: None,
            auto_disabled_reason: None,
            enabled,
            metadata: Default::default(),
            registered_at: Utc::now(),
        }
    }

    #[test]
    fn disabled_tool_is_always_denied_even_with_allow_or_approval_rules() {
        let now = Utc::now();
        let disabled_tool = sample_tool(ToolTransport::Http, false, PolicyEffect::Allow, false);
        let ctx = EvalContext {
            entity_id: Some("agent-1"),
            entity_kind: Some("agent"),
            role: Some("admin"),
            project_id: Some("proj-1"),
            capability: "custom.action",
        };
        let allow_rules = vec![PermissionRule {
            id: "allow-all".into(),
            subject: "*".into(),
            capability: "*".into(),
            effect: PolicyEffect::Allow,
            expires_at: None,
            reason: "wildcard allow".into(),
        }];
        let d1 = PolicyProver::evaluate(&ctx, &allow_rules, Some(&disabled_tool), now);
        assert_eq!(d1.effect, PolicyEffect::Deny);

        let approval_rules = vec![PermissionRule {
            id: "approve-all".into(),
            subject: "*".into(),
            capability: "*".into(),
            effect: PolicyEffect::RequireApproval,
            expires_at: None,
            reason: "wildcard approval".into(),
        }];
        let d2 = PolicyProver::evaluate(&ctx, &approval_rules, Some(&disabled_tool), now);
        assert_eq!(d2.effect, PolicyEffect::Deny);
    }

    #[test]
    fn external_tool_cannot_self_authorize_via_default_allow() {
        let now = Utc::now();
        let ctx = EvalContext {
            entity_id: Some("agent-1"),
            entity_kind: Some("agent"),
            role: Some("worker"),
            project_id: None,
            capability: "custom.action",
        };

        // External HTTP/Exec tools with default_effect=Allow & opt_in=false MUST fail closed (Deny)
        let http_tool = sample_tool(ToolTransport::Http, true, PolicyEffect::Allow, false);
        assert_eq!(
            PolicyProver::evaluate(&ctx, &[], Some(&http_tool), now).effect,
            PolicyEffect::Deny
        );

        let exec_tool = sample_tool(ToolTransport::Exec, true, PolicyEffect::Allow, false);
        assert_eq!(
            PolicyProver::evaluate(&ctx, &[], Some(&exec_tool), now).effect,
            PolicyEffect::Deny
        );

        // Once an explicit operator Allow rule is present, enabled external tool is allowed
        let explicit_allow = vec![PermissionRule {
            id: "op-allow".into(),
            subject: "entity:agent-1".into(),
            capability: "custom.action".into(),
            effect: PolicyEffect::Allow,
            expires_at: None,
            reason: "operator granted".into(),
        }];
        assert_eq!(
            PolicyProver::evaluate(&ctx, &explicit_allow, Some(&http_tool), now).effect,
            PolicyEffect::Allow
        );

        // Builtin low-risk tool with opt_in=false remains allowed
        let builtin_tool = sample_tool(ToolTransport::Builtin, true, PolicyEffect::Allow, false);
        assert_eq!(
            PolicyProver::evaluate(&ctx, &[], Some(&builtin_tool), now).effect,
            PolicyEffect::Allow
        );
    }

    #[test]
    fn subject_prefixes_and_bare_entity_ids_match_case_insensitively() {
        let now = Utc::now();
        let ctx = EvalContext {
            entity_id: Some("Agent-Alpha"),
            entity_kind: Some("Agent"),
            role: Some("Worker"),
            project_id: Some("Proj-42"),
            capability: "tool.run",
        };
        for subject in [
            "ENTITY:agent-alpha",
            "KIND:agent",
            "ROLE:worker",
            "PROJECT:proj-42",
            "agent-alpha",
        ] {
            let rules = vec![PermissionRule {
                id: "r1".into(),
                subject: subject.into(),
                capability: "tool.run".into(),
                effect: PolicyEffect::Deny,
                expires_at: None,
                reason: "case-insensitive deny".into(),
            }];
            assert_eq!(
                PolicyProver::evaluate(&ctx, &rules, None, now).effect,
                PolicyEffect::Deny,
                "subject '{subject}' should match case-insensitively"
            );
        }
    }

    #[test]
    fn bare_entity_wildcards_use_glob_matching() {
        let now = Utc::now();
        let ctx = EvalContext {
            entity_id: Some("agent-worker-42"),
            entity_kind: Some("agent"),
            role: Some("worker"),
            project_id: None,
            capability: "tool.exec",
        };
        for subject in ["agent-*", "*-42", "**"] {
            let rules = vec![PermissionRule {
                id: "r-glob".into(),
                subject: subject.into(),
                capability: "tool.exec".into(),
                effect: PolicyEffect::Deny,
                expires_at: None,
                reason: "glob deny".into(),
            }];
            assert_eq!(
                PolicyProver::evaluate(&ctx, &rules, None, now).effect,
                PolicyEffect::Deny,
                "bare wildcard subject '{subject}' should match"
            );
        }
        // Double-star also matches when entity_id is None
        let anon_ctx = EvalContext {
            entity_id: None,
            entity_kind: None,
            role: None,
            project_id: None,
            capability: "tool.exec",
        };
        let rules = vec![PermissionRule {
            id: "r-star".into(),
            subject: "**".into(),
            capability: "tool.exec".into(),
            effect: PolicyEffect::Deny,
            expires_at: None,
            reason: "deny all".into(),
        }];
        assert_eq!(
            PolicyProver::evaluate(&anon_ctx, &rules, None, now).effect,
            PolicyEffect::Deny
        );
    }
}
