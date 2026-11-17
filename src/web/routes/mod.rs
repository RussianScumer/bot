//! JSON API под `/api`. Маршруты добавляют задачи 07–11.
use super::AppState;
use super::error::ApiError;
use crate::service::Refusal;
use axum::{
    Router,
    routing::{delete, get, post, put},
};

pub mod bookings;
pub mod lessons;
pub mod me;
pub mod my;
pub mod people;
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
        .route("/lessons/{id}/swap/check", post(lessons::swap_check))
        .route("/lessons/{id}/swap", post(lessons::swap))
        .route("/lessons/{id}/cancel", post(lessons::cancel))
        .route(
            "/lessons/{id}/materials/start",
            post(lessons::start_materials),
        )
        .route(
            "/lessons/{id}/homework/start",
            post(lessons::start_homework),
        )
        .route("/lessons/{id}/homework/send", post(my::send_homework))
        .route(
            "/lessons/{id}/homework/clear",
            post(lessons::clear_homework),
        )
        .route("/lessons/{id}/homework/submit", post(my::submit_homework))
        .route("/lessons/{id}/homework/finish", post(my::finish_homework))
        .route("/lessons/{id}/homework/works/send", post(my::send_works))
        .route("/students", get(people::students).post(people::add_student))
        .route("/students/{id}", delete(people::remove_student))
        .route("/invites", post(people::create_invite))
        .route("/groups", get(people::groups).post(people::add_group))
        .route("/groups/{id}/members/{student}", put(people::set_member))
        .route("/stream-url", put(people::set_stream_url))
        .fallback(not_found)
}

async fn not_found() -> ApiError {
    Refusal::NotFound(NOT_FOUND).into()
}
