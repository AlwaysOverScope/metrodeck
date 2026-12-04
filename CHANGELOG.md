# Changelog

All notable changes to **Auto-Entity** (Core Daemon, CLI, and Dashboard) are documented here.

## [v0.1.0] - 2026-11-29

### Added
- Core control-plane daemon (`ae-daemon`) with durable SQLite event log, offline-first sync outbox, and resumable SSE streaming.
- Persistent `tmux` agent orchestration (`claude`, `agy`, `codex`) with Clawtree-style crash recovery and idle reaping.
- Live multi-account OAuth quota tracking (Claude & Gemini dynamic usage windows) and project-scoped account switching.
- Integrated VS Code workspace (Desktop + embedded VS Code Web) and Branch → Approval Code Review pipeline with MCP tools (`submit_code_review`, `get_review_status`) and live git push-guard shim.
- Unified Versioning & Self-Update system across `ae-daemon`, `ae` CLI, and Vue 3 / Tauri v2 Dashboard.
