//! Fleet-wide Agent Rules & Knowledge Base (`core.agent_rules`).
//!
//! Compiles global rules and attached `.md` files / resources into a Markdown block synced
//! into isolated `CLAUDE.md`, `GEMINI.md`, and Codex `AGENTS.md` profiles and queryable via MCP.

use std::path::PathBuf;

use metrodeck_protocol::{ExtensionPackage, ExtensionScope};
use serde_json::{json, Value};

use super::validate_outbound_remote_http_url;
use crate::state::AppState;

// ============================================================================
// Fleet Agent Rules & Knowledge Base Engine (`core.agent_rules`)
// ============================================================================

const MAX_KB_FILE_BYTES: u64 = 512 * 1024;
const DEFAULT_MAX_INLINE_RULES_CHARS: usize = 16_000;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FleetRuleResource {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    /// `"markdown_file" | "markdown_inline" | "file_path" | "url" | "note"`
    #[serde(default = "default_kb_kind")]
    pub kind: String,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    /// `"inline"` (embed content directly into compiled rules) or `"reference"` (index + MCP read)
    #[serde(default = "default_kb_inject_mode")]
    pub inject_mode: String,
    /// File name, local path, note path, or URL depending on `kind`
    #[serde(default)]
    pub source: String,
    /// Inline Markdown/text content (for uploaded `.md` files or inline docs)
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

fn default_kb_kind() -> String {
    "markdown_inline".into()
}

fn default_true_bool() -> bool {
    true
}

fn default_kb_inject_mode() -> String {
    "inline".into()
}

fn parse_fleet_rule_resources(ext: &ExtensionPackage) -> Vec<FleetRuleResource> {
    let Some(val) = ext.config_values.get("resources") else {
        return Vec::new();
    };
    let parsed_val: Value = match val {
        Value::String(raw) => serde_json::from_str(raw).unwrap_or(Value::Array(vec![])),
        other => other.clone(),
    };
    let mut items: Vec<FleetRuleResource> =
        serde_json::from_value(parsed_val).unwrap_or_default();
    for (idx, item) in items.iter_mut().enumerate() {
        if item.id.trim().is_empty() {
            item.id = format!("kb-{}", idx + 1);
        }
        if item.title.trim().is_empty() {
            item.title = if !item.source.trim().is_empty() {
                item.source.trim().to_string()
            } else {
                format!("Resource {}", idx + 1)
            };
        }
    }
    items
}

fn expand_home_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(trimmed)
}

fn is_allowed_kb_file_extension(path: &std::path::Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "md" | "markdown" | "txt" | "yaml" | "yml" | "json" | "toml" | "mdx" | "rst"
    )
}

fn is_sensitive_kb_filename(path: &std::path::Path) -> bool {
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if fname == ".env"
        || fname.starts_with(".env.")
        || matches!(
            fname.as_str(),
            "secrets.json"
                | "vault.json"
                | "vault.enc"
                | "hub-lease.json"
                | "peer-sync.token"
                | "credentials.json"
                | "id_rsa"
                | "id_ed25519"
                | "authorized_keys"
        )
    {
        return true;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "key" | "pem" | "p12" | "pfx" | "jks" | "kdbx" | "db" | "sqlite" | "sqlite3"
    )
}

fn allowed_kb_base_dirs(state: &AppState, project_id: Option<&str>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_canon = |p: PathBuf| {
        if let Ok(c) = std::fs::canonicalize(&p) {
            if c.is_dir() && !dirs.iter().any(|d| d == &c) {
                dirs.push(c);
            }
        }
    };

    push_canon(state.config.workspaces_dir.clone());
    push_canon(crate::notes::notes_root_path(state, None));
    if let Some(pid) = project_id {
        push_canon(crate::notes::notes_root_path(state, Some(pid)));
    }
    if let Some(data_parent) = state.config.workspaces_dir.parent() {
        push_canon(data_parent.join("portable"));
        push_canon(data_parent.join("notes"));
    }
    if let Ok(projects) = state.store.list_projects() {
        for prj in projects {
            if project_id.is_none() || project_id == Some(prj.id.as_str()) {
                let (_, root_opt) =
                    crate::project_fs::resolve_project_local_root_for_state(state, &prj);
                if let Some(root) = root_opt {
                    push_canon(root);
                }
            }
        }
    }
    dirs
}

