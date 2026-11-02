//! JSON API под `/api`. Маршруты добавляют задачи 07–11.
use super::AppState;
use super::error::ApiError;
use crate::service::Refusal;
use axum::{
    Router,
    routing::{get, post},
};

pub mod me;
pub mod my;

/// Ответ на неизвестный адрес API.
pub const NOT_FOUND: &str = "Не найдено";

pub fn api() -> Router<AppState> {
    Router::new()
        .route("/me", get(me::me))
        .route("/my", get(my::lessons))
        .route("/lessons/{id}/cant-come", post(my::cant_come))
        .route("/lessons/{id}/materials/send", post(my::send_materials))
        .fallback(not_found)
}

async fn not_found() -> ApiError {
    Refusal::NotFound(NOT_FOUND).into()
}
