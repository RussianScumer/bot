use tauri::{AppHandle, Runtime, State};

use crate::mobile::Push;
use crate::models::{PermissionResponse, TokenResponse};

#[tauri::command]
pub(crate) async fn get_token<R: Runtime>(
    _app: AppHandle<R>,
    push: State<'_, Push<R>>,
) -> Result<TokenResponse, String> {
    push.get_token()
}

#[tauri::command]
pub(crate) async fn request_permission<R: Runtime>(
    _app: AppHandle<R>,
    push: State<'_, Push<R>>,
) -> Result<PermissionResponse, String> {
    push.request_permission()
}