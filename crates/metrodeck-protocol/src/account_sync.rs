use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

use crate::{ExtensionPackage, ManagedInfraSpec, Project, ProjectSecretSpec, TaskItem};

/// How the user chose to save & sync their MetroDeck setup on first launch (or later in Setup).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncStorageMode {
    /// Stay 100% local on this PC (no sign-in required; upgradeable anytime).
    LocalOnly,
    /// Signed-in Setup Profile (Google, GitHub, GitLab, OIDC) syncing project settings & UI state across Desktop & Android.
    AccountSync,
    /// Sync secret-free portable state & Infra endpoints via Google Drive hidden `appDataFolder`.
    GoogleDrive,
    /// Secret-free Private Git repo sync.
    PrivateGit,
    /// Replicated directory / NAS backup sync.
    ReplicatedDir,
}

impl Default for SyncStorageMode {
    fn default() -> Self {
        Self::LocalOnly
    }
}

/// Identity provider linked to the user's Setup Sync Profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncIdentityProvider {
    Google,
    Github,
    Gitlab,
    Oidc,
    Local,
}

impl SyncIdentityProvider {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Github => "github",
            Self::Gitlab => "gitlab",
            Self::Oidc => "oidc",
            Self::Local => "local",
        }
    }
}

/// An external identity account linked to the same MetroDeck Setup Sync Profile.
/// Ready to anchor future multi-user collaboration workspaces (`subject` + `provider`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkedIdentityAccount {
    pub id: String,
    pub provider: SyncIdentityProvider,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    /// Provider subject / user ID (e.g. Google OIDC `sub`, GitHub user ID, etc.).
    pub subject: String,
    #[serde(default)]
    pub is_primary: bool,
    /// Optional reference to an existing `ProviderIntegration` (e.g. connected GitHub/GitLab/Gemini account).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_id: Option<String>,
    /// OIDC issuer URL (e.g. `https://accounts.google.com`) so the same login can authenticate directly to Infras!
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc_issuer_url: Option<String>,
    /// OIDC client ID used with this account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc_client_id: Option<String>,
    #[serde(default)]
    pub has_vault_token: bool,
    pub linked_at: DateTime<Utc>,
}

/// A desktop, mobile (Android), or web client device synced with this Setup Profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncedDeviceRecord {
    pub client_id: String,
    pub device_name: String,
    /// `"desktop"` | `"android"` | `"web"`
    pub platform: String,
    pub last_sync_at: DateTime<Utc>,
    /// Optional non-loopback daemon endpoints (`https://...`, `http://100.x.y.z:8420`, LAN URLs)
    /// advertised automatically so two standalone machines signed into the same account can elect
    /// a realtime WebSocket collaboration hub without manual relay configuration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub collab_endpoints: Vec<String>,
}

/// Portable UI & project settings synced automatically between Desktop and Android devices.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncedClientPreferences {
    #[serde(default)]
    pub project_tab_order: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(default)]
    pub spawn_yolo_mode: bool,
    #[serde(default = "default_true_pref")]
    pub pinned_project_tabs: bool,
    #[serde(default)]
    pub extra: BTreeMap<String, Value>,
}

fn default_true_pref() -> bool {
    true
}

/// Persistent Setup Sync Profile (secret-free — tokens stay strictly in `vault/account-sync/`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupSyncProfile {
    pub profile_id: String,
    #[serde(default)]
    pub onboarding_completed: bool,
    #[serde(default)]
    pub storage_mode: SyncStorageMode,
    #[serde(default = "default_profile_name")]
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_email: Option<String>,
    /// Optional active cloud sync provider ID (`"google_drive"`, `"apple_icloud"`, `"onedrive"`, `"s3"`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_sync_endpoint: Option<String>,
    #[serde(default = "default_true_pref")]
    pub auto_sync_android: bool,
    #[serde(default)]
    pub linked_accounts: Vec<LinkedIdentityAccount>,
    #[serde(default)]
    pub devices: Vec<SyncedDeviceRecord>,
    #[serde(default)]
    pub preferences: SyncedClientPreferences,
    /// User's chosen default secret vault (`"bitwarden"`, `"one_password"`, `"hashicorp_vault"`,
    /// `"infisical"`, or `"local_host"`). Synced across devices so all integrations save &
    /// reference secrets in one unified vault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_secret_vault: Option<String>,
    /// Optional vault target/container (e.g., Bitwarden Secrets Manager project UUID or 1Password vault name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_vault_target: Option<String>,
    /// Anchor flag indicating this profile's `profile_id` + `linked_accounts` are ready for the future Collab Stack.
    #[serde(default = "default_true_pref")]
    pub collab_ready: bool,
    #[serde(default)]
    pub sync_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

fn default_profile_name() -> String {
    "Personal Setup".into()
}

/// Current schema version of `SetupSyncBundle` (stored in Google Drive `appDataFolder`,
/// Private Git / Replicated Dir bundles, and Desktop ↔ Android setup sync).
pub const SETUP_BUNDLE_SCHEMA_VERSION: u32 = 2;

fn default_legacy_bundle_schema_version() -> u32 {
    1
}

