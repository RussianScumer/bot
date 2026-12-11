//! Репетитор: ученики, приглашения, группы и ссылки на трансляцию.
use crate::{
    config::Config,
    db::Db,
    models::{Parent, StudentComment},
    service::{Refusal, people},
    web::{
        AppState,
        auth::Tutor,
        dto::{local, GroupDto, StudentDto, WhoDto},
        error::ApiError,
        extract::{ApiJson, ApiPath, BAD_REQUEST, double_option},
    },
};
use axum::{Json, extract::State, http::StatusCode};
use chrono::NaiveDateTime;
use chrono_tz::Tz;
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

/// Тело `PUT /api/students/{id}/lesson-minutes` и `PUT /api/groups/{id}/lesson-minutes`;
/// `null` возвращает глобальную длительность. Поле обязательно: внешний `Option`
/// отличает «поля нет» (400) от `null`.
#[derive(Deserialize)]
pub struct LessonMinutesBody {
    #[serde(default, deserialize_with = "double_option")]
    lesson_minutes: Option<Option<i64>>,
}

#[derive(Serialize)]
pub struct LessonMinutesDto {
    lesson_minutes: Option<i64>,
}

/// Ребёнок родителя в списках: только id и имя.
#[derive(Serialize)]
pub struct ChildDto {
    pub id: i64,
    pub name: String,
}

/// Родитель для списка репетитора: логин входа по паролю и привязанные дети.
#[derive(Serialize)]
pub struct ParentDto {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    /// Логин входа по паролю; `null` — родитель только через Telegram.
    pub login: Option<String>,
    pub children: Vec<ChildDto>,
}

impl ParentDto {
    pub async fn load(db: &Db, parent: &Parent) -> anyhow::Result<Self> {
        let children = db.children_of_parent(parent.id).await?;
        Ok(ParentDto {
            id: parent.id,
            user_id: parent.user_id,
            name: parent.name.clone(),
            login: db.login_for_tutor(parent.user_id).await?,
            children: children
                .iter()
                .map(|s| ChildDto { id: s.id, name: s.name.clone() })
                .collect(),
        })
    }
}

/// Ответ создания родителя: поля плюс пароль, который показывается один раз.
#[derive(Serialize)]
pub struct WebParentDto {
    #[serde(flatten)]
    parent: ParentDto,
    password: String,
}

#[derive(Serialize)]
pub struct Parents {
    parents: Vec<ParentDto>,
}

/// Заметка репетитора об ученике; время — в местном поясе репетитора.
#[derive(Serialize)]
pub struct CommentDto {
    pub id: i64,
    pub text: String,
    pub created_at: NaiveDateTime,
}

impl CommentDto {
    pub fn new(config: &Config, comment: &StudentComment) -> Self {
        Self::new_in(config.behavior().timezone, comment)
    }

    /// `created_at` in the viewer's zone.
    pub fn new_in(tz: Tz, comment: &StudentComment) -> Self {
        CommentDto {
            id: comment.id,
            text: comment.text.clone(),
            created_at: local(tz, comment.created_at),
        }
    }
}

#[derive(Serialize)]
pub struct Comments {
    comments: Vec<CommentDto>,
}

/// Тело `POST /api/parents`: родитель без Telegram.
#[derive(Deserialize)]
pub struct WebParentBody {
    name: String,
    phone: String,
}

#[derive(Deserialize)]
pub struct CommentBody {
    text: String,
}

pub async fn students(tutor: Tutor) -> Result<Json<Vec<StudentDto>>, ApiError> {
    let students = tutor.db.active_students().await?;
    let mut out = Vec::with_capacity(students.len());
    for student in &students {
        out.push(StudentDto::load(&tutor.db, student).await?);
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
        &tutor.db,
        &body.user,
        body.name.as_deref(),
        &tutor.user.full_name(),
    )
    .await??;
    Ok(Json(AddedDto {
        student: StudentDto::load(&tutor.db, &added.student).await?,
        delivered: added.delivered,
    }))
}

pub async fn remove_student(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    people::remove_student(&tutor.db, id).await??;
    Ok(StatusCode::NO_CONTENT)
}

/// Создаёт ученика без Telegram: вход по телефону, пароль в ответе один раз.
pub async fn add_web_student(
    tutor: Tutor,
    ApiJson(body): ApiJson<WebStudentBody>,
) -> Result<Json<WebStudentDto>, ApiError> {
    let web = people::create_web_student(&tutor.db, &body.name, &body.phone, body.note.as_deref())
        .await??;
    Ok(Json(WebStudentDto {
        student: StudentDto::load(&tutor.db, &web.student).await?,
        password: web.password,
    }))
}

