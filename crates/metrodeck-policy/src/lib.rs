//! Least-privilege Policy Prover for `auto-entity`.
//!
//! Security invariants:
//! - Default posture is strictly `Deny` (`auto-entity` starts least-permissible).
//! - Explicit `Deny` rules always override `RequireApproval` and `Allow` rules.
//! - Expired temporary grants (`expires_at <= now`) are ignored automatically.
//! - External tools declare their required permissions, but cannot self-grant them.

use metrodeck_protocol::{PermissionRule, PolicyDecision, PolicyEffect, ToolDefinition};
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
    /// 1. Any matching non-expired `Deny` rule -> `Deny`
    /// 2. Any matching non-expired `RequireApproval` rule -> `RequireApproval`
    /// 3. Any matching non-expired `Allow` rule -> `Allow`
    /// 4. If a tool definition is supplied and enabled:
    ///    - If `tool.default_effect == RequireApproval` -> `RequireApproval`
    ///    - If `tool.default_effect == Allow` AND `!tool.declared_permissions.requires_operator_opt_in` -> `Allow`
    /// 5. Otherwise -> `Deny` (least-permissible default)
    pub fn evaluate(
        ctx: &EvalContext<'_>,
        rules: &[PermissionRule],
        tool: Option<&ToolDefinition>,
        now: DateTime<Utc>,
    ) -> PolicyDecision {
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
            if !t.enabled {
                return PolicyDecision {
                    effect: PolicyEffect::Deny,
                    matched_rule_id: None,
                    reason: format!("tool '{}' is registered but disabled", t.name),
                };
            }
            match t.default_effect {
                PolicyEffect::RequireApproval => {
                    return PolicyDecision {
                        effect: PolicyEffect::RequireApproval,
                        matched_rule_id: None,
                        reason: format!("tool '{}' requires operator approval by default", t.name),
                    };
                }
                PolicyEffect::Allow if !t.declared_permissions.requires_operator_opt_in => {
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
    if p == "*" {
        return true;
    }
    if let Some(target) = p.strip_prefix("entity:") {
        return ctx.entity_id.map(|v| glob_matches(target, v)).unwrap_or(false);
    }
    if let Some(target) = p.strip_prefix("kind:") {
        return ctx.entity_kind.map(|v| glob_matches(target, v)).unwrap_or(false);
    }
    if let Some(target) = p.strip_prefix("role:") {
        return ctx.role.map(|v| glob_matches(target, v)).unwrap_or(false);
    }
    if let Some(target) = p.strip_prefix("project:") {
        return ctx.project_id.map(|v| glob_matches(target, v)).unwrap_or(false);
    }
    ctx.entity_id.map(|v| v == p).unwrap_or(false)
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
}
