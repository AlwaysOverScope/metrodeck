//! `aet-invoice`: Trusted host-side invoicing tool provider for `auto-entity`.
//!
//! Stores invoice drafts and sent invoices in a local SQLite WAL ledger and implements
//! `auto-entity`'s 2-phase human review workflow (`invoice.create_draft` -> Android phone
//! review -> `invoice.send`).

pub mod handlers;
pub mod render;
pub mod store;

pub use handlers::{
    DEFAULT_BIND, DEFAULT_ENDPOINT, InvoiceAppState, InvoiceServiceConfig, build_router,
    default_manifests,
};
pub use render::{render_preview_text, render_receipt_markdown};
pub use store::{InvoiceLedger, InvoiceRecord, InvoiceStatus, LineItem};
