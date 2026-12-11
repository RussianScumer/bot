//! `GET /api/me`: кто вызывает и настройки расписания.
use crate::{
    bot::role::Role,
    config::Config,
    db::ViewerId,
    web::{
        AppState,
        auth::{Caller, STRANGER, Viewer},
        dto::{ViewerTz, local},
        error::ApiError,
        extract::ApiJson,
    },
};
use axum::{Json, extract::State};
use chrono::{NaiveDate, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub struct Me {
    role: &'static str,
    name: String,
    /// Telegram id или синтетический отрицательный id web-аккаунта.
    id: i64,
    /// Логин входа по паролю; null — вход только через Telegram.
    login: Option<String>,
    tz: &'static str,
    /// Whether the viewer's own stored zone is in effect.
    tz_set: bool,
    work_start: String,
    work_end: String,
    step_minutes: u64,
    lesson_minutes: u64,
    today: NaiveDate,
    /// `true` только в ответе `role = "unregistered"`: роль свободна и
    /// регистрация открыта. У остальных ролей поля нет.
    #[serde(skip_serializing_if = "Option::is_none")]
    can_register: Option<bool>,
}

/// `GET /api/me`: роль и настройки расписания вызывающего. Кабинет не нужен
/// только подтверждённой подписи Telegram при открытой регистрации — так
/// Mini App узнаёт, что можно завести кабинет (слайс 9).
pub async fn me(
    State(state): State<AppState>,
    viewer: Viewer,
) -> Result<Json<Me>, ApiError> {
    let Viewer { user, tutor, config, db, role, signed_init_data } = viewer;
    let behavior = config.behavior();
    if tutor.is_none() {
        // Регистрацию предлагаем только личности, доказанной подписью Telegram:
        // регистрация на сайте вне области работ.
        if signed_init_data && state.registration_open && state.db.can_register(user.id).await? {
            // У вызывающего ещё нет кабинета: умолчания — снимок env/старта, а не
            // настройки прежнего кабинета, записанные в базовый `config`.
            let defaults = state.configs.fallback();
            return Ok(Json(Me {
                role: "unregistered",
                name: user.full_name(),
                id: user.id,
                login: db.login_by_user_id(user.id).await?,
                tz: defaults.timezone.name(),
                tz_set: false,
                work_start: defaults.day_start.format("%H:%M").to_string(),
                work_end: defaults.day_end.format("%H:%M").to_string(),
                step_minutes: defaults.step_minutes,
                lesson_minutes: defaults.lesson_minutes,
                today: today(&config, defaults.timezone),
                can_register: Some(true),
            }));
        }
        // Всё остальное — сегодняшний ответ постороннему.
        return Err(ApiError::Forbidden(STRANGER));
    }
    let (role, name, tz, tz_set) = match role {
        Role::Tutor => ("tutor", user.full_name(), behavior.timezone, false),
        Role::Student(student) => {
            let viewer =
                ViewerTz::load(&db, behavior.timezone, ViewerId::Student(student.id)).await?;
            ("student", student.name, viewer.tz, viewer.stored)
        }
        Role::Parent(parent) => {
            let viewer =
                ViewerTz::load(&db, behavior.timezone, ViewerId::Parent(parent.id)).await?;
            ("parent", parent.name, viewer.tz, viewer.stored)
        }
        // `viewer_of` не отдаёт кабинет без роли, но `me` вызывают и напрямую.
        Role::Stranger => return Err(ApiError::Forbidden(STRANGER)),
    };
    Ok(Json(Me {
        role,
        name,
        id: user.id,
        login: db.login_by_user_id(user.id).await?,
        tz: tz.name(),
        tz_set,
        work_start: behavior.day_start.format("%H:%M").to_string(),
        work_end: behavior.day_end.format("%H:%M").to_string(),
        step_minutes: behavior.step_minutes,
        lesson_minutes: behavior.lesson_minutes,
        today: today(&config, tz),
        can_register: None,
    }))
}

/// Date in `tz` for a UTC instant: the one pure part of the route's `today`.
fn date_in(tz: Tz, at: chrono::DateTime<Utc>) -> NaiveDate {
    local(tz, at).date()
}

/// Today's date in `tz` at the same instant as the config clock.
fn today(config: &Config, tz: Tz) -> NaiveDate {
    date_in(tz, config.now().with_timezone(&Utc))
}

/// Body of `PUT /api/me/timezone`.
#[derive(Deserialize)]
pub struct TzBody {
    tz: String,
}

/// Response of `PUT /api/me/timezone`: effective zone and today in it.
#[derive(Serialize)]
pub struct TzDto {
    tz: &'static str,
    today: NaiveDate,
}

pub async fn set_timezone(
    caller: Caller,
    ApiJson(body): ApiJson<TzBody>,
) -> Result<Json<TzDto>, ApiError> {
    let requested = crate::config::parse_zone("TIMEZONE", &body.tz)
        .map_err(|_| ApiError::BadRequest("Неверный часовой пояс".into()))?;
    let Caller { role, config, db, .. } = caller;
    let behavior = config.behavior();
    let tz = match role {
        Role::Tutor => behavior.timezone,
        Role::Student(student) => db
            .init_viewer_timezone(ViewerId::Student(student.id), requested)
            .await?
            .unwrap_or(behavior.timezone),
        Role::Parent(parent) => db
            .init_viewer_timezone(ViewerId::Parent(parent.id), requested)
            .await?
            .unwrap_or(behavior.timezone),
        Role::Stranger => unreachable!("Caller не пропускает посторонних"),
    };
    Ok(Json(TzDto {
        tz: tz.name(),
        today: today(&config, tz),
    }))
}

#[cfg(test)]
mod tests {
    use super::{TzBody, date_in, me, set_timezone};
    use crate::{
        bot::role::Role,
        config::BehaviorSettings,
        models::{AppSettings, User},
        web::{
            auth::{BAD_AUTH, Caller, InitUser, NO_AUTH, STRANGER, Viewer},
            extract::{ApiJson, BAD_REQUEST},
            testing::{self, TUTOR_ID, second_tutor},
        },
    };
    use axum::{
        body::Body,
        extract::State,
        http::{Method, Request, StatusCode},
    };
    use chrono::{DateTime, SubsecRound, Utc};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    /// The same instant the config clock would read, captured for bounded date checks.
    fn now(app: &testing::TestApp) -> DateTime<Utc> {
        app.state.config.now().with_timezone(&Utc)
    }

    /// A route's `today` is computed from the real clock, so allow both dates that
    /// bound the request instead of racing midnight in the assertion.
    fn assert_today(today: &Value, tz: chrono_tz::Tz, before: DateTime<Utc>, after: DateTime<Utc>) {
        let text = today.as_str().expect("today is a date string");
        let allowed = [date_in(tz, before), date_in(tz, after)];
        assert!(
            allowed.iter().any(|date| date.to_string() == text),
            "today {text} is not one of {allowed:?}"
        );
    }

    /// Exact body shape: every field must match `expected`, only `today` may be
    /// either date bounding the request (the route reads the real clock).
    fn assert_shape(
        body: &Value,
        expected: &Value,
        tz: chrono_tz::Tz,
        before: DateTime<Utc>,
        after: DateTime<Utc>,
    ) {
        let allowed = [date_in(tz, before), date_in(tz, after)];
        let matches = allowed.iter().any(|date| {
            let mut candidate = expected.clone();
            candidate["today"] = json!(date.to_string());
            body == &candidate
        });
        assert!(
            matches,
            "body {body} does not match {expected} with today {allowed:?}"
        );
    }

    async fn get_me(app: &testing::TestApp, user: Option<i64>) -> (StatusCode, Value) {
        testing::call(&app.router, Method::GET, "/api/me", user, None).await
    }

    async fn put_tz(app: &testing::TestApp, user: Option<i64>, body: Value)
        -> (StatusCode, Value)
    {
        testing::call(&app.router, Method::PUT, "/api/me/timezone", user, Some(body)).await
    }

    #[test]
    fn fixed_instant_has_different_viewer_and_global_dates() {
        let at = "2026-11-03T17:00:00Z".parse::<DateTime<Utc>>().unwrap();
        assert_eq!(date_in(chrono_tz::UTC, at).to_string(), "2026-11-03");
        assert_eq!(
            date_in(chrono_tz::Asia::Vladivostok, at).to_string(),
            "2026-11-04"
        );
    }

    #[tokio::test]
    async fn me_by_role() {
        let app = testing::app("me").await;
        let router = &app.router;
        let get = |id| testing::call(router, Method::GET, "/api/me", id, None);

        assert_eq!(
            get(None).await,
            (StatusCode::UNAUTHORIZED, json!({ "error": NO_AUTH }))
        );
        assert_eq!(
            get(Some(777)).await,
            (StatusCode::FORBIDDEN, json!({ "error": STRANGER }))
        );

        let before = now(&app);
        let (status, body) = get(Some(TUTOR_ID)).await;
        let after = now(&app);
        assert_eq!(status, StatusCode::OK);
        assert_shape(
            &body,
            &json!({
                "role": "tutor", "name": "Анна Петрова", "id": TUTOR_ID, "login": null, "tz": "UTC",
                "tz_set": false,
                "work_start": "09:00", "work_end": "21:00",
                "step_minutes": 60, "lesson_minutes": 60,
            }),
            chrono_tz::UTC,
            before,
            after,
        );

        app.state
            .db
            .upsert_user(&crate::models::User {
                id: 42,
                username: None,
                name: "Маша".into(),
            })
            .await
            .unwrap();
        app.state.db.add_student(42, "Маша", None).await.unwrap();
        let (status, body) = get(Some(42)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["role"], "student");
        assert_eq!(body["name"], "Маша");
        assert_eq!(body["id"], 42);
        assert_eq!(body["login"], Value::Null);
        assert_eq!(body["tz"], "UTC");
        assert_eq!(body["tz_set"], false);

        // Web-ученик: отрицательный id и логин по паролю; tma подписывает его тоже.
        app.state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let (status, body) = get(Some(-1)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["id"], -1);
        assert_eq!(body["login"], "79991234567");

        app.state.db.deactivate_student(42).await.unwrap();
        assert_eq!(
            get(Some(42)).await,
            (StatusCode::FORBIDDEN, json!({ "error": STRANGER }))
        );

        // Родитель: роль parent, имя из parents.name; неактивный — посторонний.
        testing::parent(&app.state.db, 55, "Ольга").await;
        let (status, body) = get(Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["role"], "parent");
        assert_eq!(body["name"], "Ольга");
        assert_eq!(body["tz_set"], false);
        app.state.db.deactivate_parent(55).await.unwrap();
        assert_eq!(
            get(Some(55)).await,
            (StatusCode::FORBIDDEN, json!({ "error": STRANGER }))
        );
    }

    #[tokio::test]
    async fn me_uses_stored_zone_or_falls_back() {
        let app = testing::app("me-zone").await;
        testing::student(&app.state.db, 42, "Маша").await;

        app.state
            .db
            .set_user_timezone(42, "Asia/Vladivostok")
            .await
            .unwrap();
        let before = now(&app);
        let (status, body) = get_me(&app, Some(42)).await;
        let after = now(&app);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tz"], "Asia/Vladivostok");
        assert_eq!(body["tz_set"], true);
        assert_today(&body["today"], chrono_tz::Asia::Vladivostok, before, after);

        // An unparseable stored value falls back to the global zone, not a 500.
        app.state.db.set_user_timezone(42, "Марс").await.unwrap();
        let before = now(&app);
        let (status, body) = get_me(&app, Some(42)).await;
        let after = now(&app);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tz"], "UTC");
        assert_eq!(body["tz_set"], false);
        assert_today(&body["today"], chrono_tz::UTC, before, after);
    }

    #[tokio::test]
    async fn put_timezone_first_valid_wins() {
        let app = testing::app("me-tz-first").await;
        testing::student(&app.state.db, 42, "Маша").await;

        let before = now(&app);
        let (status, body) = put_tz(&app, Some(42), json!({"tz": "Asia/Vladivostok"})).await;
        let after = now(&app);
        assert_eq!(status, StatusCode::OK);
        assert_shape(
            &body,
            &json!({"tz": "Asia/Vladivostok"}),
            chrono_tz::Asia::Vladivostok,
            before,
            after,
        );
        assert_eq!(
            app.state.db.user_timezone(42).await.unwrap().as_deref(),
            Some("Asia/Vladivostok")
        );

        // A second valid request returns the stored winner without overwriting it.
        let before = now(&app);
        let (status, body) = put_tz(&app, Some(42), json!({"tz": "Europe/Moscow"})).await;
        let after = now(&app);
        assert_eq!(status, StatusCode::OK);
        assert_shape(
            &body,
            &json!({"tz": "Asia/Vladivostok"}),
            chrono_tz::Asia::Vladivostok,
            before,
            after,
        );
        assert_eq!(
            app.state.db.user_timezone(42).await.unwrap().as_deref(),
            Some("Asia/Vladivostok")
        );

        let before = now(&app);
        let (status, body) = get_me(&app, Some(42)).await;
        let after = now(&app);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tz"], "Asia/Vladivostok");
        assert_eq!(body["tz_set"], true);
        assert_today(&body["today"], chrono_tz::Asia::Vladivostok, before, after);
    }

    #[tokio::test]
    async fn put_timezone_replaces_invalid_stored() {
        let app = testing::app("me-tz-invalid").await;
        testing::student(&app.state.db, 42, "Маша").await;
        app.state.db.set_user_timezone(42, "Марс").await.unwrap();

        let before = now(&app);
        let (status, body) = put_tz(&app, Some(42), json!({"tz": "Europe/Moscow"})).await;
        let after = now(&app);
        assert_eq!(status, StatusCode::OK);
        assert_shape(
            &body,
            &json!({"tz": "Europe/Moscow"}),
            chrono_tz::Europe::Moscow,
            before,
            after,
        );
        assert_eq!(
            app.state.db.user_timezone(42).await.unwrap().as_deref(),
            Some("Europe/Moscow")
        );
    }

    #[tokio::test]
    async fn put_timezone_validation_and_roles() {
        let app = testing::app("me-tz-roles").await;
        testing::student(&app.state.db, 42, "Маша").await;
        testing::parent(&app.state.db, 55, "Ольга").await;

        assert_eq!(
            put_tz(&app, None, json!({"tz": "Europe/Moscow"})).await,
            (StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))
        );
        assert_eq!(
            put_tz(&app, Some(777), json!({"tz": "Europe/Moscow"})).await,
            (StatusCode::FORBIDDEN, json!({"error": STRANGER}))
        );
        assert_eq!(
            put_tz(&app, Some(42), json!({"tz": "Марс"})).await,
            (
                StatusCode::BAD_REQUEST,
                json!({"error": "Неверный часовой пояс"})
            )
        );
        assert_eq!(
            put_tz(&app, Some(42), json!({"tz": 42})).await,
            (StatusCode::BAD_REQUEST, json!({"error": BAD_REQUEST}))
        );

        // The tutor row exists with no zone: initialization writes nothing.
        app.state
            .db
            .upsert_user(&User {
                id: TUTOR_ID,
                username: None,
                name: "Анна Петрова".into(),
            })
            .await
            .unwrap();
        assert_eq!(app.state.db.user_timezone(TUTOR_ID).await.unwrap(), None);
        let before = now(&app);
        let (status, body) =
            put_tz(&app, Some(TUTOR_ID), json!({"tz": "Europe/Moscow"})).await;
        let after = now(&app);
        assert_eq!(status, StatusCode::OK);
        assert_shape(&body, &json!({"tz": "UTC"}), chrono_tz::UTC, before, after);
        assert_eq!(app.state.db.user_timezone(TUTOR_ID).await.unwrap(), None);

        // A distinct stored tutor zone is ignored: the view stays global.
        app.state
            .db
            .set_user_timezone(TUTOR_ID, "Asia/Vladivostok")
            .await
            .unwrap();
        let before = now(&app);
        let (status, body) = get_me(&app, Some(TUTOR_ID)).await;
        let after = now(&app);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tz"], "UTC");
        assert_eq!(body["tz_set"], false);
        assert_today(&body["today"], chrono_tz::UTC, before, after);

        // A parent stores its zone just like a student.
        let before = now(&app);
        let (status, body) =
            put_tz(&app, Some(55), json!({"tz": "Asia/Yekaterinburg"})).await;
        let after = now(&app);
        assert_eq!(status, StatusCode::OK);
        assert_shape(
            &body,
            &json!({"tz": "Asia/Yekaterinburg"}),
            chrono_tz::Asia::Yekaterinburg,
            before,
            after,
        );
        assert_eq!(
            app.state.db.user_timezone(55).await.unwrap().as_deref(),
            Some("Asia/Yekaterinburg")
        );
        let (status, body) = get_me(&app, Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tz_set"], true);
    }

    #[tokio::test]
    async fn viewer_timezone_follows_role_record_not_recycled_id() {
        let app = testing::app("me-tz-recycled").await;

        // The role authenticates before linking: role record 1 belongs to users.id -1.
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        app.state
            .db
            .set_user_timezone(-1, "Asia/Vladivostok")
            .await
            .unwrap();
        let role = Role::of(&app.state.config, &app.state.db, -1)
            .await
            .unwrap();
        let Role::Student(student) = role else {
            panic!("the web account must be a student");
        };
        assert_eq!(student.id, web.student.id);
        let caller_user = InitUser {
            id: -1,
            first_name: "Маша".into(),
            last_name: None,
        };

        // Linking moves that same students row to Telegram id 42 and deletes users(-1).
        let at = Utc::now().trunc_subsecs(0);
        app.state
            .db
            .create_telegram_link("old-link", -1, at, crate::web_login::expires_at(at))
            .await
            .unwrap();
        let tg = User {
            id: 42,
            username: None,
            name: "Маша TG".into(),
        };
        assert_eq!(
            app.state
                .db
                .accept_telegram_link("old-link", &tg, at)
                .await
                .unwrap(),
            Ok(())
        );

        // A new web account reuses the freed id -1 and stores another zone.
        let other = app
            .state
            .db
            .create_web_student("Петя", None, "89991234568")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(other.student.user_id, -1);
        assert_ne!(other.student.id, student.id);
        app.state
            .db
            .set_user_timezone(-1, "Europe/Moscow")
            .await
            .unwrap();

        // The earlier caller still carries users.id -1, but timezone reads and writes
        // follow its role record to the linked owner.
        let before = now(&app);
        let response = me(
            State(app.state.clone()),
            Viewer {
                user: caller_user.clone(),
                tutor: Some(TUTOR_ID),
                config: app.state.config.clone(),
                db: app.state.db.scoped(TUTOR_ID),
                role: Role::Student(student.clone()),
                signed_init_data: false,
            },
        )
        .await
        .unwrap();
        let after = now(&app);
        let body = serde_json::to_value(response.0).unwrap();
        assert_eq!(body["tz"], "Asia/Vladivostok");
        assert_eq!(body["tz_set"], true);
        assert_today(&body["today"], chrono_tz::Asia::Vladivostok, before, after);

        let before = now(&app);
        let response = set_timezone(
            Caller {
                user: caller_user,
                role: Role::Student(student),
                tutor: TUTOR_ID,
                config: app.state.config.clone(),
                db: app.state.db.scoped(TUTOR_ID),
                session: None,
            },
            ApiJson(TzBody {
                tz: "Europe/Moscow".into(),
            }),
        )
        .await
        .unwrap();
        let after = now(&app);
        let body = serde_json::to_value(response.0).unwrap();
        assert_eq!(body["tz"], "Asia/Vladivostok");
        assert_today(&body["today"], chrono_tz::Asia::Vladivostok, before, after);

        // The unrelated account and the linked owner keep their own zones.
        assert_eq!(
            app.state.db.user_timezone(-1).await.unwrap().as_deref(),
            Some("Europe/Moscow")
        );
        assert_eq!(
            app.state.db.user_timezone(42).await.unwrap().as_deref(),
            Some("Asia/Vladivostok")
        );
    }

    #[tokio::test]
    async fn me_unregistered_with_flag_on() {
        let app = testing::app_with_registration("me-unregistered").await;
        let before = now(&app);
        let (status, body) = get_me(&app, Some(777)).await;
        let after = now(&app);
        assert_eq!(status, StatusCode::OK);
        assert_shape(
            &body,
            &json!({
                "role": "unregistered", "name": "Анна Петрова", "id": 777, "login": null,
                "tz": "UTC", "tz_set": false,
                "work_start": "09:00", "work_end": "21:00",
                "step_minutes": 60, "lesson_minutes": 60,
                "can_register": true,
            }),
            chrono_tz::UTC,
            before,
            after,
        );
        // Ответ ничего не пишет: ни роли, ни кабинета.
        assert!(app.state.db.user_by_id(777).await.unwrap().is_none());
        assert!(app.state.db.tutor_row(777).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn me_unregistered_uses_env_defaults_not_stored_base() {
        let app = testing::app_with_registration("me-env-defaults").await;
        // Настройки прежнего кабинета в базовом конфиге отличаются от env-умолчания,
        // зафиксированного кэшем при старте.
        app.state.config.set_behavior(BehaviorSettings {
            timezone: chrono_tz::Europe::Moscow,
            day_start: chrono::NaiveTime::from_hms_opt(10, 0, 0).unwrap(),
            day_end: chrono::NaiveTime::from_hms_opt(20, 0, 0).unwrap(),
            step_minutes: 30,
            lesson_minutes: 45,
            ..BehaviorSettings::test_default()
        });
        let before = now(&app);
        let (status, body) = get_me(&app, Some(777)).await;
        let after = now(&app);
        assert_eq!(status, StatusCode::OK);
        assert_shape(
            &body,
            &json!({
                "role": "unregistered", "name": "Анна Петрова", "id": 777, "login": null,
                "tz": "UTC", "tz_set": false,
                "work_start": "09:00", "work_end": "21:00",
                "step_minutes": 60, "lesson_minutes": 60,
                "can_register": true,
            }),
            chrono_tz::UTC,
            before,
            after,
        );
    }

    #[tokio::test]
    async fn me_stranger_403_with_flag_off() {
        let app = testing::app("me-flag-off").await;
        assert_eq!(
            get_me(&app, Some(777)).await,
            (StatusCode::FORBIDDEN, json!({ "error": STRANGER }))
        );
    }

    #[tokio::test]
    async fn me_inactive_member_cannot_register() {
        let app = testing::app_with_registration("me-inactive").await;
        testing::student(&app.state.db, 42, "Маша").await;
        testing::parent(&app.state.db, 55, "Ольга").await;
        app.state.db.deactivate_student(42).await.unwrap();
        app.state.db.deactivate_parent(55).await.unwrap();

        // Неактивное членство кабинета не даёт, но роль уже занята.
        assert_eq!(
            get_me(&app, Some(42)).await,
            (StatusCode::FORBIDDEN, json!({ "error": STRANGER }))
        );
        assert_eq!(
            get_me(&app, Some(55)).await,
            (StatusCode::FORBIDDEN, json!({ "error": STRANGER }))
        );
    }

    #[tokio::test]
    async fn me_active_role_has_no_can_register() {
        let app = testing::app_with_registration("me-roles").await;
        testing::student(&app.state.db, 42, "Маша").await;

        let (status, body) = get_me(&app, Some(42)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["role"], "student");
        assert!(body.get("can_register").is_none());

        let (status, body) = get_me(&app, Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["role"], "tutor");
        assert!(body.get("can_register").is_none());
    }

    #[tokio::test]
    async fn me_browser_session_stays_closed_with_flag_on() {
        let app = testing::app_with_registration("me-session").await;
        // Строка пользователя нужна сессии; роли и кабинета у него нет.
        app.state
            .db
            .upsert_user(&User {
                id: 777,
                username: None,
                name: "Анна Петрова".into(),
            })
            .await
            .unwrap();
        let at = Utc::now().trunc_subsecs(0);
        let token = crate::web::auth::issue_session(&app.state.db, 777, at)
            .await
            .unwrap();
        let (status, headers, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&format!("session={token}")),
            None,
            Vec::new(),
        )
        .await;

        // Регистрация на сайте вне области работ: сессия остаётся посторонней.
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(headers.get("set-cookie").is_none());
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": STRANGER })
        );
    }

    #[tokio::test]
    async fn me_uses_tenant_behavior() {
        let app = testing::app("me-tenant-behavior").await;
        // Настройки кабинета читаются из его строки, а не из базового конфига.
        app.state
            .db
            .scoped(TUTOR_ID)
            .ensure_app_settings(&AppSettings {
                digest_time: None,
                timezone: "UTC".into(),
                work_start: "10:00".into(),
                work_end: "21:00".into(),
                step_minutes: 60,
                lesson_minutes: 60,
                // Пустые списки строка настроек не принимает: значения как у env.
                reminder_minutes: "5".into(),
                payment_reminder_days: "1".into(),
                homework_reminder_hours: "3".into(),
            })
            .await
            .unwrap();

        let (status, body) = get_me(&app, Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["work_start"], "10:00");
    }

    #[tokio::test]
    async fn wrong_token_is_401() {
        let app = testing::app("me-badsig").await;
        let user = json!({"id": TUTOR_ID, "first_name": "Анна"}).to_string();
        let now = chrono::Utc::now().timestamp().to_string();
        let data = testing::sign(&[("user", &user), ("auth_date", &now)], "0:other");
        let request = Request::builder()
            .uri("/api/me")
            .header("authorization", format!("tma {data}"))
            .body(Body::empty())
            .unwrap();
        let response = app.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body, json!({ "error": BAD_AUTH }));
    }

    /// `PUT /api/me/timezone` отвечает зоной кабинета вызывающего: второй
    /// репетитор не получает зону первого и наоборот.
    #[tokio::test]
    async fn set_timezone_uses_the_callers_workspace() {
        let app = testing::app("me-two-tutors").await;
        let other = second_tutor(&app).await;
        let behavior = BehaviorSettings {
            timezone: chrono_tz::Asia::Vladivostok,
            reminders: vec![1440],
            payment_reminders: vec![3],
            homework_reminders: vec![24],
            ..BehaviorSettings::test_default()
        };
        app.state
            .configs
            .save(
                &app.state.db.scoped(other),
                other,
                &behavior.to_row(),
                behavior,
            )
            .await
            .unwrap();

        let before = now(&app);
        let (status, body) = put_tz(&app, Some(other), json!({"tz": "Europe/Moscow"})).await;
        let after = now(&app);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tz"], "Asia/Vladivostok");
        assert_today(&body["today"], chrono_tz::Asia::Vladivostok, before, after);

        let before = now(&app);
        let (status, body) = put_tz(&app, Some(TUTOR_ID), json!({"tz": "Europe/Moscow"})).await;
        let after = now(&app);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tz"], "UTC");
        assert_today(&body["today"], chrono_tz::UTC, before, after);
    }
}
