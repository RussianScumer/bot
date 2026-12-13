//! JSON API под `/api`. Маршруты добавляют задачи 07–11.
use super::AppState;
use super::error::ApiError;
use crate::service::Refusal;
use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{delete, get, post, put},
};

pub mod auth;
pub mod bookings;
pub mod devices;
pub mod file_archives;
pub mod files;
pub mod lessons;
pub mod me;
pub mod my;
pub mod parent;
pub mod payment_settings;
pub mod payments;
pub mod people;
pub mod receipts;
pub mod settings;
pub mod slots;
pub mod tests;
pub mod workspaces;

/// Ответ на неизвестный адрес API.
pub const NOT_FOUND: &str = "Не найдено";

/// Предел тела загрузки материалов: настройка в байтах плюс запас на поля multipart.
pub fn lesson_upload_limit(lesson_file_max: usize) -> DefaultBodyLimit {
    DefaultBodyLimit::max(lesson_file_max.saturating_add(1024 * 1024))
}

pub fn api(lesson_file_max: usize) -> Router<AppState> {
    Router::new()
        .route("/auth/logout", post(auth::logout))
        .route("/auth/telegram", post(auth::telegram))
        .route("/auth/telegram/link", post(auth::telegram_link))
        .route("/auth/link", post(auth::link))
        .route("/auth/password", post(auth::password))
        .route("/auth/password/change", post(auth::change_password))
        .route("/auth/info", get(auth::info))
        .route("/workspaces", post(workspaces::create))
        .route("/devices", post(devices::register))
        .route("/devices/{token}", delete(devices::unregister))
        .route("/me", get(me::me))
        .route("/me/timezone", put(me::set_timezone))
        .route("/my", get(my::lessons))
        .route("/my/lessons/{id}", get(my::lesson))
        .route("/my/payments", get(my::payments))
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
        .route("/lessons/{id}/duration", put(lessons::set_duration))
        .route("/lessons/{id}/swap/check", post(lessons::swap_check))
        .route("/lessons/{id}/swap", post(lessons::swap))
        .route("/lessons/{id}/cancel", post(lessons::cancel))
        .route("/lessons/{id}/attendance", post(lessons::set_attendance))
        .route(
            "/lessons/{id}/materials/start",
            post(lessons::start_materials),
        )
        .route(
            "/lessons/{id}/homework/start",
            post(lessons::start_homework),
        )
        .route(
            "/lessons/{id}/homework/board",
            post(lessons::add_board_homework),
        )
        .route(
            "/lessons/{id}/homework/board/submit",
            post(my::submit_board),
        )
        .route("/lessons/{id}/homework/send", post(my::send_homework))
        .route(
            "/lessons/{id}/homework/clear",
            post(lessons::clear_homework),
        )
        .route("/lessons/{id}/homework/submit", post(my::submit_homework))
        .route("/lessons/{id}/homework/finish", post(my::finish_homework))
        .route("/lessons/{id}/homework/works/send", post(my::send_works))
        .route("/lessons/{id}/materials", get(files::list_materials))
        .route(
            "/lessons/{id}/materials/upload",
            post(files::upload_material).layer(lesson_upload_limit(lesson_file_max)),
        )
        .route(
            "/files/{source}/{id}/replace",
            post(files::replace_attachment).layer(lesson_upload_limit(lesson_file_max)),
        )
        .route("/lessons/{id}/materials/text", post(files::text_material))
        .route(
            "/lessons/{id}/materials/finish",
            post(files::finish_materials),
        )
        .route("/lessons/{id}/materials/clear", post(files::clear_materials))
        .route("/lessons/{id}/homework", get(files::list_homework))
        .route(
            "/lessons/{id}/homework/upload",
            post(files::upload_homework).layer(lesson_upload_limit(lesson_file_max)),
        )
        .route("/lessons/{id}/homework/text", post(files::text_homework))
        .route("/lessons/{id}/homework/works", get(files::list_works))
        .route(
            "/lessons/{id}/homework/works/upload",
            post(files::upload_work).layer(lesson_upload_limit(lesson_file_max)),
        )
        .route("/lessons/{id}/homework/works/text", post(files::text_work))
        .route("/lessons/{id}/homework/works/clear", post(files::clear_works))
        .route("/lessons/{id}/homework/due", put(lessons::set_homework_due))
        .route("/lessons/{id}/homework/status", get(lessons::homework_status))
        .route("/homework", get(lessons::homework_overview))
        .route("/works/{id}/comment", post(files::set_work_comment))
        .route("/files/{source}/{id}", get(files::download))
        .route("/lessons/{id}/files/{source}/zip", get(file_archives::archive))
        .route("/students", get(people::students).post(people::add_student))
        .route("/students/{id}", delete(people::remove_student))
        .route("/students/{id}/password", post(people::reset_password))
        .route(
            "/students/{id}/comments",
            get(people::student_comments).post(people::add_comment),
        )
        .route("/students/{id}/price", put(payments::set_price))
        .route(
            "/students/{id}/payment-settings",
            put(payments::set_settings),
        )
        .route("/students/{id}/lesson-minutes", put(people::set_student_lesson_minutes))
        .route(
            "/students/{id}/payments",
            get(payments::list).post(payments::create),
        )
        .route(
            "/students/{id}/consumptions",
            post(payments::adjust),
        )
        .route("/payments/stats", get(payments::stats))
        .route(
            "/payments/{id}",
            put(payments::update).delete(payments::remove),
        )
        .route(
            "/payments/{id}/receipts",
            post(receipts::upload).layer(tests::upload_limit()).get(receipts::list),
        )
        .route("/receipts/{id}/file", get(receipts::download))
        .route("/consumptions/{id}/resolve", post(payments::resolve))
        .route(
            "/payment-settings",
            get(payment_settings::details).put(payment_settings::set_phone),
        )
        .route(
            "/payment-settings/qr",
            post(payment_settings::upload_qr)
                .layer(tests::upload_limit())
                .get(payment_settings::download_qr)
                .delete(payment_settings::remove_qr),
        )
        .route("/settings", get(settings::get).put(settings::save))
        .route("/web-students", post(people::add_web_student))
        .route("/parents", get(people::parents).post(people::add_web_parent))
        .route("/parents/{id}", delete(people::remove_parent))
        .route("/parents/{id}/password", post(people::reset_parent_password))
        .route(
            "/parents/{id}/children/{student}",
            put(people::link_child).delete(people::unlink_child),
        )
        .route("/comments/{id}", delete(people::delete_comment))
        .route("/invites", post(people::create_invite))
        .route("/groups", get(people::groups).post(people::add_group))
        .route("/groups/{id}/members/{student}", put(people::set_member))
        .route("/groups/{id}/lesson-minutes", put(people::set_group_lesson_minutes))
        .route("/stream-url", put(people::set_stream_url))
        .route("/board-url", put(people::set_board_url))
        .route("/tests", get(tests::list).post(tests::create))
        .route(
            "/tests/{id}",
            get(tests::get).put(tests::update).delete(tests::delete),
        )
        .route("/tests/{id}/folder", put(tests::set_folder))
        .route("/test-folders", get(tests::folders).post(tests::create_folder))
        .route("/tests/{id}/assign", post(tests::assign))
        .route("/tests/{id}/results", get(tests::results))
        .route(
            "/assignments/{id}",
            get(tests::assignment).delete(tests::unassign),
        )
        .route("/assignments/{id}/review", post(tests::review))
        .route("/assignments/{id}/submit", post(tests::submit))
        .route("/assignments/{id}/pause", post(tests::pause))
        .route("/assignments/{id}/resume", post(tests::resume))
        .route(
            "/assignments/{id}/upload",
            post(tests::upload).layer(tests::upload_limit()),
        )
        .route("/uploads/{id}", get(tests::download))
        .route("/my/tests", get(tests::my_tests))
        .route("/lessons/{id}/tests", get(tests::lesson_tests))
        .route("/lessons", get(tests::target_lessons))
        .route("/parent/children", get(parent::children))
        .route("/parent/children/{id}/lessons", get(parent::lessons))
        .route("/parent/children/{id}/homework", get(parent::homework))
        .route("/parent/children/{id}/tests", get(parent::tests))
        .route("/parent/children/{id}/comments", get(parent::comments))
        .route("/parent/children/{id}/payments", get(parent::payments))
        .fallback(not_found)
}

async fn not_found() -> ApiError {
    Refusal::NotFound(NOT_FOUND).into()
}
