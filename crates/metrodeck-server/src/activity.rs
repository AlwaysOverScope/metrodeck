//! Live, human-readable activity extraction for both ACP and tmux agent sessions.
//!
//! Turns structured tool calls (Claude Code, Gemini AGY, Codex, MCP), ACP streaming events,
//! tmux CLI status/spinner lines, and tmux foreground process names into a concise
//! [`AgentActivityInfo`] (e.g. `Running shell · cargo test`, `Editing file · WorkView.vue`,
//! `Thinking`) so the UI shows what each running agent is actually doing instead of a generic
//! `"working…"`.

use metrodeck_protocol::AgentActivityInfo;
use serde_json::Value;

const MAX_DETAIL_CHARS: usize = 72;

pub fn activity_thinking() -> AgentActivityInfo {
    AgentActivityInfo {
        kind: "thinking".into(),
        label: "Thinking".into(),
        detail: None,
    }
}

pub fn activity_responding() -> AgentActivityInfo {
    AgentActivityInfo {
        kind: "responding".into(),
        label: "Writing response".into(),
        detail: None,
    }
}

/// Returns `true` when `activity` represents a concrete tool/command action rather than a
/// generic thinking/responding/working phase.
pub fn is_concrete_tool_activity(activity: &AgentActivityInfo) -> bool {
    matches!(
        activity.kind.as_str(),
        "shell" | "edit" | "read" | "search" | "web" | "subagent" | "mcp" | "tool"
    )
}

fn clip_single_line(raw: &str, max_chars: usize) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n");
    let first_line = normalized.lines().map(str::trim).find(|l| !l.is_empty())?;
    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let count = collapsed.chars().count();
    if count <= max_chars {
        Some(collapsed)
    } else {
        let mut s: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        Some(s)
    }
}

fn short_file_label(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return clip_single_line(trimmed, MAX_DETAIL_CHARS);
    }
    let display = if parts.len() >= 2 {
        let last = parts[parts.len() - 1];
        let parent = parts[parts.len() - 2];
        if last.len() + parent.len() + 1 <= 44 {
            format!("{parent}/{last}")
        } else {
            last.to_string()
        }
    } else {
        parts[0].to_string()
    };
    clip_single_line(&display, MAX_DETAIL_CHARS)
}

