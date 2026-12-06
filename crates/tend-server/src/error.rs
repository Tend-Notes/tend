// SPDX-License-Identifier: MIT WITH Commons-Clause
//! Error handling for the server

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use regex::Regex;
use serde_json::json;
use std::sync::LazyLock;

/// Regex to match file paths (Unix and Windows style)
static PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    // Match Unix paths (/foo/bar) and Windows paths (C:\foo\bar)
    Regex::new(r#"(?:[A-Za-z]:)?(?:[/\\][\w\-. ]+)+"#).unwrap()
});

/// Sanitize error message to remove sensitive information like file paths
fn sanitize_error(msg: &str) -> String {
    PATH_RE.replace_all(msg, "[path]").to_string()
}

/// Application error type
#[derive(Debug)]
pub enum AppError {
    NotFound(String),
    BadRequest(String),
    Unauthorized(String),
    Internal(String),
    Storage(tend_storage::StorageError),
    Search(tend_search::SearchError),
    Git(tend_git::GitError),
    /// Version conflict - another client modified the resource
    Conflict {
        current_version: u64,
        message: String,
    },
    /// The active garden is encrypted and locked - the client must send the
    /// passphrase to `POST /gardens/unlock` before anything else will work.
    Locked {
        garden_id: String,
        message: String,
    },
    /// The passphrase was right, but the garden is still encrypted with its
    /// legacy X25519 key. It stays locked until the client repeats the unlock
    /// with `upgrade: true`, which is how the user's agreement reaches us.
    UpgradeRequired {
        garden_id: String,
    },
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        match self {
            AppError::NotFound(msg) => {
                let body = Json(json!({ "error": sanitize_error(&msg) }));
                (StatusCode::NOT_FOUND, body).into_response()
            }
            AppError::BadRequest(msg) => {
                let body = Json(json!({ "error": sanitize_error(&msg) }));
                (StatusCode::BAD_REQUEST, body).into_response()
            }
            AppError::Unauthorized(msg) => {
                let body = Json(json!({ "error": sanitize_error(&msg) }));
                (StatusCode::UNAUTHORIZED, body).into_response()
            }
            AppError::Internal(msg) => {
                // Log full error for debugging, return sanitized to client
                tracing::error!("Internal error: {}", msg);
                let body = Json(json!({ "error": sanitize_error(&msg) }));
                (StatusCode::INTERNAL_SERVER_ERROR, body).into_response()
            }
            AppError::Storage(e) => {
                let msg = e.to_string();
                tracing::error!("Storage error: {}", msg);
                let body = Json(json!({ "error": sanitize_error(&msg) }));
                (StatusCode::INTERNAL_SERVER_ERROR, body).into_response()
            }
            AppError::Search(e) => {
                let msg = e.to_string();
                tracing::error!("Search error: {}", msg);
                let body = Json(json!({ "error": sanitize_error(&msg) }));
                (StatusCode::INTERNAL_SERVER_ERROR, body).into_response()
            }
            AppError::Git(e) => {
                let msg = e.to_string();
                tracing::error!("Git error: {}", msg);
                let body = Json(json!({ "error": sanitize_error(&msg) }));
                (StatusCode::INTERNAL_SERVER_ERROR, body).into_response()
            }
            AppError::Conflict {
                current_version,
                message,
            } => {
                let body = Json(json!({
                    "error": sanitize_error(&message),
                    "code": "VERSION_CONFLICT",
                    "currentVersion": current_version,
                }));
                (StatusCode::CONFLICT, body).into_response()
            }
            AppError::Locked { garden_id, message } => {
                let body = Json(json!({
                    "error": sanitize_error(&message),
                    "code": "UNLOCK_REQUIRED",
                    "gardenId": garden_id,
                }));
                (StatusCode::LOCKED, body).into_response()
            }
            AppError::UpgradeRequired { garden_id } => {
                let body = Json(json!({
                    "error": "This garden's encryption must be upgraded before it can be opened.",
                    "code": "UPGRADE_REQUIRED",
                    "gardenId": garden_id,
                }));
                (StatusCode::CONFLICT, body).into_response()
            }
        }
    }
}

