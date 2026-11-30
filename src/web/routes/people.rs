//! Репетитор: ученики, приглашения, группы и ссылки на трансляцию.
use crate::{
    service::{Refusal, people},
    web::{
        AppState,
        auth::Tutor,
        dto::{GroupDto, StudentDto, WhoDto},
        error::ApiError,
        extract::{ApiJson, ApiPath},
    },
};
use axum::{Json, extract::State, http::StatusCode};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

/// Пустое название группы.
pub const NO_GROUP_NAME: &str = "Укажите название группы";

#[derive(Deserialize)]
pub struct AddStudentBody {
    user: String,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Serialize)]
pub struct AddedDto {
    #[serde(flatten)]
    student: StudentDto,
    delivered: bool,
}

/// Тело `POST /api/web-students`: ученик без Telegram.
#[derive(Deserialize)]
pub struct WebStudentBody {
    name: String,
    phone: String,
    #[serde(default)]
    note: Option<String>,
}

/// Ответ создания: поля ученика плюс пароль, который показывается один раз.
#[derive(Serialize)]
pub struct WebStudentDto {
    #[serde(flatten)]
    student: StudentDto,
    password: String,
}

/// Ответ сброса пароля: новый пароль один раз.
#[derive(Serialize)]
pub struct PasswordDto {
    password: String,
}

#[derive(Deserialize)]
pub struct InviteBody {
    name: String,
    #[serde(default)]
    note: Option<String>,
}

#[derive(Serialize)]
pub struct InviteDto {
    link: String,
    expires: NaiveDateTime,
}

#[derive(Deserialize)]
pub struct GroupBody {
    name: String,
}

#[derive(Deserialize)]
pub struct MemberBody {
    member: bool,
}

#[derive(Serialize)]
pub struct MemberDto {
    member: bool,
    delivered: bool,
}

#[derive(Deserialize)]
pub struct StreamBody {
    who: WhoDto,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Serialize)]
pub struct StreamDto {
    url: Option<String>,
}

pub async fn students(
    State(state): State<AppState>,
    _tutor: Tutor,
) -> Result<Json<Vec<StudentDto>>, ApiError> {
    let students = state.db.active_students().await?;
    let mut out = Vec::with_capacity(students.len());
    for student in &students {
        out.push(StudentDto::load(&state.db, student).await?);
    }
    Ok(Json(out))
}

pub async fn add_student(
    State(state): State<AppState>,
    tutor: Tutor,
    ApiJson(body): ApiJson<AddStudentBody>,
) -> Result<Json<AddedDto>, ApiError> {
    let added = people::add_student(
        &state.bot,
        &state.db,
        &body.user,
        body.name.as_deref(),
        &tutor.user.full_name(),
    )
    .await??;
    Ok(Json(AddedDto {
        student: StudentDto::load(&state.db, &added.student).await?,
        delivered: added.delivered,
    }))
}

pub async fn remove_student(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    people::remove_student(&state.db, id).await??;
    Ok(StatusCode::NO_CONTENT)
}

/// Создаёт ученика без Telegram: вход по телефону, пароль в ответе один раз.
pub async fn add_web_student(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiJson(body): ApiJson<WebStudentBody>,
) -> Result<Json<WebStudentDto>, ApiError> {
    let web = people::create_web_student(&state.db, &body.name, &body.phone, body.note.as_deref())
        .await??;
    Ok(Json(WebStudentDto {
        student: StudentDto::load(&state.db, &web.student).await?,
        password: web.password,
    }))
}