fn first_arg_str<'a>(args: Option<&'a Value>, keys: &[&str]) -> Option<String> {
    let obj = args?.as_object()?;
    for key in keys {
        if let Some(v) = obj.get(*key) {
            let text = match v {
                Value::String(s) => s.trim().to_string(),
                Value::Array(arr) => arr
                    .iter()
                    .filter_map(|item| item.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            };
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

fn clean_fallback_detail(name: &str, fallback_summary: Option<&str>) -> Option<String> {
    let raw = fallback_summary?.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case(name.trim()) {
        return None;
    }
    clip_single_line(raw, MAX_DETAIL_CHARS)
}

fn normalize_tool_key(name: &str) -> String {
    let trimmed = name.trim();
    // Strip `default_api:` or similar namespace prefixes from Gemini / AGY tool declarations.
    let without_ns = trimmed
        .rsplit_once(':')
        .map(|(_, tail)| tail)
        .unwrap_or(trimmed);
    without_ns.to_ascii_lowercase()
}

/// Convert any tool call name + JSON arguments (Claude Code, Gemini AGY, Codex, MCP) into a
/// clean, human-readable [`AgentActivityInfo`].
pub fn activity_from_tool_call(
    name: &str,
    args: Option<&Value>,
    fallback_summary: Option<&str>,
) -> AgentActivityInfo {
    let raw_name = name.trim();
    let lower = normalize_tool_key(raw_name);

    // 1. MCP tools (`mcp__server__tool` or `call_mcp_tool`)
    if lower == "call_mcp_tool" || lower.starts_with("mcp__") {
        let detail = if lower == "call_mcp_tool" {
            let server = first_arg_str(args, &["ServerName", "server_name", "server"]);
            let tool = first_arg_str(args, &["ToolName", "tool_name", "tool"]);
            match (server, tool) {
                (Some(s), Some(t)) => clip_single_line(&format!("{s}/{t}"), MAX_DETAIL_CHARS),
                (_, Some(t)) => clip_single_line(&t, MAX_DETAIL_CHARS),
                _ => clean_fallback_detail(raw_name, fallback_summary),
            }
        } else {
            let parts: Vec<&str> = raw_name.trim_start_matches("mcp__").split("__").collect();
            let readable = match parts.as_slice() {
                [server, tool, ..] if !server.is_empty() && !tool.is_empty() => {
                    format!("{server}/{tool}")
                }
                _ => raw_name.trim_start_matches("mcp__").replace("__", "/"),
            };
            clip_single_line(&readable, MAX_DETAIL_CHARS)
        };
        return AgentActivityInfo {
            kind: "mcp".into(),
            label: "Calling MCP".into(),
            detail,
        };
    }

    // 2. Shell / command / workflow execution
    if matches!(
        lower.as_str(),
        "bash"
            | "shell"
            | "run_command"
            | "exec_command"
            | "execute_command"
            | "command_execution"
            | "commandexecution"
            | "terminal"
            | "run_terminal_cmd"
            | "run_workflow"
    ) {
        let label = if lower == "run_workflow" {
            "Running workflow"
        } else {
            "Running shell"
        };
        let detail = first_arg_str(
            args,
            &[
                "toolSummary",
                "Description",
                "description",
                "command",
                "CommandLine",
                "cmd",
            ],
        )
        .and_then(|s| clip_single_line(&s, MAX_DETAIL_CHARS))
        .or_else(|| clean_fallback_detail(raw_name, fallback_summary));
        return AgentActivityInfo {
            kind: "shell".into(),
            label: label.into(),
            detail,
        };
    }

    // 3. File editing / writing / patching
    if matches!(
        lower.as_str(),
        "edit"
            | "multiedit"
            | "notebookedit"
            | "edit_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "apply_patch"
            | "filechange"
            | "file_change"
            | "write"
            | "write_file"
            | "write_to_file"
            | "create_file"
    ) {
        let is_write = matches!(
            lower.as_str(),
            "write" | "write_file" | "write_to_file" | "create_file"
        );
        let detail = first_arg_str(
            args,
            &[
                "file_path",
                "Path",
                "path",
                "TargetFile",
                "target_file",
                "notebook_path",
            ],
        )
        .and_then(|p| short_file_label(&p))
        .or_else(|| clean_fallback_detail(raw_name, fallback_summary));
        return AgentActivityInfo {
            kind: "edit".into(),
            label: if is_write {
                "Writing file".into()
            } else {
                "Editing file".into()
            },
            detail,
        };
    }

    // 4. File / resource reading
    if matches!(
        lower.as_str(),
        "read"
            | "read_file"
            | "view_file"
            | "view_file_outline"
            | "view_code_item"
            | "read_resource"
            | "list_resources"
    ) {
        let detail = first_arg_str(
            args,
            &["file_path", "Path", "path", "AbsolutePath", "Uri", "uri"],
        )
        .and_then(|p| short_file_label(&p))
        .or_else(|| clean_fallback_detail(raw_name, fallback_summary));
        return AgentActivityInfo {
            kind: "read".into(),
            label: "Reading file".into(),
            detail,
        };
    }

    // 5. Codebase search / file discovery
    if matches!(
        lower.as_str(),
        "grep"
            | "glob"
            | "grep_search"
            | "find_by_name"
            | "list_dir"
            | "search_files"
            | "ripgrep"
            | "codebase_search"
    ) {
        let detail = first_arg_str(
            args,
            &["pattern", "Query", "query", "Pattern", "SearchPath", "path"],
        )
        .and_then(|s| clip_single_line(&s, MAX_DETAIL_CHARS))
        .or_else(|| clean_fallback_detail(raw_name, fallback_summary));
        return AgentActivityInfo {
            kind: "search".into(),
            label: "Searching codebase".into(),
            detail,
        };
    }

    // 6. Web search / fetch / browser
    if matches!(
        lower.as_str(),
        "websearch" | "web_search" | "search_web" | "webfetch" | "web_fetch" | "read_url_content"
    ) || lower.starts_with("browser_")
    {
        let label = if lower.contains("search") {
            "Searching web"
        } else if lower.starts_with("browser_") {
            "Using browser"
        } else {
            "Fetching page"
        };
        let detail = first_arg_str(args, &["query", "Query", "url", "Url", "prompt"])
            .and_then(|s| clip_single_line(&s, MAX_DETAIL_CHARS))
            .or_else(|| clean_fallback_detail(raw_name, fallback_summary));
        return AgentActivityInfo {
            kind: "web".into(),
            label: label.into(),
            detail,
        };
    }

    // 7. Subagents / delegation
    if matches!(
        lower.as_str(),
        "agent" | "task" | "invoke_subagent" | "swarm" | "spawn_worker"
    ) {
        let detail = first_arg_str(
            args,
            &["description", "Role", "role", "subagent_type", "name", "Prompt"],
        )
        .and_then(|s| clip_single_line(&s, MAX_DETAIL_CHARS))
        .or_else(|| clean_fallback_detail(raw_name, fallback_summary));
        return AgentActivityInfo {
            kind: "subagent".into(),
            label: "Running subagent".into(),
            detail,
        };
    }

    // 8. Generic tool call
    let clean_name = raw_name
        .rsplit_once(':')
        .map(|(_, t)| t)
        .unwrap_or(raw_name);
    let label = if clean_name.is_empty() || clean_name.eq_ignore_ascii_case("tool") {
        "Running tool".to_string()
    } else {
        format!("Running {clean_name}")
    };
    let detail = first_arg_str(
        args,
        &[
            "toolSummary",
            "description",
            "command",
            "CommandLine",
            "file_path",
            "Path",
            "path",
            "query",
            "pattern",
        ],
    )
    .and_then(|s| clip_single_line(&s, MAX_DETAIL_CHARS))
    .or_else(|| clean_fallback_detail(raw_name, fallback_summary));

    AgentActivityInfo {
        kind: "tool".into(),
        label,
        detail,
    }
}

fn is_spinner_or_bullet_char(c: char) -> bool {
    ('\u{2801}'..='\u{28FF}').contains(&c)
        || matches!(
            c,
            '✶' | '✳' | '✻' | '✽' | '✢' | '·' | '•' | '○' | '●' | '◐' | '◓' | '◑' | '◒' | '⏳'
                | '⟳' | '▸' | '▶' | '⎿' | '│'
        )
}

fn strip_tmux_chrome_suffix(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    // If a trailing parenthetical block contains TUI chrome (`(3s • esc to interrupt)`,
    // `(esc to interrupt · 12s · ↓ 1.2k tokens)`), strip the whole parenthetical cleanly.
    if let Some(open_idx) = s.rfind('(') {
        let tail = s[open_idx..].to_ascii_lowercase();
        // Anything that reads as a keyboard or slash-command hint rather than as part of what the
        // agent is doing. These reach the chat verbatim otherwise: a real pane produced
        // `Thinking… (use /memory to edit CLAUDE.md)` as the live activity label, and
        // `Bash(…) (ctrl+o to expand)` left the hint inside the command detail with a stray
        // bracket, because the tool parser reads to the LAST `)`.
        let is_hint = tail.contains("esc to interrupt")
            || tail.contains("esc to cancel")
            || tail.contains("ctrl+c to interrupt")
            || tail.contains("ctrl+b to run")
            || tail.contains("token")
            || tail.contains("to expand")
            || tail.contains("to collapse")
            || tail.contains("to cycle")
            || tail.contains("to hide")
            || tail.contains("to show")
            || tail.contains("to toggle")
            || tail.contains("use /")
            || tail.contains("run /")
            || tail.contains("type /")
            || tail.contains("ctrl+")
            || tail.contains("shift+tab")
            || tail.contains("for shortcuts");
        if is_hint {
            s = s[..open_idx].trim().to_string();
        }
    }
    for marker in [
        "esc to interrupt",
        "esc to cancel",
        "ctrl+c to interrupt",
        "ctrl+b to run in background",
    ] {
        let lower = s.to_ascii_lowercase();
        if let Some(idx) = lower.find(marker) {
            s = s[..idx].trim().to_string();
        }
    }
    // Strip trailing token/timer telemetry separated by middle dots (`· 12s · ↓ 450 tokens`)
    if let Some((head, tail)) = s.split_once(" · ") {
        let tl = tail.to_ascii_lowercase();
        if tl.contains("token")
            || tl.contains("esc ")
            || tl.ends_with('s')
            || tl.contains("↓")
            || tl.contains("↑")
            || tl.contains("thinking")
        {
            s = head.trim().to_string();
        }
    }
    s.trim_end_matches(['·', '•', '(', ' ', '-', '—', ':'])
        .trim()
        .to_string()
}

fn parse_tool_paren_syntax(text: &str) -> Option<AgentActivityInfo> {
    // Match CLI tool invocations such as `Bash(cargo test --workspace)`, `Read(src/engine.rs)`,
    // `Edit(WorkView.vue)`, `Running Bash(git status)`, `Grep("foo")`.
    let candidate = text
        .strip_prefix("Running ")
        .or_else(|| text.strip_prefix("running "))
        .or_else(|| text.strip_prefix("Executing "))
        .or_else(|| text.strip_prefix("Calling "))
        .unwrap_or(text)
        .trim();
    let open = candidate.find('(')?;
    let tool = candidate[..open].trim();
    if tool.is_empty()
        || tool.len() > 40
        || !tool
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.'))
    {
        return None;
    }
    let rest = &candidate[open + 1..];
    let inner = rest.strip_suffix(')').unwrap_or(rest).trim();
    let lower_tool = normalize_tool_key(tool);
    let known = matches!(
        lower_tool.as_str(),
        "bash"
            | "shell"
            | "run_command"
            | "exec_command"
            | "read"
            | "read_file"
            | "edit"
            | "edit_file"
            | "write"
            | "write_file"
            | "grep"
            | "glob"
            | "websearch"
            | "webfetch"
            | "agent"
            | "task"
    ) || lower_tool.starts_with("mcp__");
    if !known {
        return None;
    }
    let detail = if inner.is_empty() { None } else { Some(inner) };
    Some(activity_from_tool_call(tool, None, detail))
}

/// Structure glyph for a sub-row: a tool result, or a line of the agent's todo checklist.
///
/// Never the live status. A real pane showed `⎿  ✓ Install mermaid and build renderer` being
/// reported as the current activity, which is a COMPLETED checklist item — it only lost to the
/// real tool line above it by luck, and would have won outright had the agent been thinking.
const SUBROW_MARKER: char = '⎿';

fn classify_tmux_busy_line(raw_line: &str) -> Option<AgentActivityInfo> {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with(SUBROW_MARKER) {
        return None;
    }
    let has_spinner_prefix = trimmed
        .chars()
        .next()
        .map(is_spinner_or_bullet_char)
        .unwrap_or(false)
        || trimmed.chars().any(|c| ('\u{2801}'..='\u{28FF}').contains(&c));

    let cleaned = strip_tmux_chrome_suffix(
        trimmed
            .trim_start_matches(|c: char| is_spinner_or_bullet_char(c) || c.is_whitespace()),
    );
    if cleaned.is_empty() {
        return None;
    }

    // 1. Structured `ToolName(arg)` lines shown by Claude Code / Codex / AGY in tmux.
    if let Some(tool_act) = parse_tool_paren_syntax(&cleaned) {
        return Some(tool_act);
    }

    let no_ellipsis = cleaned.trim_end_matches(['…', '.']).trim();
    let lower = no_ellipsis.to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }

    // Skip pure generic boilerplate so we prefer a real tool line or clean fallback.
    if matches!(
        lower.as_str(),
        "working" | "running" | "loading" | "waiting" | "processing"
    ) {
        return None;
    }

    // 2. Thinking / planning / analyzing spinner verbs (including Claude's whimsical gerunds)
    if matches!(
        lower.as_str(),
        "thinking"
            | "pondering"
            | "brewing"
            | "crystallizing"
            | "planning"
            | "analyzing"
            | "churning"
            | "reasoning"
            | "deliberating"
            | "contemplating"
            | "musing"
            | "cogitating"
            | "percolating"
            | "simmering"
    ) || lower.starts_with("thinking ")
    {
        return Some(activity_thinking());
    }

    // 3. Explicit verb + target patterns: `Running <cmd>`, `Editing <file>`, `Reading <file>`, `Searching <q>`
    for (prefix, kind, label, is_file) in [
        ("running shell ", "shell", "Running shell", false),
        ("running command ", "shell", "Running shell", false),
        ("running tool ", "tool", "Running tool", false),
        ("running tool: ", "tool", "Running tool", false),
        ("running ", "shell", "Running", false),
        ("executing ", "shell", "Running shell", false),
        ("editing ", "edit", "Editing file", true),
        ("writing ", "edit", "Writing file", true),
        ("reading ", "read", "Reading file", true),
        ("searching ", "search", "Searching", false),
        ("exploring ", "search", "Searching codebase", false),
        ("fetching ", "web", "Fetching page", false),
    ] {
        if lower.starts_with(prefix) {
            let rest = no_ellipsis[prefix.len()..].trim();
            if !rest.is_empty() && !rest.eq_ignore_ascii_case("tool") {
                let detail = if is_file {
                    short_file_label(rest)
                } else {
                    clip_single_line(rest, MAX_DETAIL_CHARS)
                };
                return Some(AgentActivityInfo {
                    kind: kind.into(),
                    label: label.into(),
                    detail,
                });
            }
        }
    }

    if lower == "streaming" || lower == "generating" || lower == "responding" {
        return Some(activity_responding());
    }

    // 4. Other explicit spinner lines (e.g. `⠋ Installing dependencies…`, `✳ Checking git status…`)
    if has_spinner_prefix {
        if let Some(label) = clip_single_line(no_ellipsis, 48) {
            // Avoid accidentally capturing random prose paragraphs or box chrome.
            if !label.contains("│") && !label.contains("─") && label.len() >= 4 {
                return Some(AgentActivityInfo {
                    kind: "working".into(),
                    label,
                    detail: None,
                });
            }
        }
    }

    None
}

/// Extract the most descriptive live activity visible in the active region of a tmux pane.
///
/// Inspects the bottom busy region (up to 16 non-empty lines above/around the prompt) and prefers
/// concrete tool/command lines (e.g. `Bash(cargo test)`, `Editing WorkView.vue`) over generic
/// thinking spinners.
pub fn extract_activity_from_tmux_pane(pane: &str) -> Option<AgentActivityInfo> {
    let lines: Vec<&str> = pane
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }

    let tail_start = lines.len().saturating_sub(18);
    let mut best_non_concrete: Option<AgentActivityInfo> = None;

    // Walk bottom-up so the most recent live status line wins.
    for line in lines[tail_start..].iter().rev() {
        if let Some(act) = classify_tmux_busy_line(line) {
            if is_concrete_tool_activity(&act) {
                return Some(act);
            }
            if best_non_concrete.is_none() {
                best_non_concrete = Some(act);
            }
        }
    }

    best_non_concrete
}

/// Fallback activity derived from tmux's `#{pane_current_command}` for raw/custom shells.
/// Ignores base interactive shells and agent CLI binaries themselves so it only reports genuine
/// foreground subcommands (e.g. `cargo`, `npm`, `pytest`, `git`, `ssh`).
pub fn activity_from_tmux_foreground_command(cmd: &str) -> Option<AgentActivityInfo> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bin = trimmed
        .rsplit('/')
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    if matches!(
        bin.as_str(),
        "bash"
            | "zsh"
            | "sh"
            | "dash"
            | "fish"
            | "ash"
            | "tmux"
            | "claude"
            | "codex"
            | "agy"
            | "gemini"
            | "node"
            | "bun"
            | "deno"
            | "login"
            | "su"
            | "sudo"
    ) {
        return None;
    }
    Some(AgentActivityInfo {
        kind: "shell".into(),
        label: "Running shell".into(),
        detail: clip_single_line(trimmed, MAX_DETAIL_CHARS),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    /// Lines taken from live panes on this box, because the leaks were all things no synthetic
    /// fixture suggested: the CLI interleaves keyboard hints, slash-command tips and todo rows
    /// into the same region the live status line lives in.
    #[test]
    fn keyboard_and_slash_command_hints_never_become_the_activity() {
        // Reported symptom: the working text read `Thinking… (use /memory to edit CLAUDE.md)`.
        let act = classify_tmux_busy_line("✻ Thinking… (use /memory to edit CLAUDE.md)").unwrap();
        assert_eq!(act.kind, "thinking");
        assert_eq!(act.label, "Thinking");
        assert_eq!(act.detail, None);

        let act = classify_tmux_busy_line("● Compacting conversation… (use /compact)").unwrap();
        assert_eq!(act.label, "Compacting conversation");
    }

    #[test]
    fn a_trailing_hint_does_not_end_up_inside_a_tool_detail() {
        // The tool parser reads to the LAST `)`, so an un-stripped hint landed in the command
        // itself — complete with a stray bracket: `cd … ) (ctrl+o to expand`.
        let act =
            classify_tmux_busy_line("● Bash(cd /x/ui && npx vue-tsc) (ctrl+o to expand)").unwrap();
        assert_eq!(act.kind, "shell");
        assert_eq!(act.detail.as_deref(), Some("cd /x/ui && npx vue-tsc"));

        let act = classify_tmux_busy_line(
            "● Read(/x/ui/src/utils/mermaidRenderer.ts) (ctrl+o to expand)",
        )
        .unwrap();
        assert_eq!(act.kind, "read");
        // Asserting the absence of the hint rather than the path shape: how a path is shortened
        // is `short_file_label`'s business, while leaking a keyboard hint is this function's bug.
        let detail = act.detail.unwrap();
        assert!(detail.ends_with("mermaidRenderer.ts"), "{detail}");
        assert!(!detail.contains("ctrl+"), "{detail}");
        assert!(!detail.contains(')'), "stray bracket from the last-paren read: {detail}");
    }

    #[test]
    fn every_hint_shape_the_clis_actually_print_is_stripped() {
        // Deliberately includes shapes that match only ONE keyword each. The full-sentence hints
        // match several, so a test built only from those cannot tell which keyword is carrying
        // the case — removing any one of them still passed until these were added.
        for line in [
            // several keywords apiece
            "● Editing src/main.rs (ctrl+o to expand)",
            "● Editing src/main.rs (ctrl+r to collapse)",
            "● Editing src/main.rs (shift+tab to cycle)",
            "● Editing src/main.rs (ctrl+t to hide todos)",
            "● Editing src/main.rs (use /model to switch)",
            "● Editing src/main.rs (type /help for shortcuts)",
            // one keyword apiece
            "● Editing src/main.rs (ctrl+o)",
            "● Editing src/main.rs (shift+tab)",
            "● Editing src/main.rs (press o to expand)",
            "● Editing src/main.rs (run /compact first)",
        ] {
            let act = classify_tmux_busy_line(line).unwrap_or_else(|| panic!("ignored: {line}"));
            assert_eq!(act.detail.as_deref(), Some("src/main.rs"), "{line}");
        }
    }

    #[test]
    fn checklist_and_tool_result_rows_are_not_live_activity() {
        // `⎿` marks a sub-row: a tool result, or a line of the todo list. A COMPLETED checklist
        // item was being reported as the current activity, and only lost to the real tool line
        // above it by luck — with the agent merely thinking, it would have won.
        for line in [
            "  ⎿  ✓ Install mermaid and build renderer",
            "  ⎿  ● Verify build, open PR, watch CI",
            "  ⎿  Read 420 lines",
            "⎿  ✗ Add unit tests",
        ] {
            assert!(
                classify_tmux_busy_line(line).is_none(),
                "should be ignored: {line}"
            );
        }
    }

    #[test]
    fn a_genuine_activity_line_is_still_reported() {
        // The counterweight: none of the above may be achieved by ignoring real status lines.
        assert!(classify_tmux_busy_line("● Bash(cargo test --workspace)").is_some());
        assert!(classify_tmux_busy_line("✻ Thinking…").is_some());
        assert!(classify_tmux_busy_line("⠋ Installing dependencies…").is_some());
        assert!(classify_tmux_busy_line("● Editing src/main.rs").is_some());
    }

    #[test]
    fn the_pane_scan_prefers_a_tool_line_over_surrounding_chrome() {
        // Assembled in the order a real pane had them, hints and todo rows included.
        let pane = "\
● Read(/x/ui/src/utils/mermaidRenderer.ts) (ctrl+o to expand)
⣟  5/6 steps · Unit tests confirm two subtle parsing flaws... 7s
  ⎿  ✓ Install mermaid and build renderer
     ● Verify build, open PR, watch CI
────────────────────────────────────────────
>
esc to cancel                        auto · Gemini 4 Neon · high";
        let act = extract_activity_from_tmux_pane(pane).expect("some activity");
        assert_eq!(act.kind, "read");
        let detail = act.detail.unwrap();
        assert!(detail.ends_with("mermaidRenderer.ts"), "{detail}");
        assert!(!detail.contains("ctrl+"), "{detail}");
    }

    #[test]
    fn maps_claude_agy_codex_and_mcp_tools_to_descriptive_activities() {
        let bash = activity_from_tool_call(
            "Bash",
            Some(&json!({ "command": "cargo test --workspace\necho done" })),
            None,
        );
        assert_eq!(bash.kind, "shell");
        assert_eq!(bash.label, "Running shell");
        assert_eq!(bash.detail.as_deref(), Some("cargo test --workspace"));

        let edit = activity_from_tool_call(
            "default_api:edit_file",
            Some(&json!({ "Path": "/storage3/devuser/auto-entity/workspaces/metrodeck/main/ui/src/views/WorkView.vue" })),
            None,
        );
        assert_eq!(edit.kind, "edit");
        assert_eq!(edit.label, "Editing file");
        assert_eq!(edit.detail.as_deref(), Some("views/WorkView.vue"));

        let grep = activity_from_tool_call(
            "Grep",
            Some(&json!({ "pattern": "pane_looks_busy" })),
            None,
        );
        assert_eq!(grep.kind, "search");
        assert_eq!(grep.label, "Searching codebase");
        assert_eq!(grep.detail.as_deref(), Some("pane_looks_busy"));

        let mcp = activity_from_tool_call(
            "mcp__metrodeck__ask_user",
            Some(&json!({})),
            None,
        );
        assert_eq!(mcp.kind, "mcp");
        assert_eq!(mcp.label, "Calling MCP");
        assert_eq!(mcp.detail.as_deref(), Some("metrodeck/ask_user"));

        let sub = activity_from_tool_call(
            "invoke_subagent",
            Some(&json!({ "Role": "Codebase Researcher" })),
            None,
        );
        assert_eq!(sub.kind, "subagent");
        assert_eq!(sub.label, "Running subagent");
        assert_eq!(sub.detail.as_deref(), Some("Codebase Researcher"));
    }

    #[test]
    fn extracts_concrete_tool_or_thinking_activity_from_tmux_pane() {
        let claude_bash_pane = "\
────────────────────────────────────────
● Bash(cargo test --workspace)
  ⎿  Running… (esc to interrupt · 8s)
────────────────────────────────────────
❯ ";
        let act = extract_activity_from_tmux_pane(claude_bash_pane).expect("bash activity");
        assert_eq!(act.kind, "shell");
        assert_eq!(act.label, "Running shell");
        assert_eq!(act.detail.as_deref(), Some("cargo test --workspace"));

        let claude_thinking_pane = "\
✳ Pondering… (esc to interrupt · 4s · ↓ 320 tokens)
────────────────────────────────────────
❯ ";
        let think = extract_activity_from_tmux_pane(claude_thinking_pane).expect("thinking");
        assert_eq!(think.kind, "thinking");
        assert_eq!(think.label, "Thinking");

        let codex_running_pane = "\
• Running npm run build (3s • esc to interrupt)
› ";
        let codex = extract_activity_from_tmux_pane(codex_running_pane).expect("codex running");
        assert_eq!(codex.kind, "shell");
        assert_eq!(codex.label, "Running");
        assert_eq!(codex.detail.as_deref(), Some("npm run build"));

        // Bare boilerplate without a meaningful status line returns None rather than ugly chrome.
        let bare = "esc to interrupt\n❯ ";
        assert!(extract_activity_from_tmux_pane(bare).is_none());
    }

    #[test]
    fn tmux_foreground_command_ignores_shells_and_reports_real_commands() {
        assert!(activity_from_tmux_foreground_command("bash").is_none());
        assert!(activity_from_tmux_foreground_command("claude").is_none());
        let cargo = activity_from_tmux_foreground_command("cargo").expect("cargo command");
        assert_eq!(cargo.kind, "shell");
        assert_eq!(cargo.label, "Running shell");
        assert_eq!(cargo.detail.as_deref(), Some("cargo"));
    }
}