/// Turn a failed unlock into the response the client acts on.
///
/// | cause                                   | response                    |
/// |-----------------------------------------|-----------------------------|
/// | garden has only its legacy X25519 key   | 409 `UPGRADE_REQUIRED`      |
/// | wrong passphrase                        | 401 "Invalid passphrase"    |
/// | anything else                           | 500                         |
///
/// The upgrade case is checked by type, the passphrase case by message: that
/// one reaches here as a `StorageError::Other` string from several places.
pub fn unlock_error(e: anyhow::Error, garden_id: &str) -> AppError {
    if matches!(
        e.downcast_ref::<tend_storage::StorageError>(),
        Some(tend_storage::StorageError::UpgradeRequired)
    ) {
        return AppError::UpgradeRequired { garden_id: garden_id.to_string() };
    }
    if e.to_string().contains("Invalid passphrase") {
        return AppError::Unauthorized("Invalid passphrase".to_string());
    }
    AppError::Internal(format!("Failed to unlock garden: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tend_storage::StorageError;

    /// The status and `code` field a response carries.
    async fn status_and_code(error: AppError) -> (StatusCode, Option<String>) {
        let response = error.into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        (status, body.get("code").and_then(|c| c.as_str()).map(String::from))
    }

    #[tokio::test]
    async fn unlock_error_table() {
        let cases: Vec<(anyhow::Error, StatusCode, Option<&str>)> = vec![
            // normal
            (StorageError::UpgradeRequired.into(), StatusCode::CONFLICT, Some("UPGRADE_REQUIRED")),
            (
                StorageError::Other("Invalid passphrase".into()).into(),
                StatusCode::UNAUTHORIZED,
                None,
            ),
            // boundary: the same causes wrapped in context still read the same
            (
                anyhow::Error::from(StorageError::UpgradeRequired).context("opening garden"),
                StatusCode::CONFLICT,
                Some("UPGRADE_REQUIRED"),
            ),
            // degenerate: an unrelated failure is a server error, not a prompt
            (anyhow::anyhow!("disk on fire"), StatusCode::INTERNAL_SERVER_ERROR, None),
            (StorageError::Other(String::new()).into(), StatusCode::INTERNAL_SERVER_ERROR, None),
        ];
        for (i, (error, status, code)) in cases.into_iter().enumerate() {
            let got = status_and_code(unlock_error(error, "g1")).await;
            assert_eq!(got, (status, code.map(String::from)), "case {i}");
        }
    }

    #[tokio::test]
    async fn upgrade_required_names_the_garden() {
        let response = AppError::UpgradeRequired { garden_id: "g1".into() }.into_response();
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["gardenId"], "g1");
    }
}

impl From<tend_storage::StorageError> for AppError {
    fn from(e: tend_storage::StorageError) -> Self {
        match e {
            tend_storage::StorageError::NotFound(msg) => AppError::NotFound(msg),
            _ => AppError::Storage(e),
        }
    }
}

impl From<tend_core::CoreError> for AppError {
    fn from(e: tend_core::CoreError) -> Self {
        match e {
            // The optimistic-concurrency failure the client turns back into a
            // conflict dialog; it needs the current version, not just a message.
            tend_core::CoreError::VersionConflict { current, .. } => AppError::Conflict {
                current_version: current,
                message: e.to_string(),
            },
            tend_core::CoreError::InvalidUuid(_)
            | tend_core::CoreError::InvalidDate(_)
            | tend_core::CoreError::ParseError(_) => AppError::BadRequest(e.to_string()),
            tend_core::CoreError::BlockNotFound(msg) | tend_core::CoreError::PageNotFound(msg) => {
                AppError::NotFound(msg)
            }
            tend_core::CoreError::SerializationError(_) => AppError::Internal(e.to_string()),
        }
    }
}

impl From<tend_search::SearchError> for AppError {
    fn from(e: tend_search::SearchError) -> Self {
        AppError::Search(e)
    }
}

impl From<tend_git::GitError> for AppError {
    fn from(e: tend_git::GitError) -> Self {
        AppError::Git(e)
    }
}

impl From<anyhow::Error> for AppError {
    fn from(e: anyhow::Error) -> Self {
        // A locked garden is a normal state, not a server fault: it is what
        // every request reports after a restart with an encrypted garden
        // active. Answer 423 so the client knows to ask for the passphrase
        // instead of showing a 500.
        if let Some(locked) = e.downcast_ref::<crate::state::GardenLocked>() {
            return AppError::Locked {
                garden_id: locked.garden_id.clone(),
                message: "This garden is encrypted. Please provide passphrase to unlock."
                    .to_string(),
            };
        }
        AppError::Internal(e.to_string())
    }
}