/// Complete secret-free setup snapshot synced bidirectionally between Desktop and Android devices
/// (and stored as `metrodeck-portable-bundle.json` in Google Drive `appDataFolder`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupSyncBundle {
    /// Forward-migratable bundle schema version (`1` for legacy unversioned bundles, `2` for current).
    #[serde(default = "default_legacy_bundle_schema_version")]
    pub schema_version: u32,
    /// Optional MetroDeck daemon/app SemVer that produced this snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    pub profile: SetupSyncProfile,
    pub projects: Vec<Project>,
    pub managed_infras: Vec<ManagedInfraSpec>,
    pub extensions: Vec<ExtensionPackage>,
    /// All project tasks for serverless-first bidirectional sync.
    #[serde(default)]
    pub tasks: Vec<TaskItem>,
    /// Secret-free markdown notes keyed by `project_id -> relative_note_path -> content`.
    #[serde(default)]
    pub notes: BTreeMap<String, BTreeMap<String, String>>,
    /// Per-file modification timestamps keyed by `project_id -> relative_note_path -> updated_at`,
    /// used by bidirectional sync so an unchanged file in a newly exported bundle never clobbers
    /// a newer edit on another device.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub note_meta: BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
    /// Per-note deletion/rename tombstones keyed by `project_id -> relative_note_path -> deleted_at`,
    /// so note deletes and renames propagate cleanly across devices without resurrecting stale files.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub note_tombstones: BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
    /// Secret-free secret metadata & external secret manager refs (`bw://`, `op://`, `vault://`).
    /// Raw secret values are NEVER included (`is_set` is always false here).
    #[serde(default, alias = "project_secrets")]
    pub secrets: Vec<ProjectSecretSpec>,
    /// Secret-free AI/Git provider integration stubs (account labels, IDs, and `external_secret_ref`
    /// pointers only; raw tokens & vault credentials stay strictly local).
    #[serde(default)]
    pub integrations: Vec<crate::ProviderIntegration>,
    /// Optional deletion tombstones (`item_id -> deleted_at`) so deletes propagate cleanly during LWW merge.
    #[serde(default)]
    pub tombstones: BTreeMap<String, DateTime<Utc>>,
    pub exported_at: DateTime<Utc>,
}

/// Request from First-Launch Onboarding or Setup to choose Local vs Account Sync (Google/GitHub/GitLab/OIDC).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompleteOnboardingRequest {
    pub storage_mode: SyncStorageMode,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub cloud_sync_endpoint: Option<String>,
    #[serde(default)]
    pub auto_sync_android: Option<bool>,
    /// Optional initial account to sign in & link immediately during onboarding.
    #[serde(default)]
    pub initial_account: Option<LinkAccountRequest>,
}

/// Request to link a Google, GitHub, GitLab, or OIDC account to the current Setup Profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkAccountRequest {
    pub provider: SyncIdentityProvider,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
    /// Optional existing connected `ProviderIntegration` ID to link in 1 click.
    #[serde(default)]
    pub integration_id: Option<String>,
    /// Optional OAuth/OIDC access or ID token stored strictly in local `vault/account-sync/`.
    #[serde(default)]
    pub access_token: Option<String>,
    /// Optional OAuth refresh token stored strictly in local `vault/account-sync/` so the daemon
    /// can renew expiring Google Drive / OIDC access tokens without prompting again.
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// Optional OIDC ID token stored strictly in local `vault/account-sync/`.
    #[serde(default)]
    pub id_token: Option<String>,
    /// Optional access token lifetime in seconds.
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub oidc_issuer_url: Option<String>,
    #[serde(default)]
    pub make_primary: bool,
}

/// Request to start an interactive browser OAuth2 / OIDC login flow (e.g. Connect with Google).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartOAuthLinkRequest {
    pub provider: SyncIdentityProvider,
    #[serde(default)]
    pub client_id: Option<String>,
    /// Optional OAuth Client Secret (required for Google/GitHub Web OAuth clients; stored strictly in host 0600 vault).
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub oidc_issuer_url: Option<String>,
    #[serde(default)]
    pub redirect_base_url: Option<String>,
    /// Optional mobile deep-link redirect target (e.g. `metrodeck://auth/callback`)
    /// so Android Chrome Custom Tabs automatically foreground the app after OAuth completes.
    #[serde(default)]
    pub mobile_redirect_uri: Option<String>,
    /// If true, persist the supplied `client_id` / `client_secret` / `oidc_issuer_url` so future logins are 1-click.
    #[serde(default)]
    pub save_client_config: bool,
    /// If true (desktop Tauri client), launch the authorize URL directly in the host OS browser.
    #[serde(default)]
    pub open_host_browser: bool,
}

/// Request to save a provider's OAuth Client ID (and optional Client Secret in host 0600 vault),
/// OR configure a stateless MetroDeck OAuth Broker URL (e.g. `https://auth.metrodeck.app`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveOAuthClientConfigRequest {
    pub provider: SyncIdentityProvider,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub oidc_issuer_url: Option<String>,
    #[serde(default)]
    pub auth_broker_url: Option<String>,
}

/// Request sent by Desktop or Android clients to sync project settings & UI preferences.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushSetupSyncRequest {
    pub client_id: String,
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub base_revision: Option<u64>,
    #[serde(default)]
    pub preferences: Option<SyncedClientPreferences>,
}