/// Новый пароль входа ученика без Telegram; id — `students.id`, как у удаления.
pub async fn reset_password(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<PasswordDto>, ApiError> {
    let password = people::reset_password(&state.db, id).await??;
    Ok(Json(PasswordDto { password }))
}

pub async fn create_invite(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiJson(body): ApiJson<InviteBody>,
) -> Result<Json<InviteDto>, ApiError> {
    let invite = people::create_invite(
        &state.bot,
        &state.config,
        &state.db,
        &body.name,
        body.note.as_deref(),
    )
    .await??;
    Ok(Json(InviteDto {
        link: invite.link,
        expires: invite.expires,
    }))
}

pub async fn groups(
    State(state): State<AppState>,
    _tutor: Tutor,
) -> Result<Json<Vec<GroupDto>>, ApiError> {
    let groups = state.db.groups().await?;
    let mut out = Vec::with_capacity(groups.len());
    for group in &groups {
        out.push(GroupDto::load(&state.db, group).await?);
    }
    Ok(Json(out))
}

pub async fn add_group(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiJson(body): ApiJson<GroupBody>,
) -> Result<Json<GroupDto>, ApiError> {
    if body.name.trim().is_empty() {
        return Err(Refusal::Invalid(NO_GROUP_NAME.to_string()).into());
    }
    let group = state.db.upsert_group(&body.name).await?;
    Ok(Json(GroupDto::load(&state.db, &group).await?))
}

pub async fn set_member(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath((group_id, student_id)): ApiPath<(i64, i64)>,
    ApiJson(body): ApiJson<MemberBody>,
) -> Result<Json<MemberDto>, ApiError> {
    let done = people::set_member(
        &state.bot,
        &state.config,
        &state.db,
        group_id,
        student_id,
        body.member,
    )
    .await??;
    Ok(Json(MemberDto {
        member: done.member,
        delivered: done.delivered,
    }))
}

pub async fn set_stream_url(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiJson(body): ApiJson<StreamBody>,
) -> Result<Json<StreamDto>, ApiError> {
    let url = people::set_stream_url(&state.db, body.who.into(), body.url.as_deref()).await??;
    Ok(Json(StreamDto { url }))
}

#[cfg(test)]
mod tests {
    use super::NO_GROUP_NAME;
    use crate::service::people::{BAD_PHONE, NO_WEB_ACCOUNT, PHONE_TAKEN};
    use crate::{
        models::User,
        web::{
            auth::{NO_AUTH, TUTOR_ONLY},
            testing::{self, BOT_USERNAME, TUTOR_ID, student},
        },
    };
    use axum::http::{Method, StatusCode};
    use chrono::{NaiveDateTime, TimeDelta};
    use serde_json::{Value, json};

    const BAD: &str = "Неверный запрос";

    fn err(text: &str) -> Value {
        json!({ "error": text })
    }

    async fn send(
        app: &testing::TestApp,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        testing::call(&app.router, method, uri, Some(TUTOR_ID), body).await
    }

    #[tokio::test]
    async fn students_add_list_remove() {
        let app = testing::app("people-students").await;
        let db = &app.state.db;
        assert_eq!(
            send(&app, Method::GET, "/api/students", None).await,
            (StatusCode::OK, json!([]))
        );
        db.upsert_user(&User {
            id: 77,
            username: Some("masha".into()),
            name: "Мария".into(),
        })
        .await
        .unwrap();

        let (status, body) = send(
            &app,
            Method::POST,
            "/api/students",
            Some(json!({"user": "@nobody"})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .starts_with("@nobody ещё не писал боту."),
            "{body}"
        );
        assert_eq!(
            send(
                &app,
                Method::POST,
                "/api/students",
                Some(json!({"user": "masha"}))
            )
            .await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                err("Укажите @username или числовой id")
            )
        );

        let (status, body) = send(
            &app,
            Method::POST,
            "/api/students",
            Some(json!({"user": " @masha ", "name": "  Маша "})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let id = body["id"].as_i64().unwrap();
        assert_eq!(
            body,
            json!({"id": id, "user_id": 77, "name": "Маша", "note": null,
                "stream_url": null, "login": null, "price": null, "payment": null,
                "delivered": false})
        );
        let (status, again) = send(
            &app,
            Method::POST,
            "/api/students",
            Some(json!({"user": "77"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(again["id"], id);
        assert_eq!(again["name"], "Мария");
        let (_, list) = send(&app, Method::GET, "/api/students", None).await;
        assert_eq!(
            list,
            json!([{"id": id, "user_id": 77, "name": "Мария", "note": null,
                "stream_url": null, "login": null, "price": null, "payment": null}])
        );

        assert_eq!(
            send(&app, Method::DELETE, &format!("/api/students/{id}"), None).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        let gone = (StatusCode::NOT_FOUND, err("Ученика нет в списке"));
        assert_eq!(
            send(&app, Method::DELETE, &format!("/api/students/{id}"), None).await,
            gone
        );
        assert_eq!(
            send(
                &app,
                Method::DELETE,
                &format!("/api/students/{}", id + 100),
                None
            )
            .await,
            gone
        );
        assert_eq!(
            send(&app, Method::GET, "/api/students", None).await,
            (StatusCode::OK, json!([]))
        );
    }

    #[tokio::test]
    async fn invite_trims_and_needs_name() {
        let app = testing::app("people-invite").await;
        assert_eq!(
            send(
                &app,
                Method::POST,
                "/api/invites",
                Some(json!({"name": "   "}))
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err("Укажите имя ученика"))
        );
        assert_eq!(
            send(
                &app,
                Method::POST,
                "/api/invites",
                Some(json!({"name": "Маша"}))
            )
            .await,
            (StatusCode::INTERNAL_SERVER_ERROR, err("Внутренняя ошибка"))
        );

        let app = testing::app_with_api("people-invite-ok", testing::telegram_stub().await).await;
        let db = &app.state.db;
        let invite = |body: Value| {
            let app = &app;
            async move { send(app, Method::POST, "/api/invites", Some(body)).await }
        };
        let accept = |link: String, user: i64| {
            let db = db.clone();
            async move {
                let token = link.split("?start=").nth(1).unwrap().to_string();
                db.upsert_user(&User {
                    id: user,
                    username: None,
                    name: "x".into(),
                })
                .await
                .unwrap();
                db.accept_invite(&token, user, chrono::Utc::now())
                    .await
                    .unwrap()
                    .unwrap()
            }
        };

        let (status, body) = invite(json!({"name": "  Маша  ", "note": "  9 класс "})).await;
        assert_eq!(status, StatusCode::OK);
        let link = body["link"].as_str().unwrap().to_string();
        assert!(link.starts_with(&format!("https://t.me/{BOT_USERNAME}?start=")));
        let expires =
            NaiveDateTime::parse_from_str(body["expires"].as_str().unwrap(), "%Y-%m-%dT%H:%M:%S")
                .unwrap();
        assert!(expires > app.state.config.now().naive_local() + TimeDelta::days(6));
        let student = accept(link, 77).await;
        assert_eq!(student.name, "Маша");
        assert_eq!(student.note.as_deref(), Some("9 класс"));

        let (status, body) = invite(json!({"name": "Петя", "note": "   "})).await;
        assert_eq!(status, StatusCode::OK);
        let student = accept(body["link"].as_str().unwrap().to_string(), 78).await;
        assert_eq!((student.name.as_str(), student.note), ("Петя", None));

        let (status, _) = invite(json!({"name": "Оля"})).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn groups_and_members() {
        let app = testing::app("people-groups").await;
        let (status, body) = send(
            &app,
            Method::POST,
            "/api/groups",
            Some(json!({"name": " Python "})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let g = body["id"].as_i64().unwrap();
        let empty = json!({"id": g, "name": "Python", "stream_url": null, "member_ids": []});
        assert_eq!(body, empty);
        assert_eq!(
            send(
                &app,
                Method::POST,
                "/api/groups",
                Some(json!({"name": "python"}))
            )
            .await,
            (StatusCode::OK, empty)
        );
        assert_eq!(
            send(
                &app,
                Method::POST,
                "/api/groups",
                Some(json!({"name": "  "}))
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(NO_GROUP_NAME))
        );

        let s = student(&app.state.db, 42, "Иван").await.id;
        let put = |g: i64, s: i64, body: Value| {
            let app = &app;
            async move {
                send(
                    app,
                    Method::PUT,
                    &format!("/api/groups/{g}/members/{s}"),
                    Some(body),
                )
                .await
            }
        };
        assert_eq!(
            put(g, s, json!({"member": true})).await,
            (StatusCode::OK, json!({"member": true, "delivered": false}))
        );
        assert_eq!(
            put(g, s, json!({"member": true})).await,
            (StatusCode::OK, json!({"member": true, "delivered": true}))
        );
        assert_eq!(
            send(&app, Method::GET, "/api/groups", None).await,
            (
                StatusCode::OK,
                json!([{"id": g, "name": "Python", "stream_url": null, "member_ids": [s]}])
            )
        );
        assert_eq!(
            put(g, s, json!({"member": false})).await,
            (StatusCode::OK, json!({"member": false, "delivered": false}))
        );
        assert_eq!(
            put(g + 100, s, json!({"member": true})).await,
            (StatusCode::NOT_FOUND, err("Группы нет в списке"))
        );
        assert_eq!(
            put(g, s + 100, json!({"member": true})).await,
            (StatusCode::NOT_FOUND, err("Ученика нет в списке"))
        );
        assert_eq!(
            put(g, s, json!({})).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            send(
                &app,
                Method::PUT,
                &format!("/api/groups/x/members/{s}"),
                Some(json!({"member": true}))
            )
            .await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
    }

    #[tokio::test]
    async fn stream_url_set_and_clear() {
        let app = testing::app("people-stream").await;
        let s = student(&app.state.db, 42, "Иван").await.id;
        let g = app.state.db.upsert_group("Python").await.unwrap().id;
        let who = json!({"kind": "student", "id": s});
        let put = |body: Value| {
            let app = &app;
            async move { send(app, Method::PUT, "/api/stream-url", Some(body)).await }
        };
        let link = |list: Value| list[0]["stream_url"].clone();

        assert_eq!(
            put(json!({"who": who, "url": " https://zoom.us/j/1 "})).await,
            (StatusCode::OK, json!({"url": "https://zoom.us/j/1"}))
        );
        let (_, list) = send(&app, Method::GET, "/api/students", None).await;
        assert_eq!(link(list), "https://zoom.us/j/1");

        assert_eq!(
            put(json!({"who": who, "url": "zoom.us/j/1"})).await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                err("Это не ссылка. Пришлите ссылку, которая начинается с https://")
            )
        );
        let (_, list) = send(&app, Method::GET, "/api/students", None).await;
        assert_eq!(link(list), "https://zoom.us/j/1");

        assert_eq!(
            put(json!({"who": who, "url": null})).await,
            (StatusCode::OK, json!({"url": null}))
        );
        assert_eq!(
            put(json!({"who": who, "url": "https://zoom.us/j/1"}))
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            put(json!({"who": who})).await,
            (StatusCode::OK, json!({"url": null}))
        );

        let group = json!({"kind": "group", "id": g});
        assert_eq!(
            put(json!({"who": group, "url": "https://meet.example/g"}))
                .await
                .0,
            StatusCode::OK
        );
        let (_, list) = send(&app, Method::GET, "/api/groups", None).await;
        assert_eq!(link(list), "https://meet.example/g");

        assert_eq!(
            put(json!({"who": {"kind": "group", "id": 999}, "url": "https://zoom.us/j/1"})).await,
            (StatusCode::NOT_FOUND, err("Ученик или группа не найдены"))
        );
        assert_eq!(
            put(json!({"who": {"kind": "teacher", "id": 1}})).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
    }

    #[tokio::test]
    async fn people_auth_and_bad_body() {
        let app = testing::app("people-auth").await;
        testing::student(&app.state.db, 42, "Иван").await;
        let routes: [(Method, &str, Option<Value>); 10] = [
            (Method::GET, "/api/students", None),
            (
                Method::POST,
                "/api/students",
                Some(json!({"user": "@masha"})),
            ),
            (Method::DELETE, "/api/students/1", None),
            (Method::POST, "/api/students/1/password", None),
            (
                Method::POST,
                "/api/web-students",
                Some(json!({"name": "Маша", "phone": "+7 999 123-45-67"})),
            ),
            (Method::POST, "/api/invites", Some(json!({"name": "Маша"}))),
            (Method::GET, "/api/groups", None),
            (Method::POST, "/api/groups", Some(json!({"name": "Python"}))),
            (
                Method::PUT,
                "/api/groups/1/members/1",
                Some(json!({"member": true})),
            ),
            (
                Method::PUT,
                "/api/stream-url",
                Some(json!({"who": {"kind": "student", "id": 1}, "url": null})),
            ),
        ];
        for (method, uri, body) in routes {
            assert_eq!(
                testing::call(&app.router, method.clone(), uri, None, body.clone()).await,
                (StatusCode::UNAUTHORIZED, err(NO_AUTH)),
                "{method} {uri}"
            );
            assert_eq!(
                testing::call(&app.router, method.clone(), uri, Some(42), body.clone()).await,
                (StatusCode::FORBIDDEN, err(TUTOR_ONLY)),
                "{method} {uri}"
            );
            if body.is_some() {
                assert_eq!(
                    send(&app, method.clone(), uri, None).await,
                    (StatusCode::BAD_REQUEST, err(BAD)),
                    "{method} {uri}"
                );
            }
        }
        assert_eq!(
            send(&app, Method::DELETE, "/api/students/abc", None).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            send(&app, Method::POST, "/api/students/abc/password", None).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
    }

    #[tokio::test]
    async fn web_students_add_and_list() {
        let app = testing::app("people-web-add").await;
        let (status, body) = send(
            &app,
            Method::POST,
            "/api/web-students",
            Some(json!({"name": "  Маша ", "phone": "+7 (999) 123-45-67", "note": "  9 класс "})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let id = body["id"].as_i64().unwrap();
        let password = body["password"].as_str().unwrap().to_string();
        assert_eq!(password.len(), 10);
        assert_eq!(
            body,
            json!({"id": id, "user_id": -1, "name": "Маша", "note": "9 класс",
                "stream_url": null, "login": "79991234567", "price": null, "payment": null,
                "password": password})
        );
        assert_eq!(
            send(&app, Method::GET, "/api/students", None).await,
            (
                StatusCode::OK,
                json!([{"id": id, "user_id": -1, "name": "Маша", "note": "9 класс",
                    "stream_url": null, "login": "79991234567",
                    "price": null, "payment": null}])
            )
        );
        // Тот же телефон в форме «8» нормализуется в тот же логин.
        assert_eq!(
            send(
                &app,
                Method::POST,
                "/api/web-students",
                Some(json!({"name": "Дубль", "phone": "89991234567"}))
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(PHONE_TAKEN))
        );
        assert_eq!(
            send(
                &app,
                Method::POST,
                "/api/web-students",
                Some(json!({"name": "Маша", "phone": "abc"}))
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(BAD_PHONE))
        );
        assert_eq!(
            send(
                &app,
                Method::POST,
                "/api/web-students",
                Some(json!({"name": "   ", "phone": "+7 999 123-45-67"}))
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err("Укажите имя ученика"))
        );
        // Заметку можно не передавать; следующий синтетический id — -2.
        let (status, body) = send(
            &app,
            Method::POST,
            "/api/web-students",
            Some(json!({"name": "Петя", "phone": "+7 999 000-00-00"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["user_id"], -2);
        assert_eq!(body["note"], Value::Null);
        assert_eq!(body["login"], "79990000000");
    }

    #[tokio::test]
    async fn web_student_password_reset() {
        let app = testing::app("people-web-reset").await;
        let db = &app.state.db;
        let (_, body) = send(
            &app,
            Method::POST,
            "/api/web-students",
            Some(json!({"name": "Маша", "phone": "+7 999 123-45-67"})),
        )
        .await;
        let id = body["id"].as_i64().unwrap();
        let old = body["password"].as_str().unwrap().to_string();

        let (status, body) = send(
            &app,
            Method::POST,
            &format!("/api/students/{id}/password"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let fresh = body["password"].as_str().unwrap().to_string();
        assert_eq!(fresh.len(), 10);
        assert_ne!(fresh, old);
        assert_eq!(body, json!({ "password": fresh }));
        // В базе хеш нового пароля: старый больше не подходит.
        let (_, hash) = db
            .web_account_by_login("79991234567")
            .await
            .unwrap()
            .unwrap();
        assert!(crate::web_account::verify_password(&fresh, &hash));
        assert!(!crate::web_account::verify_password(&old, &hash));

        // Ученик только через Telegram и несуществующий id — 404.
        let telegram = student(db, 42, "Иван").await;
        assert_eq!(
            send(
                &app,
                Method::POST,
                &format!("/api/students/{}/password", telegram.id),
                None
            )
            .await,
            (StatusCode::NOT_FOUND, err(NO_WEB_ACCOUNT))
        );
        assert_eq!(
            send(&app, Method::POST, "/api/students/999/password", None).await,
            (StatusCode::NOT_FOUND, err("Ученика нет в списке"))
        );
        // После удаления сброс недоступен, а логин остаётся занятым навсегда.
        assert_eq!(
            send(&app, Method::DELETE, &format!("/api/students/{id}"), None).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(
            send(
                &app,
                Method::POST,
                &format!("/api/students/{id}/password"),
                None
            )
            .await,
            (StatusCode::NOT_FOUND, err("Ученика нет в списке"))
        );
        assert_eq!(
            send(
                &app,
                Method::POST,
                "/api/web-students",
                Some(json!({"name": "Снова", "phone": "89991234567"}))
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(PHONE_TAKEN))
        );
    }
}