fn resolve_confined_kb_file_path(
    state: &AppState,
    raw_src: &str,
    project_id: Option<&str>,
) -> Result<PathBuf, String> {
    let src = raw_src.trim();
    if src.is_empty() {
        return Err("file_path resource has an empty path".into());
    }
    if src.contains('\0') {
        return Err("file_path contains invalid NUL character".into());
    }
    let path = expand_home_path(src);
    if !is_allowed_kb_file_extension(&path) {
        return Err(format!(
            "local knowledge base file '{}' must be a Markdown or text/config document (.md, .txt, .yaml, .json, .toml)",
            path.display()
        ));
    }
    if is_sensitive_kb_filename(&path) {
        return Err(format!(
            "refusing to read sensitive file '{}' as a knowledge base resource",
            path.display()
        ));
    }
    let canonical_target = std::fs::canonicalize(&path)
        .map_err(|e| format!("cannot resolve knowledge base file '{}': {e}", path.display()))?;
    if !is_allowed_kb_file_extension(&canonical_target) || is_sensitive_kb_filename(&canonical_target)
    {
        return Err(format!(
            "refusing to read disallowed or sensitive file '{}'",
            canonical_target.display()
        ));
    }

    // Explicitly deny daemon credentials and vault directories even if nested inside a data dir.
    let creds_canon = std::fs::canonicalize(state.integrations.credentials_dir())
        .unwrap_or_else(|_| state.integrations.credentials_dir().to_path_buf());
    let vault_dir = crate::infra_registry::vault_root_dir(state);
    let vault_canon = std::fs::canonicalize(&vault_dir).unwrap_or(vault_dir);
    if canonical_target.starts_with(&creds_canon) || canonical_target.starts_with(&vault_canon) {
        return Err("knowledge base file_path cannot reside inside credentials or vault directories".into());
    }

    let allowed_dirs = allowed_kb_base_dirs(state, project_id);
    if !allowed_dirs.iter().any(|base| canonical_target.starts_with(base)) {
        return Err(format!(
            "knowledge base file '{}' is outside allowed workspace/notes directories",
            canonical_target.display()
        ));
    }
    Ok(canonical_target)
}

fn resolve_fleet_resource_content(
    state: &AppState,
    res: &FleetRuleResource,
    project_id: Option<&str>,
) -> Result<String, String> {
    match res.kind.as_str() {
        "markdown_file" | "markdown_inline" => Ok(res.content.clone()),
        "note" => {
            let note_path = res.source.trim();
            if note_path.is_empty() {
                return Err("note resource has an empty source path".into());
            }
            let note = crate::notes::read_note(state, project_id, note_path)?;
            Ok(note.content)
        }
        "file_path" => {
            let path = resolve_confined_kb_file_path(state, &res.source, project_id)?;
            let meta = std::fs::metadata(&path)
                .map_err(|e| format!("cannot read '{}': {e}", path.display()))?;
            if !meta.is_file() {
                return Err(format!("'{}' is not a regular file", path.display()));
            }
            if meta.len() > MAX_KB_FILE_BYTES {
                return Err(format!(
                    "'{}' exceeds maximum knowledge base file size ({} KiB)",
                    path.display(),
                    MAX_KB_FILE_BYTES / 1024
                ));
            }
            std::fs::read_to_string(&path)
                .map_err(|e| format!("failed reading '{}': {e}", path.display()))
        }
        "url" => {
            let src = res.source.trim();
            if !src.is_empty() {
                let _ = validate_outbound_remote_http_url(src, &[])?;
            }
            if !res.content.trim().is_empty() {
                Ok(format!("Reference URL: {src}\n\n{}", res.content.trim()))
            } else {
                Ok(format!("Reference URL: {src}"))
            }
        }
        _ => Ok(res.content.clone()),
    }
}

fn extension_applies_to_project(ext: &ExtensionPackage, project_id: Option<&str>) -> bool {
    match ext.scope {
        ExtensionScope::AllProjects => true,
        ExtensionScope::SelectedProjects => match project_id {
            Some(pid) => ext.project_ids.iter().any(|p| p == pid),
            // When syncing shared profile files without a single project context, apply if any project is selected.
            None => !ext.project_ids.is_empty(),
        },
    }
}

