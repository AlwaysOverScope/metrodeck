//! Wire types for the CloudKit Web Services record API (JSON, camelCase).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A CloudKit record. Field values use CloudKit's `{ "value": ..., "type": ... }` shape.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    pub record_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_type: Option<String>,
    /// Optimistic-concurrency tag from the last fetch; send it back with `Update`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_change_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub fields: Map<String, Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleted: bool,
}

impl Record {
    pub fn new(record_type: &str, record_name: &str) -> Self {
        Self {
            record_name: record_name.to_string(),
            record_type: Some(record_type.to_string()),
            ..Self::default()
        }
    }

    pub fn with_field(mut self, name: &str, value: Value) -> Self {
        self.fields.insert(name.to_string(), serde_json::json!({ "value": value }));
        self
    }

    pub fn field(&self, name: &str) -> Option<&Value> {
        self.fields.get(name).and_then(|f| f.get("value"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OperationType {
    Create,
    /// Fails with a conflict if the record changed since `record_change_tag`.
    Update,
    ForceUpdate,
    Replace,
    ForceReplace,
    Delete,
    ForceDelete,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordOperation {
    pub operation_type: OperationType,
    pub record: Record,
}

/// Per-record outcome of a modify/lookup: CloudKit reports record errors inside a 200.
#[derive(Debug, Clone, PartialEq)]
pub enum RecordResult {
    Ok(Record),
    Err { record_name: String, server_error_code: String, reason: String },
}

impl RecordResult {
    pub fn from_value(v: &Value) -> Self {
        if let Some(code) = v.get("serverErrorCode").and_then(Value::as_str) {
            return Self::Err {
                record_name: v.get("recordName").and_then(Value::as_str).unwrap_or_default().to_string(),
                server_error_code: code.to_string(),
                reason: v.get("reason").and_then(Value::as_str).unwrap_or_default().to_string(),
            };
        }
        match serde_json::from_value::<Record>(v.clone()) {
            Ok(r) => Self::Ok(r),
            Err(e) => Self::Err {
                record_name: v.get("recordName").and_then(Value::as_str).unwrap_or_default().to_string(),
                server_error_code: "INVALID_RECORD".into(),
                reason: e.to_string(),
            },
        }
    }
}

/// One page of `records/changes` for a zone.
#[derive(Debug, Clone)]
pub struct ChangesPage {
    pub records: Vec<RecordResult>,
    /// Pass back to get only later changes. Persist it with the local sync state.
    pub sync_token: Option<String>,
    pub more_coming: bool,
}
