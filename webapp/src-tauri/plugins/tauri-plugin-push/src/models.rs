use serde::{Deserialize, Serialize};

/// Reply of `plugin:push|get_token`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenResponse {
    pub token: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionStatus {
    Granted,
    Denied,
}

/// Reply of `plugin:push|request_permission`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PermissionResponse {
    pub status: PermissionStatus,
}

/// Payload of `push://token-refresh`, also the shape Kotlin sends over the handler channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenRefreshPayload {
    pub token: String,
}