/// Compile the active `core.agent_rules` global instructions and attached Knowledge Base
/// into a clean Markdown block suitable for injection into `CLAUDE.md`, `GEMINI.md`, and `AGENTS.md`.
/// Returns `None` when the extension is disabled, out of scope, `auto_sync_profiles` is false (when
/// `respect_auto_sync` is true), or no rules/resources are configured.
pub fn render_fleet_rules_markdown(
    state: &AppState,
    project_id: Option<&str>,
    respect_auto_sync: bool,
) -> Option<String> {
    let ext = state.store.get_extension("core.agent_rules").ok()?;
    if !ext.enabled || !extension_applies_to_project(&ext, project_id) {
        return None;
    }
    if respect_auto_sync {
        let auto_sync = ext
            .config_values
            .get("auto_sync_profiles")
            .and_then(|v| {
                v.as_bool()
                    .or_else(|| v.as_str().map(|s| s.eq_ignore_ascii_case("true")))
            })
            .unwrap_or(true);
        if !auto_sync {
            return None;
        }
    }

    let global_rules = ext
        .config_values
        .get("global_rules")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let resources: Vec<FleetRuleResource> = parse_fleet_rule_resources(&ext)
        .into_iter()
        .filter(|r| r.enabled)
        .collect();

    if global_rules.is_empty() && resources.is_empty() {
        return None;
    }

    let max_inline_chars = ext
        .config_values
        .get("max_inline_chars")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
        .map(|n| (n as usize).clamp(1_000, 120_000))
        .unwrap_or(DEFAULT_MAX_INLINE_RULES_CHARS);

    let mut out = String::new();
    out.push_str("## MetroDeck Global Fleet Rules\n");
    if !global_rules.is_empty() {
        out.push_str(global_rules);
        out.push('\n');
    }

    if !resources.is_empty() {
        let mut inline_blocks: Vec<String> = Vec::new();
        let mut ref_lines: Vec<String> = Vec::new();
        let mut used_chars = 0usize;

        for res in &resources {
            let wants_inline = res.inject_mode.eq_ignore_ascii_case("inline") && res.kind != "url";
            if wants_inline {
                match resolve_fleet_resource_content(state, res, project_id) {
                    Ok(content) if !content.trim().is_empty() => {
                        let trimmed = content.trim();
                        let remaining = max_inline_chars.saturating_sub(used_chars);
                        if trimmed.len() <= remaining {
                            used_chars += trimmed.len();
                            let src_meta = if !res.source.trim().is_empty() {
                                format!(" (`{}`)", res.source.trim())
                            } else {
                                String::new()
                            };
                            inline_blocks.push(format!(
                                "#### {}{src_meta}\n{trimmed}",
                                res.title
                            ));
                            continue;
                        }
                    }
                    _ => {}
                }
            }

            let tag_str = if res.tags.is_empty() {
                String::new()
            } else {
                format!(" [tags: {}]", res.tags.join(", "))
            };
            let src_str = if !res.source.trim().is_empty() {
                format!(" — `{}`", res.source.trim())
            } else {
                String::new()
            };
            ref_lines.push(format!(
                "- **{}** (`id: {}`, `{}`){src_str}{tag_str}",
                res.title, res.id, res.kind
            ));
        }

        if !inline_blocks.is_empty() {
            out.push_str("\n### Fleet Knowledge Base (Attached Documents)\n");
            out.push_str(&inline_blocks.join("\n\n"));
            out.push('\n');
        }

        if !ref_lines.is_empty() {
            out.push_str("\n### Additional Knowledge Base Resources (On-Demand via MCP)\n");
            out.push_str("Use MetroDeck MCP `agent_rules_read_resource` (by `id` or `title`) or `agent_rules_search_kb` to read these attached resources when relevant:\n");
            out.push_str(&ref_lines.join("\n"));
            out.push('\n');
        }
    }

    Some(out.trim_end().to_string())
}

