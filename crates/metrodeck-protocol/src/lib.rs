//! Shared domain models, extension manifests, policy schemas, and wire contracts for MetroDeck.
//!
//! Consumed by `metrodeck-server`, `metrodeck-store`, `metrodeck-policy`, `metrodeck-vault`,
//! `metrodeck-tools-bridge`, `metrodeck-cli`, `mdt-*` tool providers, and the Tauri/Vue UI.

pub mod account_sync;
pub mod capsules;
pub mod clawtree;
pub mod collab;
pub mod compute;
pub mod entity;
pub mod extensions;
pub mod git;
pub mod ids;
pub mod infra;
pub mod integrations;
pub mod lockai;
pub mod managed_infra;
pub mod policy;
pub mod project;
pub mod secrets;
pub mod sync;
pub mod tools;
pub mod usage;
pub mod vm_terminal;

pub use account_sync::*;
pub use capsules::*;
pub use clawtree::*;
pub use collab::*;
pub use compute::*;
pub use entity::*;
pub use extensions::*;
pub use git::*;
pub use ids::*;
pub use infra::*;
pub use integrations::*;
pub use lockai::*;
pub use managed_infra::*;
pub use policy::*;
pub use project::*;
pub use secrets::*;
pub use sync::*;
pub use tools::*;
pub use usage::*;
pub use vm_terminal::*;
