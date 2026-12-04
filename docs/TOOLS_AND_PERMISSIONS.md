# Least-Privilege Permissions & `auto-entity-tools` Integration

`auto-entity` starts **least-permissible** (`PolicyEffect::Deny`). Neither AI agents inside `lock-ai` sandboxes nor newly installed tools from `auto-entity-tools` receive implicit authority.

## 1. Custom Tool Registration (`POST /api/v1/tools`)

Tools provided by `auto-entity-tools` (or user-defined scripts) register a `ToolDefinition` supporting `http`, `exec`, `unix`, or `builtin` transports.

Every tool declares its `declared_permissions`:
- `lockai_capabilities`: capability names to expose inside `lock-ai` sandboxes when enabled.
- `required_domains`: upstream API domains required on the host side.
- `required_secrets`: host-side secret names (kept strictly on host; never injected into sandboxes).
- `requires_operator_opt_in`: defaults to `true`—registering a disabled tool automatically creates a `ToolPermissionGrant` approval card so the operator explicitly reviews and enables it.

## 2. Example Workflow: Custom Invoice System (Draft → Phone Review → Send)

```mermaid
sequenceDiagram
    participant User as "User (Android / STT)"
    participant Core as "auto-entity Core"
    participant Sandbox as "lock-ai Agent (Zero Internet)"
    participant Invoice as "auto-entity-tools (Invoice System)"

    User->>Core: "Create an invoice for Acme Corp ($2,500)"
    Core->>Sandbox: "Forward prompt to project agent"
    Sandbox->>Core: "lockctl call invoice.create_draft (via /spi/lockai/invoke)"
    Core->>Core: "Policy Prover checks entity:agent -> invoice.create_draft (Allow)"
    Core->>Invoice: "POST /invoke invoice.create_draft"
    Invoice-->>Core: "{draft_id, preview, summary, follow_up_args}"
    Core->>Core: "Create durable ApprovalItem (ToolActionReview)"
    Core-->>User: "Android Push + Durable Inbox: Review & Send Invoice"
    Note over User: "User reviews line items on phone<br/>(even after subway signal returns)"
    User->>Core: "POST /api/v1/sync DecideApproval(approve=true, command_id=...)"
    Core->>Invoice: "Trusted host executes invoice.send (with host API key)"
    Invoice-->>Core: "{status: sent, sent_at: ...}"
    Core-->>User: "Approval Fulfilled (idempotent ack)"
```

Notice the security boundary:
- `invoice.create_draft` has `expose_to_lockai: true`, so an authorized project agent can prepare drafts using your exact custom invoicing system.
- `invoice.send` has `expose_to_lockai: false` and `default_effect: deny`. Even a prompt-injected agent can **never** directly send an invoice—only your signed approval triggers the trusted host continuation.

## 3. Speech-to-Text (STT) Wrapper Contract (`auto-entity-tools`)

See [`configs/tools/stt-tool.example.json`](../configs/tools/stt-tool.example.json). The Android/Desktop UI records voice commands, sends audio to `stt.transcribe` via `auto-entity-tools` (local Whisper/faster-whisper on your homelab GPU or CPU), and populates the prompt composer or offline command queue.
