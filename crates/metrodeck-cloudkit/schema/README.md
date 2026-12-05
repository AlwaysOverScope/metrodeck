# MetroDeck iCloud (CloudKit) schema: DRAFT for review

Container: `iCloud.dev.metrodeck.app`. All data lives in the **private database** of the
signed-in user, in a custom zone, so it counts against *their* iCloud storage and no one
else (including us) can read it.

> **Deploying the schema to Production can't be undone.** After that, record types and fields
> can only be added, never removed or changed. Review this before running the Production
> deploy in the CloudKit Console.

> **The web API never creates record types on the fly**, not even in Development (confirmed
> by the Phase 0 spike: `NOT_FOUND: could not find record_type`). Create every type below
> by hand in CloudKit Console → Development → Schema → Record Types before first use.
> Field names are case-sensitive.

## Zone

| Zone | Database | Why |
|---|---|---|
| `MetroDeck` | private | Custom zones support `records/changes` with a sync token: fetch only what changed. |

## Record types

### `SyncBundle`: secret-free account bundle (same content as the Google Drive `appDataFolder` file)

One record, `recordName = "account-bundle"`.

| Field | Type | Notes |
|---|---|---|
| `bundle` | Asset | The JSON bundle `storage_sync.rs` already builds for Google Drive. Assets keep it outside the 1 MB record limit. |
| `formatVersion` | Int(64) | The bundle's own version, so the format can evolve without schema changes. |
| `contentSha256` | String | Lets a device skip downloading an unchanged bundle. |
| `deviceId` | String | Last writer (diagnostics, conflict messages). |
| `updatedAt` | Date/Time | Last write by MetroDeck (separate from CloudKit's own modification time). |

Writes use `update` with the last `recordChangeTag`. On a conflict: download, merge (the
existing Drive merge logic), and retry.

### `VaultEnvelope`: one end-to-end encrypted secret (`metrodeck_vault::EncryptedVaultEntry`)

`recordName = entry_id` (a SHA-256 prefix, not the secret's name).

| Field | Type | Notes |
|---|---|---|
| `envelope` | String | The whole `EncryptedVaultEntry` JSON: ciphertext, KDF, salt, nonce. Already encrypted on the device. |
| `updatedAt` | Date/Time | Last-writer-wins merge input (the same rule as the existing transports). |
| `deleted` | Int(64) | 1 = tombstone, so deletions sync. |

**Review point:** `EncryptedVaultEntry.rel_path` (e.g. `project-secrets/<id>.secret`) is
plaintext inside the envelope. Apple can't read the secret values, but it could see path names
like these. Decide whether to accept that, or to encrypt `rel_path` for this transport (as the
other transports would need too).

## Permissions

The private database is readable only by its owner, so the default security roles are enough.
Nothing goes in the public database.

## Evolution rules

1. Add new optional fields; never repurpose existing ones.
2. Put version numbers inside the data (`formatVersion`, `EncryptedVaultEntry.version`) rather
   than in the schema.
3. Deploy to Production only from a reviewed change to this file.
