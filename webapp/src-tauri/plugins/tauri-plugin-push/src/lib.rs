//! FCM push notifications for the tutor Android app.

use tauri::plugin::{Builder, TauriPlugin};
use tauri::Runtime;

mod commands;
mod mobile;
mod models;

pub use models::{PermissionResponse, PermissionStatus, TokenRefreshPayload, TokenResponse};

/// Registers the plugin. Command handlers are no-ops off Android.
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("push")
        .invoke_handler(tauri::generate_handler![
            commands::get_token,
            commands::request_permission
        ])
        .setup(|app, api| {
            mobile::init(app, api)?;
            Ok(())
        })
        .build()
}