pub fn execute_agent_rules_action(
    state: &AppState,
    ext: &ExtensionPackage,
    action: &str,
    args: &Value,
    project_id: Option<&str>,
) -> Result<Value, String> {
    if !ext.enabled {
        return Err(
            "Fleet Agent Rules & Knowledge Base ('core.agent_rules') is disabled in Settings → Tools & Policy."
                .into(),
        );
    }
    let resources = parse_fleet_rule_resources(ext);
    let global_rules = ext
        .config_values
        .get("global_rules")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    match action {
        "rules.get_effective" => {
            let compiled = render_fleet_rules_markdown(state, project_id, false)
                .unwrap_or_else(|| "No global fleet rules or knowledge base resources configured yet.".into());
            let enabled_count = resources.iter().filter(|r| r.enabled).count();
            Ok(json!({
                "ok": true,
                "enabled": ext.enabled,
                "scope": ext.scope,
                "global_rules": global_rules,
                "resource_count": enabled_count,
                "compiled_markdown": compiled,
            }))
        }
        "rules.list_resources" => {
            let tag_filter = args
                .get("tag")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let list: Vec<Value> = resources
                .iter()
                .filter(|r| {
                    tag_filter.as_ref().is_none_or(|tf| {
                        r.tags.iter().any(|t| t.to_ascii_lowercase() == *tf)
                    })
                })
                .map(|r| {
                    let chars = if !r.content.is_empty() {
                        r.content.len()
                    } else {
                        resolve_fleet_resource_content(state, r, project_id)
                            .map(|c| c.len())
                            .unwrap_or(0)
                    };
                    json!({
                        "id": r.id,
                        "title": r.title,
                        "kind": r.kind,
                        "enabled": r.enabled,
                        "inject_mode": r.inject_mode,
                        "source": r.source,
                        "tags": r.tags,
                        "size_chars": chars,
                    })
                })
                .collect();
            Ok(json!({
                "ok": true,
                "count": list.len(),
                "resources": list,
            }))
        }
        "rules.read_resource" => {
            let target = args
                .get("id")
                .or_else(|| args.get("title"))
                .or_else(|| args.get("resource"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "id or title is required".to_string())?;
            let found = resources
                .iter()
                .find(|r| {
                    r.id.eq_ignore_ascii_case(target)
                        || r.title.eq_ignore_ascii_case(target)
                        || r.source.eq_ignore_ascii_case(target)
                })
                .ok_or_else(|| format!("Knowledge base resource '{target}' not found"))?;
            if !found.enabled {
                return Err(format!("Knowledge base resource '{}' is disabled", found.title));
            }
            let content = resolve_fleet_resource_content(state, found, project_id)?;
            Ok(json!({
                "ok": true,
                "id": found.id,
                "title": found.title,
                "kind": found.kind,
                "source": found.source,
                "tags": found.tags,
                "content": content,
            }))
        }
        "rules.search_kb" => {
            let query = args
                .get("query")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "query is required".to_string())?;
            let q_lower = query.to_ascii_lowercase();
            let mut hits: Vec<Value> = Vec::new();

            if !global_rules.trim().is_empty() && global_rules.to_ascii_lowercase().contains(&q_lower) {
                let matching_lines: Vec<String> = global_rules
                    .lines()
                    .enumerate()
                    .filter(|(_, l)| l.to_ascii_lowercase().contains(&q_lower))
                    .take(8)
                    .map(|(i, l)| format!("L{}: {}", i + 1, l.trim()))
                    .collect();
                hits.push(json!({
                    "id": "global_rules",
                    "title": "Global Fleet Rules",
                    "kind": "global_rules",
                    "matches": matching_lines,
                }));
            }

            for res in resources.iter().filter(|r| r.enabled) {
                let content = resolve_fleet_resource_content(state, res, project_id)
                    .unwrap_or_default();
                let title_hit = res.title.to_ascii_lowercase().contains(&q_lower)
                    || res.tags.iter().any(|t| t.to_ascii_lowercase().contains(&q_lower));
                let matching_lines: Vec<String> = content
                    .lines()
                    .enumerate()
                    .filter(|(_, l)| l.to_ascii_lowercase().contains(&q_lower))
                    .take(8)
                    .map(|(i, l)| format!("L{}: {}", i + 1, l.trim()))
                    .collect();
                if title_hit || !matching_lines.is_empty() {
                    hits.push(json!({
                        "id": res.id,
                        "title": res.title,
                        "kind": res.kind,
                        "source": res.source,
                        "tags": res.tags,
                        "matches": matching_lines,
                    }));
                }
            }

            Ok(json!({
                "ok": true,
                "query": query,
                "hit_count": hits.len(),
                "hits": hits,
            }))
        }
        other => Err(format!("unknown agent rules action '{other}'")),
    }
}

