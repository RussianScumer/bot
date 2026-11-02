//! JSON API под `/api`. Маршруты добавляют задачи 07–11.
use super::AppState;
use super::error::ApiError;
use crate::service::Refusal;
use axum::{
    Router,
    routing::{get, post},
};

pub mod bookings;
pub mod lessons;
pub mod me;
pub mod my;
pub mod slots;

/// Ответ на неизвестный адрес API.
pub const NOT_FOUND: &str = "Не найдено";

pub fn api() -> Router<AppState> {
    Router::new()
        .route("/me", get(me::me))
        .route("/my", get(my::lessons))
        .route("/lessons/{id}/cant-come", post(my::cant_come))
        .route("/lessons/{id}/materials/send", post(my::send_materials))
        .route("/week", get(lessons::week))
        .route("/lessons/{id}", get(lessons::lesson))
        .route("/slots", get(slots::free))
        .route("/lessons/{id}/move/slots", get(slots::move_free))
        .route("/bookings/check", post(bookings::check))
        .route("/bookings", post(bookings::create))
        .route("/lessons/{id}/move/check", post(lessons::move_check))
        .route("/lessons/{id}/move", post(lessons::move_lesson))
        .route("/lessons/{id}/cancel", post(lessons::cancel))
        .fallback(not_found)
}

async fn not_found() -> ApiError {
    Refusal::NotFound(NOT_FOUND).into()
}
