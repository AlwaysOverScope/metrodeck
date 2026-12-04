# Changelog

## [v0.2.1] - 2026-12-04

- Release v0.2.1

## [v0.2.0] - 2026-12-04

- Release v0.2.0

All notable changes to **MetroDeck** (Core Daemon, CLI, and Desktop/Mobile App) are documented here.

## [v0.1.0] - 2026-11-29

### Added
- Core control-plane daemon (`metrodeck-daemon`) with durable SQLite event log, offline-first sync outbox, and resumable SSE streaming.
- Persistent `tmux` agent orchestration (`claude`, `agy`, `codex`) with Clawtree-style crash recovery and idle reaping.
- Live multi-account OAuth quota tracking (Claude & Gemini dynamic usage windows) and project-scoped account switching.
- Integrated VS Code workspace (Desktop + embedded VS Code Web) and Branch → Approval Code Review pipeline with MCP tools (`submit_code_review`, `get_review_status`) and live git push-guard shim.
- Unified Versioning & Self-Update system across `metrodeck-daemon`, `metrodeck` CLI, and Vue 3 / Tauri v2 App.
