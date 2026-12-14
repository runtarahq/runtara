//! Wire shapes of run services shared by the host and the guest.

use serde::{Deserialize, Serialize};

/// The JSON announcement of a lifecycle signal: everything but its payload.
/// Sent in `Runtara-Signal` (with the payload as the body) and
/// `Runtara-Pending-Signal` (on checkpoint writes).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleNotice {
    pub signal_type: String,
    pub command_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<String>,
}

/// A custom signal waiting at a checkpoint, announced without its payload in
/// `Runtara-Custom-Signal`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomSignalNotice {
    pub signal_id: String,
    pub checkpoint_id: String,
}

/// One line of `POST /v1/events`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub kind: String,
    #[serde(default)]
    pub payload: serde_json::Value,
}

/// Safe actor metadata for a user-answered managed input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputActor {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

/// A managed input as `GET` and `DELETE /v1/inputs/{signalId}` report it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum InputRead {
    /// Awaiting a response before its deadline.
    Open,
    /// The response that won; immutable and retained for replay.
    #[serde(rename_all = "camelCase")]
    Accepted {
        value: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answered_by: Option<InputActor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accepted_at: Option<String>,
    },
    /// Closed without a response; `reason` is machine-readable.
    Closed { reason: String },
}
