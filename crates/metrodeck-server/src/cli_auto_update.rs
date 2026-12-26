//! Keeps the Claude Code CLI that sessions launch up to date.
//!
//! Claude Code's own updater only runs inside an interactive session, and is off entirely when
//! `autoUpdates` is false in `~/.claude.json`. On a host that only runs agents for MetroDeck, that
//! leaves the CLI pinned to whatever version was installed first. Model aliases (`opus`,
//! `sonnet`) are resolved by the CLI, so an old CLI silently keeps sessions on an older model.
//!
//! The daemon therefore runs `claude update` itself: a few minutes after start, then every few
//! hours. Running sessions keep the binary they started with; new and restarted sessions pick up
//! the update. Set `METRODECK_DISABLE_CLI_AUTO_UPDATE=1` to turn this off.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use crate::state::AppState;

const FIRST_CHECK_DELAY: Duration = Duration::from_secs(5 * 60);
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const UPDATE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const DISABLE_ENV: &str = "METRODECK_DISABLE_CLI_AUTO_UPDATE";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpdateOutcome {
    Updated { from: Option<String>, to: String },
    UpToDate { version: Option<String> },
    Unknown,
}

pub fn spawn_agent_cli_auto_updater(state: AppState) {
    if state.config.client_only || auto_update_disabled_by_env() {
        tracing::info!("Claude Code auto-update disabled");
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_CHECK_DELAY).await;
        loop {
            update_claude_cli_once().await;
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

fn auto_update_disabled_by_env() -> bool {
    std::env::var(DISABLE_ENV)
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

async fn update_claude_cli_once() {
    let Some(bin) = crate::integrations::resolve_binary_in_path("claude", None) else {
        tracing::debug!("Claude Code not installed; skipping CLI auto-update");
        return;
    };
    let mut cmd = Command::new(&bin);
    cmd.arg("update")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(path) = path_with_dir_first(&bin) {
        // Without its own folder on PATH the CLI prints a "not in your PATH" warning and some
        // installs look up helpers by name.
        cmd.env("PATH", path);
    }
    let out = match tokio::time::timeout(UPDATE_TIMEOUT, cmd.output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            tracing::warn!(bin = %bin.display(), error = %e, "could not run `claude update`");
            return;
        }
        Err(_) => {
            tracing::warn!(bin = %bin.display(), "`claude update` timed out");
            return;
        }
    };
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() {
        let tail = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        tracing::warn!(bin = %bin.display(), status = ?out.status.code(), detail = tail, "`claude update` failed");
        return;
    }
    match parse_update_outcome(&text) {
        UpdateOutcome::Updated { from, to } => tracing::info!(
            from = from.as_deref().unwrap_or("unknown"),
            to = %to,
            "updated Claude Code; new and restarted sessions use the new version"
        ),
        UpdateOutcome::UpToDate { version } => tracing::debug!(
            version = version.as_deref().unwrap_or("unknown"),
            "Claude Code is up to date"
        ),
        UpdateOutcome::Unknown => tracing::debug!("`claude update` finished"),
    }
}

fn path_with_dir_first(bin: &Path) -> Option<std::ffi::OsString> {
    let dir = bin.parent()?;
    let mut dirs: Vec<PathBuf> = vec![dir.to_path_buf()];
    if let Some(cur) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&cur));
    }
    std::env::join_paths(dirs).ok()
}

/// Reads `claude update` output, e.g. `Successfully updated from 2.1.257 to version 2.1.358` or
/// `Claude Code is up to date (2.1.358)`.
pub(crate) fn parse_update_outcome(text: &str) -> UpdateOutcome {
    let version_after = |s: &str, marker: &str| -> Option<String> {
        let rest = &s[s.find(marker)? + marker.len()..];
        let v: String = rest
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
            .collect();
        (!v.is_empty()).then_some(v)
    };
    for line in text.lines() {
        let l = line.trim();
        let lower = l.to_ascii_lowercase();
        if lower.contains("successfully updated") {
            if let Some(to) = version_after(l, "to version") {
                return UpdateOutcome::Updated { from: version_after(l, "from"), to };
            }
        }
    }
    for line in text.lines() {
        let lower = line.trim().to_ascii_lowercase();
        if lower.contains("up to date") || lower.contains("already on the latest") {
            let version = line
                .split(|c: char| !(c.is_ascii_digit() || c == '.'))
                .find(|t| t.matches('.').count() >= 2)
                .map(String::from);
            return UpdateOutcome::UpToDate { version };
        }
    }
    UpdateOutcome::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_update_output() {
        let updated = "Current version: 2.1.257\nChecking for updates to latest version...\n\n\
                       Updating to 2.1.358...\nSuccessfully updated from 2.1.257 to version 2.1.358\n";
        assert_eq!(
            parse_update_outcome(updated),
            UpdateOutcome::Updated { from: Some("2.1.257".into()), to: "2.1.358".into() }
        );
        assert_eq!(
            parse_update_outcome("Current version: 2.1.358\nClaude Code is up to date (2.1.358)\n"),
            UpdateOutcome::UpToDate { version: Some("2.1.358".into()) }
        );
        assert_eq!(parse_update_outcome("something else"), UpdateOutcome::Unknown);
    }
}
