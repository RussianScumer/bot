//! Platform bridge: Android forwards to `PushPlugin.kt`; other targets report "not configured".

use tauri::{AppHandle, Manager, Runtime};

use crate::models::{PermissionResponse, TokenResponse};

#[cfg(target_os = "android")]
use crate::models::TokenRefreshPayload;
#[cfg(target_os = "android")]
use tauri::{
    Emitter,
    ipc::{Channel, InvokeResponseBody},
    plugin::PluginHandle,
};

#[cfg(target_os = "android")]
const PLUGIN_IDENTIFIER: &str = "ru.vasiavoron.tutor.push";

/// Managed state of the plugin: the Kotlin handle on Android, nothing elsewhere.
pub(crate) struct Push<R: Runtime> {
    #[cfg(target_os = "android")]
    handle: PluginHandle<R>,
    #[cfg(not(target_os = "android"))]
    _marker: std::marker::PhantomData<fn() -> R>,
}

impl<R: Runtime> Push<R> {
    pub(crate) fn get_token(&self) -> Result<TokenResponse, String> {
        #[cfg(target_os = "android")]
        {
            self.handle
                .run_mobile_plugin::<TokenResponse>("getToken", ())
                .map_err(|e| e.to_string())
        }
        #[cfg(not(target_os = "android"))]
        {
            Err("push is only supported on Android".to_string())
        }
    }

    pub(crate) fn request_permission(&self) -> Result<PermissionResponse, String> {
        #[cfg(target_os = "android")]
        {
            self.handle
                .run_mobile_plugin::<PermissionResponse>("requestPermission", ())
                .map_err(|e| e.to_string())
        }
        #[cfg(not(target_os = "android"))]
        {
            Err("push is only supported on Android".to_string())
        }
    }
}

/// Registers the Kotlin plugin (Android only) and wires the token-refresh channel.
pub(crate) fn init<R: Runtime>(
    app: &AppHandle<R>,
    #[allow(unused_variables)] api: tauri::plugin::PluginApi<R, ()>,
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "android")]
    {
        let handle = api.register_android_plugin(PLUGIN_IDENTIFIER, "PushPlugin")?;

        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct SetEventHandler {
            handler: Channel,
        }

        let app_handle = app.clone();
        handle.run_mobile_plugin::<()>(
            "setEventHandler",
            SetEventHandler {
                handler: Channel::new(move |event| {
                    if let InvokeResponseBody::Json(payload) = event {
                        if let Ok(token) = serde_json::from_str::<TokenRefreshPayload>(&payload) {
                            let _ = app_handle.emit("push://token-refresh", token);
                        }
                    }
                    Ok(())
                }),
            },
        )?;

        app.manage(Push { handle });
    }

    #[cfg(not(target_os = "android"))]
    {
        app.manage(Push::<R> {
            _marker: std::marker::PhantomData,
        });
    }

    Ok(())
}