/// Новый пароль входа ученика без Telegram; id — `students.id`, как у удаления.
pub async fn reset_password(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<PasswordDto>, ApiError> {
    let password = people::reset_password(&tutor.db, id).await??;
    Ok(Json(PasswordDto { password }))
}

pub async fn parents(tutor: Tutor) -> Result<Json<Parents>, ApiError> {
    let parents = tutor.db.active_parents().await?;
    let mut out = Vec::with_capacity(parents.len());
    for parent in &parents {
        out.push(ParentDto::load(&tutor.db, parent).await?);
    }
    Ok(Json(Parents { parents: out }))
}

/// Создаёт родителя без Telegram: вход по телефону, пароль в ответе один раз.
pub async fn add_web_parent(
    tutor: Tutor,
    ApiJson(body): ApiJson<WebParentBody>,
) -> Result<(StatusCode, Json<WebParentDto>), ApiError> {
    let web = people::create_web_parent(&tutor.db, &body.name, &body.phone).await??;
    Ok((
        StatusCode::CREATED,
        Json(WebParentDto {
            parent: ParentDto::load(&tutor.db, &web.parent).await?,
            password: web.password,
        }),
    ))
}

pub async fn remove_parent(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    people::remove_parent(&tutor.db, id).await??;
    Ok(StatusCode::NO_CONTENT)
}

/// Новый пароль входа родителя без Telegram; id — `parents.id`, как у удаления.
pub async fn reset_parent_password(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<PasswordDto>, ApiError> {
    let password = people::reset_parent_password(&tutor.db, id).await??;
    Ok(Json(PasswordDto { password }))
}

pub async fn link_child(
    tutor: Tutor,
    ApiPath((parent_id, student_id)): ApiPath<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    people::set_child(&tutor.db, parent_id, student_id, true).await??;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn unlink_child(
    tutor: Tutor,
    ApiPath((parent_id, student_id)): ApiPath<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    people::set_child(&tutor.db, parent_id, student_id, false).await??;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn add_comment(
    State(state): State<AppState>,
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<CommentBody>,
) -> Result<(StatusCode, Json<CommentDto>), ApiError> {
    let comment =
        people::add_comment(&state.bot, &tutor.config, &tutor.db, id, &body.text).await??;
    Ok((StatusCode::CREATED, Json(CommentDto::new(&tutor.config, &comment))))
}

pub async fn student_comments(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Comments>, ApiError> {
    let Some(_student) = tutor.db.student_by_id(id).await?.filter(|s| s.active) else {
        return Err(Refusal::NotFound(people::STUDENT_GONE).into());
    };
    let comments = tutor.db.student_comments(id).await?;
    Ok(Json(Comments {
        comments: comments.iter().map(|c| CommentDto::new(&tutor.config, c)).collect(),
    }))
}

pub async fn delete_comment(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    if !tutor.db.delete_student_comment(id).await? {
        return Err(Refusal::NotFound("Комментарий не найден").into());
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn create_invite(
    State(state): State<AppState>,
    tutor: Tutor,
    ApiJson(body): ApiJson<InviteBody>,
) -> Result<Json<InviteDto>, ApiError> {
    let invite = people::create_invite(
        &state.bot,
        &tutor.config,
        &tutor.db,
        &body.name,
        body.note.as_deref(),
    )
    .await??;
    Ok(Json(InviteDto {
        link: invite.link,
        expires: invite.expires,
    }))
}

pub async fn groups(tutor: Tutor) -> Result<Json<Vec<GroupDto>>, ApiError> {
    let groups = tutor.db.groups().await?;
    let mut out = Vec::with_capacity(groups.len());
    for group in &groups {
        out.push(GroupDto::load(&tutor.db, group).await?);
    }
    Ok(Json(out))
}

pub async fn add_group(
    tutor: Tutor,
    ApiJson(body): ApiJson<GroupBody>,
) -> Result<Json<GroupDto>, ApiError> {
    if body.name.trim().is_empty() {
        return Err(Refusal::Invalid(NO_GROUP_NAME.to_string()).into());
    }
    let group = tutor.db.upsert_group(&body.name).await?;
    Ok(Json(GroupDto::load(&tutor.db, &group).await?))
}

pub async fn set_member(
    State(state): State<AppState>,
    tutor: Tutor,
    ApiPath((group_id, student_id)): ApiPath<(i64, i64)>,
    ApiJson(body): ApiJson<MemberBody>,
) -> Result<Json<MemberDto>, ApiError> {
    let done = people::set_member(
        &state.bot,
        &tutor.config,
        &tutor.db,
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
    tutor: Tutor,
    ApiJson(body): ApiJson<StreamBody>,
) -> Result<Json<StreamDto>, ApiError> {
    let url = people::set_stream_url(&tutor.db, body.who.into(), body.url.as_deref()).await??;
    Ok(Json(StreamDto { url }))
}

pub async fn set_board_url(
    tutor: Tutor,
    ApiJson(body): ApiJson<StreamBody>,
) -> Result<Json<StreamDto>, ApiError> {
    let url = people::set_board_url(&tutor.db, body.who.into(), body.url.as_deref()).await??;
    Ok(Json(StreamDto { url }))
}

pub async fn set_student_lesson_minutes(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<LessonMinutesBody>,
) -> Result<Json<LessonMinutesDto>, ApiError> {
    let minutes = body
        .lesson_minutes
        .ok_or_else(|| ApiError::BadRequest(BAD_REQUEST.to_string()))?;
    let minutes = people::set_student_lesson_minutes(&tutor.db, id, minutes).await??;
    Ok(Json(LessonMinutesDto { lesson_minutes: minutes }))
}

pub async fn set_group_lesson_minutes(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<LessonMinutesBody>,
) -> Result<Json<LessonMinutesDto>, ApiError> {
    let minutes = body
        .lesson_minutes
        .ok_or_else(|| ApiError::BadRequest(BAD_REQUEST.to_string()))?;
    let minutes = people::set_group_lesson_minutes(&tutor.db, id, minutes).await??;
    Ok(Json(LessonMinutesDto { lesson_minutes: minutes }))
}

#[cfg(test)]
mod tests {
    use super::NO_GROUP_NAME;
    use crate::service::people::{
        BAD_PHONE, GROUP_GONE, NO_PARENT_WEB_ACCOUNT, NO_WEB_ACCOUNT, PARENT_GONE, PHONE_TAKEN,
        SHARED_PASSWORD, STUDENT_GONE,
    };
    use crate::{
        models::User,
        service::BAD_MINUTES,
        web::{
            auth::{NO_AUTH, TUTOR_ONLY},
            testing::{self, BOT_USERNAME, TUTOR_ID, parent, second_tutor, student},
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

    /// Чужой id отвечает как несуществующий: тот же статус и то же тело.
    async fn same_404(app: &testing::TestApp, method: Method, foreign: &str, absent: &str) {
        let foreign =
            testing::call(&app.router, method.clone(), foreign, Some(TUTOR_ID), None).await;
        let absent = testing::call(&app.router, method, absent, Some(TUTOR_ID), None).await;
        assert_eq!(foreign.0, StatusCode::NOT_FOUND, "{foreign:?}");
        assert_eq!(foreign, absent);
    }

    #[tokio::test]
    async fn shared_student_login_stays_with_its_workspace() {
        let app = testing::app("people-shared-login").await;
        let other = testing::second_tutor(&app).await;
        let web = app
            .state
            .db
            .scoped(TUTOR_ID)
            .create_web_student("Маша", None, "+7 999 123-45-67")
            .await
            .unwrap()
            .unwrap();
        // Тот же человек — ученик второго кабинета, но вход выдан первым.
        app.state
            .db
            .scoped(other)
            .add_student(web.student.user_id, "Маша", None)
            .await
            .unwrap();

        let (status, list) = send(&app, Method::GET, "/api/students", None).await;
        assert_eq!(status, StatusCode::OK);
        let own = list
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["user_id"] == web.student.user_id)
            .unwrap();
        assert_eq!(own["login"], web.login);

        let (status, list) =
            testing::call(&app.router, Method::GET, "/api/students", Some(other), None).await;
        assert_eq!(status, StatusCode::OK);
        let shared = list
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["user_id"] == web.student.user_id)
            .unwrap();
        assert_eq!(shared["login"], Value::Null);
    }

    #[tokio::test]
    async fn two_tutors_people_are_404() {
        let app = testing::app("people-two-tutors").await;
        let other = testing::second_tutor(&app).await;
        let b = app.state.db.scoped(other);
        let boy = student(&b, 77, "Чужой").await;
        let mom = parent(&b, 88, "Чужой родитель").await;

        let (status, list) = send(&app, Method::GET, "/api/students", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(list.as_array().unwrap().iter().all(|s| s["id"] != boy.id), "{list}");
        let (status, list) =
            testing::call(&app.router, Method::GET, "/api/students", Some(other), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(list.as_array().unwrap().iter().any(|s| s["id"] == boy.id), "{list}");

        let (status, list) = send(&app, Method::GET, "/api/parents", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            list["parents"].as_array().unwrap().iter().all(|p| p["id"] != mom.id),
            "{list}"
        );
        let (status, list) =
            testing::call(&app.router, Method::GET, "/api/parents", Some(other), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            list["parents"].as_array().unwrap().iter().any(|p| p["id"] == mom.id),
            "{list}"
        );

        same_404(
            &app,
            Method::GET,
            &format!("/api/students/{}/comments", boy.id),
            "/api/students/999999/comments",
        )
        .await;
        same_404(
            &app,
            Method::DELETE,
            &format!("/api/students/{}", boy.id),
            "/api/students/999999",
        )
        .await;
        same_404(
            &app,
            Method::DELETE,
            &format!("/api/parents/{}", mom.id),
            "/api/parents/999999",
        )
        .await;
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
                "stream_url": null, "board_url": null, "login": null, "price": null,
                "lesson_minutes": null, "payment": null, "delivered": false})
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
                "stream_url": null, "board_url": null, "login": null, "price": null,
                "lesson_minutes": null, "payment": null}])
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
                    .value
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
        let empty = json!({"id": g, "name": "Python", "lesson_minutes": null,
            "stream_url": null, "board_url": null, "member_ids": []});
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
                json!([{"id": g, "name": "Python", "lesson_minutes": null,
                    "stream_url": null, "board_url": null, "member_ids": [s]}])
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
    async fn board_url_set_and_clear() {
        let app = testing::app("people-board").await;
        let s = student(&app.state.db, 42, "Иван").await.id;
        let who = json!({"kind": "student", "id": s});
        let put = |body: Value| {
            let app = &app;
            async move { send(app, Method::PUT, "/api/board-url", Some(body)).await }
        };
        let link = |list: Value| list[0]["board_url"].clone();

        assert_eq!(
            put(json!({"who": who, "url": " https://board.example/x "})).await,
            (StatusCode::OK, json!({"url": "https://board.example/x"}))
        );
        let (_, list) = send(&app, Method::GET, "/api/students", None).await;
        assert_eq!(link(list), "https://board.example/x");

        assert_eq!(
            put(json!({"who": who, "url": "board.example/x"})).await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                err("Это не ссылка. Пришлите ссылку, которая начинается с https://")
            )
        );
        let (_, list) = send(&app, Method::GET, "/api/students", None).await;
        assert_eq!(link(list), "https://board.example/x");

        assert_eq!(
            put(json!({"who": who, "url": null})).await,
            (StatusCode::OK, json!({"url": null}))
        );
    }

    #[tokio::test]
    async fn lesson_minutes_set_and_clear() {
        let app = testing::app("people-minutes").await;
        let ivan = student(&app.state.db, 42, "Иван").await;
        let group = app.state.db.upsert_group("Python").await.unwrap();
        let student_uri = format!("/api/students/{}/lesson-minutes", ivan.id);
        let group_uri = format!("/api/groups/{}/lesson-minutes", group.id);

        assert_eq!(
            send(&app, Method::PUT, &student_uri, Some(json!({"lesson_minutes": 90}))).await,
            (StatusCode::OK, json!({"lesson_minutes": 90}))
        );
        // Длительность видна в списке учеников.
        let (_, list) = send(&app, Method::GET, "/api/students", None).await;
        assert_eq!(list[0]["lesson_minutes"], 90);
        assert_eq!(
            send(&app, Method::PUT, &student_uri, Some(json!({"lesson_minutes": null}))).await,
            (StatusCode::OK, json!({"lesson_minutes": null}))
        );
        // Группа: установка, видимость в списке, очистка.
        assert_eq!(
            send(&app, Method::PUT, &group_uri, Some(json!({"lesson_minutes": 45}))).await,
            (StatusCode::OK, json!({"lesson_minutes": 45}))
        );
        let (_, list) = send(&app, Method::GET, "/api/groups", None).await;
        assert_eq!(list[0]["lesson_minutes"], 45);
        assert_eq!(
            send(&app, Method::PUT, &group_uri, Some(json!({"lesson_minutes": null}))).await,
            (StatusCode::OK, json!({"lesson_minutes": null}))
        );
        // Ноль и отрицательные — 422 с текстом BAD_MINUTES, у обоих маршрутов.
        for minutes in [0, -5] {
            assert_eq!(
                send(&app, Method::PUT, &student_uri,
                    Some(json!({"lesson_minutes": minutes}))).await,
                (StatusCode::UNPROCESSABLE_ENTITY, err(BAD_MINUTES))
            );
            assert_eq!(
                send(&app, Method::PUT, &group_uri,
                    Some(json!({"lesson_minutes": minutes}))).await,
                (StatusCode::UNPROCESSABLE_ENTITY, err(BAD_MINUTES))
            );
        }
        // Несуществующие ученик и группа — 404 со своими текстами.
        assert_eq!(
            send(&app, Method::PUT, "/api/students/999/lesson-minutes",
                Some(json!({"lesson_minutes": 90}))).await,
            (StatusCode::NOT_FOUND, err(STUDENT_GONE))
        );
        assert_eq!(
            send(&app, Method::PUT, "/api/groups/999/lesson-minutes",
                Some(json!({"lesson_minutes": 45}))).await,
            (StatusCode::NOT_FOUND, err(GROUP_GONE))
        );
        // Битое тело: нет поля, строка, дробное — 400 у обоих маршрутов.
        for body in [json!({}), json!({"lesson_minutes": "x"}), json!({"lesson_minutes": 1.5})] {
            assert_eq!(
                send(&app, Method::PUT, &student_uri, Some(body.clone())).await,
                (StatusCode::BAD_REQUEST, err(BAD))
            );
            assert_eq!(
                send(&app, Method::PUT, &group_uri, Some(body)).await,
                (StatusCode::BAD_REQUEST, err(BAD))
            );
        }
        // Битый id в пути.
        assert_eq!(
            send(&app, Method::PUT, "/api/students/abc/lesson-minutes",
                Some(json!({"lesson_minutes": 90}))).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            send(&app, Method::PUT, "/api/groups/abc/lesson-minutes",
                Some(json!({"lesson_minutes": 45}))).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
    }

    #[tokio::test]
    async fn people_auth_and_bad_body() {
        let app = testing::app("people-auth").await;
        testing::student(&app.state.db, 42, "Иван").await;
        let routes: [(Method, &str, Option<Value>); 12] = [
            (Method::GET, "/api/students", None),
            (
                Method::POST,
                "/api/students",
                Some(json!({"user": "@masha"})),
            ),
            (Method::DELETE, "/api/students/1", None),
            (Method::POST, "/api/students/1/password", None),
            (
                Method::PUT,
                "/api/students/1/lesson-minutes",
                Some(json!({"lesson_minutes": 90})),
            ),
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
                "/api/groups/1/lesson-minutes",
                Some(json!({"lesson_minutes": 45})),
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
                "stream_url": null, "board_url": null, "login": "79991234567",
                "price": null, "lesson_minutes": null, "payment": null, "password": password})
        );
        assert_eq!(
            send(&app, Method::GET, "/api/students", None).await,
            (
                StatusCode::OK,
                json!([{"id": id, "user_id": -1, "name": "Маша", "note": "9 класс",
                    "stream_url": null, "board_url": null, "login": "79991234567",
                    "price": null, "lesson_minutes": null, "payment": null}])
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
        let (_, hash, _) = db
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

    #[tokio::test]
    async fn password_reset_stays_in_issuing_workspace() {
        let app = testing::app("people-issuing-password").await;
        let other = second_tutor(&app).await;
        let db = &app.state.db;
        let refused = (StatusCode::CONFLICT, err(SHARED_PASSWORD));

        // Web-ученик A состоит и во втором кабинете, там выбран кабинет B.
        let (_, body) = send(
            &app,
            Method::POST,
            "/api/web-students",
            Some(json!({"name": "Маша", "phone": "+7 999 123-45-67"})),
        )
        .await;
        let id = body["id"].as_i64().unwrap();
        let user_id = body["user_id"].as_i64().unwrap();
        let old = body["password"].as_str().unwrap().to_string();
        db.scoped(other)
            .add_student(user_id, "Маша", None)
            .await
            .unwrap();
        db.set_active_tutor(user_id, other).await.unwrap();

        // A сбрасывает свой пароль: успех, владелец входа не меняется.
        let (status, body) = send(
            &app,
            Method::POST,
            &format!("/api/students/{id}/password"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let new = body["password"].as_str().unwrap().to_string();
        assert_ne!(new, old);
        let (_, hash, pin) = db
            .web_account_by_login("79991234567")
            .await
            .unwrap()
            .unwrap();
        assert!(crate::web_account::verify_password(&new, &hash));
        assert!(!crate::web_account::verify_password(&old, &hash));
        assert_eq!(pin, Some(TUTOR_ID));

        // B не может заменить пароль A: отказ, хеш и владелец на месте.
        let b_student = db
            .scoped(other)
            .student_by_user_id(user_id)
            .await
            .unwrap()
            .unwrap();
        let before = db.web_password_hash(user_id).await.unwrap().unwrap();
        assert_eq!(
            testing::call(
                &app.router,
                Method::POST,
                &format!("/api/students/{}/password", b_student.id),
                Some(other),
                None
            )
            .await,
            refused
        );
        assert_eq!(
            db.web_password_hash(user_id).await.unwrap(),
            Some(before)
        );
        let (_, _, pin) = db
            .web_account_by_login("79991234567")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pin, Some(TUTOR_ID));

        // Родитель, выданный A, так же не переписывается из B.
        let (_, body) = send(
            &app,
            Method::POST,
            "/api/parents",
            Some(json!({"name": "Ольга", "phone": "+7 999 765-43-21"})),
        )
        .await;
        let pid = body["id"].as_i64().unwrap();
        let parent_user = body["user_id"].as_i64().unwrap();
        db.exec_test_sql(&format!(
            "INSERT INTO parents (user_id, name, active, created_at, owner_id)
             VALUES ({parent_user}, 'Ольга', 1, '2026-12-01T00:00:00Z', {other})"
        ))
        .await
        .unwrap();
        let b_pid = db
            .scoped(other)
            .parent_by_user_id(parent_user)
            .await
            .unwrap()
            .unwrap()
            .id;
        let (status, body) = send(
            &app,
            Method::POST,
            &format!("/api/parents/{pid}/password"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_ne!(body["password"].as_str().unwrap(), old);
        assert_eq!(
            testing::call(
                &app.router,
                Method::POST,
                &format!("/api/parents/{b_pid}/password"),
                Some(other),
                None
            )
            .await,
            refused
        );
    }

    #[tokio::test]
    async fn parents_crud() {
        let app = testing::app("people-parents").await;
        assert_eq!(
            send(&app, Method::GET, "/api/parents", None).await,
            (StatusCode::OK, json!({"parents": []}))
        );

        let (status, body) = send(
            &app,
            Method::POST,
            "/api/parents",
            Some(json!({"name": "  Ольга ", "phone": "+7 (999) 123-45-67"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = body["id"].as_i64().unwrap();
        let password = body["password"].as_str().unwrap().to_string();
        assert_eq!(password.len(), 10);
        assert_eq!(
            body,
            json!({"id": id, "user_id": -1, "name": "Ольга", "login": "79991234567",
                "children": [], "password": password})
        );
        let olga = json!({"id": id, "user_id": -1, "name": "Ольга",
            "login": "79991234567", "children": []});
        assert_eq!(
            send(&app, Method::GET, "/api/parents", None).await,
            (StatusCode::OK, json!({"parents": [olga]}))
        );

        // Тот же телефон в форме «8» нормализуется в тот же логин.
        assert_eq!(
            send(
                &app,
                Method::POST,
                "/api/parents",
                Some(json!({"name": "Дубль", "phone": "89991234567"}))
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(PHONE_TAKEN))
        );
        assert_eq!(
            send(
                &app,
                Method::POST,
                "/api/parents",
                Some(json!({"name": "Ольга", "phone": "abc"}))
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(BAD_PHONE))
        );
        assert_eq!(
            send(
                &app,
                Method::POST,
                "/api/parents",
                Some(json!({"name": "   ", "phone": "+7 999 123-45-67"}))
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err("Укажите имя родителя"))
        );

        // Родитель через приглашение: без логина, в списке по имени после Ольги.
        let petr = parent(&app.state.db, 55, "Пётр").await;
        let petr_dto = json!({"id": petr.id, "user_id": 55, "name": "Пётр",
            "login": null, "children": []});
        assert_eq!(
            send(&app, Method::GET, "/api/parents", None).await,
            (StatusCode::OK, json!({"parents": [olga, petr_dto]}))
        );

        assert_eq!(
            send(&app, Method::DELETE, &format!("/api/parents/{id}"), None).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        let gone = (StatusCode::NOT_FOUND, err(PARENT_GONE));
        assert_eq!(
            send(&app, Method::DELETE, &format!("/api/parents/{id}"), None).await,
            gone
        );
        assert_eq!(
            send(
                &app,
                Method::DELETE,
                &format!("/api/parents/{}", id + 100),
                None
            )
            .await,
            gone
        );
        assert_eq!(
            send(&app, Method::GET, "/api/parents", None).await,
            (StatusCode::OK, json!({"parents": [petr_dto]}))
        );
    }

    #[tokio::test]
    async fn parent_children_links() {
        let app = testing::app("people-parent-links").await;
        let db = &app.state.db;
        let (_, body) = send(
            &app,
            Method::POST,
            "/api/parents",
            Some(json!({"name": "Ольга", "phone": "+7 999 123-45-67"})),
        )
        .await;
        let pid = body["id"].as_i64().unwrap();
        let masha = student(db, 42, "Маша").await;
        let ivan = student(db, 43, "Иван").await;
        let link = |method: Method, pid: i64, sid: i64| {
            let app = &app;
            async move {
                send(app, method, &format!("/api/parents/{pid}/children/{sid}"), None).await
            }
        };
        let children = || {
            let app = &app;
            async move {
                send(app, Method::GET, "/api/parents", None).await.1["parents"][0]["children"]
                    .clone()
            }
        };

        let no_content = (StatusCode::NO_CONTENT, Value::Null);
        assert_eq!(link(Method::PUT, pid, masha.id).await, no_content);
        assert_eq!(link(Method::PUT, pid, masha.id).await, no_content);
        assert_eq!(
            children().await,
            json!([{"id": masha.id, "name": "Маша"}])
        );
        assert_eq!(link(Method::PUT, pid, ivan.id).await, no_content);
        assert_eq!(
            children().await,
            json!([{"id": ivan.id, "name": "Иван"}, {"id": masha.id, "name": "Маша"}])
        );
        assert_eq!(link(Method::DELETE, pid, masha.id).await, no_content);
        assert_eq!(link(Method::DELETE, pid, masha.id).await, no_content);
        assert_eq!(children().await, json!([{"id": ivan.id, "name": "Иван"}]));

        // У ученика может быть несколько родителей.
        let (_, body) = send(
            &app,
            Method::POST,
            "/api/parents",
            Some(json!({"name": "Пётр", "phone": "+7 999 000-00-00"})),
        )
        .await;
        let pid2 = body["id"].as_i64().unwrap();
        assert_eq!(link(Method::PUT, pid2, ivan.id).await, no_content);

        assert_eq!(
            link(Method::PUT, pid + 100, ivan.id).await,
            (StatusCode::NOT_FOUND, err(PARENT_GONE))
        );
        assert_eq!(
            link(Method::PUT, pid, ivan.id + 100).await,
            (StatusCode::NOT_FOUND, err(STUDENT_GONE))
        );
        // Неактивный ученик: проверка активности в обоих направлениях.
        db.deactivate_student(43).await.unwrap();
        let gone_student = (StatusCode::NOT_FOUND, err(STUDENT_GONE));
        assert_eq!(link(Method::PUT, pid, ivan.id).await, gone_student);
        assert_eq!(link(Method::DELETE, pid, ivan.id).await, gone_student);

        assert_eq!(
            send(&app, Method::DELETE, &format!("/api/parents/{pid}"), None).await,
            no_content
        );
        let gone_parent = (StatusCode::NOT_FOUND, err(PARENT_GONE));
        assert_eq!(link(Method::PUT, pid, ivan.id).await, gone_parent);
        assert_eq!(link(Method::DELETE, pid, ivan.id).await, gone_parent);
    }

    #[tokio::test]
    async fn parent_password_reset() {
        let app = testing::app("people-parent-password").await;
        let db = &app.state.db;
        let (_, body) = send(
            &app,
            Method::POST,
            "/api/parents",
            Some(json!({"name": "Ольга", "phone": "+7 999 123-45-67"})),
        )
        .await;
        let id = body["id"].as_i64().unwrap();
        let old = body["password"].as_str().unwrap().to_string();

        let (status, body) = send(
            &app,
            Method::POST,
            &format!("/api/parents/{id}/password"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let fresh = body["password"].as_str().unwrap().to_string();
        assert_eq!(fresh.len(), 10);
        assert_ne!(fresh, old);
        assert_eq!(body, json!({ "password": fresh }));
        // В базе хеш нового пароля: старый больше не подходит.
        let (_, hash, _) = db
            .web_account_by_login("79991234567")
            .await
            .unwrap()
            .unwrap();
        assert!(crate::web_account::verify_password(&fresh, &hash));
        assert!(!crate::web_account::verify_password(&old, &hash));

        // Родитель только через Telegram и несуществующий id — 404.
        let telegram = parent(db, 55, "Пётр").await;
        assert_eq!(
            send(
                &app,
                Method::POST,
                &format!("/api/parents/{}/password", telegram.id),
                None
            )
            .await,
            (StatusCode::NOT_FOUND, err(NO_PARENT_WEB_ACCOUNT))
        );
        assert_eq!(
            send(&app, Method::POST, "/api/parents/999/password", None).await,
            (StatusCode::NOT_FOUND, err(PARENT_GONE))
        );
        // После удаления сброс недоступен, а логин остаётся занятым навсегда.
        assert_eq!(
            send(&app, Method::DELETE, &format!("/api/parents/{id}"), None).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(
            send(
                &app,
                Method::POST,
                &format!("/api/parents/{id}/password"),
                None
            )
            .await,
            (StatusCode::NOT_FOUND, err(PARENT_GONE))
        );
        assert_eq!(
            send(
                &app,
                Method::POST,
                "/api/parents",
                Some(json!({"name": "Снова", "phone": "89991234567"}))
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(PHONE_TAKEN))
        );
    }

    #[tokio::test]
    async fn student_comments_flow() {
        let app = testing::app("people-comments").await;
        let db = &app.state.db;
        let sid = student(db, 42, "Иван").await.id;
        let uri = format!("/api/students/{sid}/comments");

        let (status, body) = send(
            &app,
            Method::POST,
            &uri,
            Some(json!({"text": "  Хорошо работает  "})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["text"], "Хорошо работает");
        let created =
            NaiveDateTime::parse_from_str(body["created_at"].as_str().unwrap(), "%Y-%m-%dT%H:%M:%S")
                .unwrap();
        assert!((created - app.state.config.now().naive_local()).num_seconds().abs() <= 5);
        let first_id = body["id"].as_i64().unwrap();

        assert_eq!(
            send(&app, Method::POST, &uri, Some(json!({"text": "   "}))).await,
            (StatusCode::UNPROCESSABLE_ENTITY, err("Укажите текст комментария"))
        );
        assert_eq!(
            send(&app, Method::POST, &uri, Some(json!({}))).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            send(
                &app,
                Method::POST,
                "/api/students/999/comments",
                Some(json!({"text": "заметка"}))
            )
            .await,
            (StatusCode::NOT_FOUND, err(STUDENT_GONE))
        );

        assert_eq!(
            send(&app, Method::GET, &uri, None).await,
            (StatusCode::OK, json!({"comments": [body]}))
        );
        let (status, second) =
            send(&app, Method::POST, &uri, Some(json!({"text": "Вторая"}))).await;
        assert_eq!(status, StatusCode::CREATED);
        // Новые сверху.
        assert_eq!(
            send(&app, Method::GET, &uri, None).await,
            (StatusCode::OK, json!({"comments": [second, body]}))
        );

        assert_eq!(
            send(&app, Method::DELETE, &format!("/api/comments/{first_id}"), None).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        let gone = (StatusCode::NOT_FOUND, err("Комментарий не найден"));
        assert_eq!(
            send(&app, Method::DELETE, &format!("/api/comments/{first_id}"), None).await,
            gone
        );
        assert_eq!(
            send(&app, Method::DELETE, "/api/comments/999", None).await,
            gone
        );
        assert_eq!(
            send(&app, Method::GET, &uri, None).await,
            (StatusCode::OK, json!({"comments": [second]}))
        );

        assert_eq!(
            send(&app, Method::GET, "/api/students/999/comments", None).await,
            (StatusCode::NOT_FOUND, err(STUDENT_GONE))
        );
        db.deactivate_student(42).await.unwrap();
        assert_eq!(
            send(&app, Method::GET, &uri, None).await,
            (StatusCode::NOT_FOUND, err(STUDENT_GONE))
        );
        assert_eq!(
            send(&app, Method::POST, &uri, Some(json!({"text": "заметка"}))).await,
            (StatusCode::NOT_FOUND, err(STUDENT_GONE))
        );
    }

    #[tokio::test]
    async fn parents_auth_and_bad_body() {
        let app = testing::app("people-parents-auth").await;
        testing::student(&app.state.db, 42, "Иван").await;
        testing::parent(&app.state.db, 55, "Ольга").await;
        let routes: [(Method, &str, Option<Value>); 9] = [
            (Method::GET, "/api/parents", None),
            (
                Method::POST,
                "/api/parents",
                Some(json!({"name": "Ольга", "phone": "+7 999 123-45-67"})),
            ),
            (Method::DELETE, "/api/parents/1", None),
            (Method::POST, "/api/parents/1/password", None),
            (Method::PUT, "/api/parents/1/children/1", None),
            (Method::DELETE, "/api/parents/1/children/1", None),
            (Method::GET, "/api/students/1/comments", None),
            (
                Method::POST,
                "/api/students/1/comments",
                Some(json!({"text": "заметка"})),
            ),
            (Method::DELETE, "/api/comments/1", None),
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
            assert_eq!(
                testing::call(&app.router, method.clone(), uri, Some(55), body.clone()).await,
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
        for (method, uri, body) in [
            (Method::DELETE, "/api/parents/abc", None),
            (Method::PUT, "/api/parents/1/children/abc", None),
            (Method::DELETE, "/api/comments/abc", None),
            (
                Method::POST,
                "/api/students/abc/comments",
                Some(json!({"text": "заметка"})),
            ),
        ] {
            assert_eq!(
                send(&app, method, uri, body).await,
                (StatusCode::BAD_REQUEST, err(BAD)),
                "{uri}"
            );
        }
    }
}
