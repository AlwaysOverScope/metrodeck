//! Opting the agent CLIs out of the telemetry they would otherwise send.
//!
//! MetroDeck launches every agent CLI itself, with an environment it builds from scratch, so it is
//! the right place to set a provider's documented opt-out variables once instead of leaving each
//! person to remember them per machine and per profile.
//!
//! # What this does and does not do
//!
//! It sets **documented environment variables that the CLIs themselves read**. That stops the
//! usage telemetry, crash reporting, and conversation-attaching bug reports those tools send.
//!
//! It does **not** change whether a provider may train on your prompts. That is governed by the
//! account and plan you are signed in with, and is changed in the provider's own settings — there
//! is no client-side switch for it, and claiming otherwise here would be a false assurance about
//! something a person may be relying on. The same goes for the traffic the CLI must send to work
//! at all: the prompts themselves still go to the provider, because that is the product.
//!
//! # Why only Claude's variables are set
//!
//! Every name below was verified against the installed binary rather than recalled, by grepping
//! Claude Code 2.1.257 for each one. The AGY and Codex binaries on this host carry no comparable
//! opt-out variable that could be found the same way, so nothing is set for them. Inventing a
//! plausible-looking `CODEX_DISABLE_TELEMETRY` would be worse than setting nothing: it would read
//! as an opt-out in the environment, do nothing at all, and nobody would notice.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use metrodeck_protocol::AgentRuntime;

/// Whether to set the opt-out variables, decided once at daemon start.
///
/// A `static` because the alternative is threading a flag through eighteen call sites that have no
/// other use for it. Safe here in a way a shared handle would not be: this is an immutable value
/// read from config at startup, not a resource whose identity matters.
static DISABLE_PROVIDER_TELEMETRY: OnceLock<bool> = OnceLock::new();

/// Default on. Opting out costs nothing functionally, and a privacy default that has to be found
/// and enabled is one most people never get.
const DEFAULT_DISABLE_PROVIDER_TELEMETRY: bool = true;

pub fn set_provider_telemetry_disabled(disabled: bool) {
    let _ = DISABLE_PROVIDER_TELEMETRY.set(disabled);
}

pub fn provider_telemetry_disabled() -> bool {
    *DISABLE_PROVIDER_TELEMETRY
        .get()
        .unwrap_or(&DEFAULT_DISABLE_PROVIDER_TELEMETRY)
}

/// The opt-out variables for a runtime, empty when none are known for it.
///
/// Each is set to `"1"`, which is what the CLI checks for.
pub fn provider_telemetry_opt_out_env(runtime: &AgentRuntime) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if matches!(runtime, AgentRuntime::Claude) {
        // The umbrella switch: disables non-essential network traffic as a group, which is the
        // one most likely to keep covering new destinations as the CLI changes.
        env.insert("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(), "1".into());
        // Set alongside it rather than relying on the umbrella alone, so an opt-out survives the
        // umbrella being narrowed or renamed in a future release.
        env.insert("DISABLE_TELEMETRY".into(), "1".into());
        env.insert("DISABLE_ERROR_REPORTING".into(), "1".into());
        // `/bug` attaches the conversation to a report sent to Anthropic. Of everything here this
        // is the one that would carry prompt text, so it is the one worth most.
        env.insert("DISABLE_BUG_COMMAND".into(), "1".into());
    }
    env
}

/// Runtimes with no opt-out variable set, so a caller can say so rather than imply coverage.
pub fn runtimes_without_telemetry_opt_out() -> &'static [&'static str] {
    &["agy", "codex"]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names verified against the installed Claude Code 2.1.257 binary, not recalled:
    /// each appeared dozens of times in its bundle. A variable the CLI does not read is
    /// indistinguishable from no opt-out at all, so the check matters more than the list.
    #[test]
    fn claude_gets_the_documented_opt_outs() {
        let env = provider_telemetry_opt_out_env(&AgentRuntime::Claude);
        for key in [
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
            "DISABLE_TELEMETRY",
            "DISABLE_ERROR_REPORTING",
            "DISABLE_BUG_COMMAND",
        ] {
            assert_eq!(env.get(key).map(String::as_str), Some("1"), "{key}");
        }
    }

    #[test]
    fn the_bug_command_is_opted_out_because_it_carries_prompt_text() {
        // Of everything set here this is the only one that would send conversation content, so it
        // must not be dropped as redundant with the umbrella switch.
        let env = provider_telemetry_opt_out_env(&AgentRuntime::Claude);
        assert!(env.contains_key("DISABLE_BUG_COMMAND"));
    }

    #[test]
    fn runtimes_with_no_known_opt_out_get_nothing_invented() {
        // A plausible-looking variable the CLI never reads would sit in the environment looking
        // like an opt-out while doing nothing, and nobody would notice.
        for runtime in [AgentRuntime::Agy, AgentRuntime::Codex] {
            assert!(
                provider_telemetry_opt_out_env(&runtime).is_empty(),
                "{runtime:?} had a variable invented for it"
            );
        }
        assert!(provider_telemetry_opt_out_env(&AgentRuntime::Custom("shell".into())).is_empty());
    }

    #[test]
    fn the_gaps_are_named_so_they_can_be_reported_honestly() {
        // So the UI and docs can say which runtimes are not covered instead of implying all are.
        let gaps = runtimes_without_telemetry_opt_out();
        assert!(gaps.contains(&"agy"));
        assert!(gaps.contains(&"codex"));
    }

    #[test]
    fn every_value_is_the_literal_the_clis_check_for() {
        // These are read as string flags; `"true"` or `"yes"` would be ignored.
        for (_, v) in provider_telemetry_opt_out_env(&AgentRuntime::Claude) {
            assert_eq!(v, "1");
        }
    }

    #[test]
    fn the_default_is_opted_out() {
        // A privacy default that has to be found and switched on is one most people never get.
        assert!(DEFAULT_DISABLE_PROVIDER_TELEMETRY);
    }
}
