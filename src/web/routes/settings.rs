//! Настройки расписания: чтение живого снимка и полная замена.
//! Оба метода — только репетитору; память — источник текущего поведения,
//! база — персистентность между перезапусками.
use crate::{
    config::{BehaviorSettings, parse_clock, parse_minutes_list, parse_zone, validate_new_behavior},
    web::{
        AppState,
        auth::Tutor,
        error::ApiError,
        extract::{ApiJson, BAD_REQUEST, double_option},
    },
};
use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};

/// Тело `PUT /api/settings`: полная замена девяти настроек.
/// `digest_time` обязателен; `null` выключает сводку, отсутствие поля — 400.
#[derive(Deserialize)]
pub struct SettingsBody {
    #[serde(default, deserialize_with = "double_option")]
    digest_time: Option<Option<String>>,
    timezone: String,
    work_start: String,
    work_end: String,
    step_minutes: u64,
    lesson_minutes: u64,
    reminder_minutes: Vec<u64>,
    payment_reminder_days: Vec<u64>,
    homework_reminder_hours: Vec<u64>,
}

/// Ответ `GET/PUT /api/settings`; поля те же, что у запроса.
#[derive(Serialize)]
pub struct SettingsDto {
    digest_time: Option<String>,
    timezone: String,
    work_start: String,
    work_end: String,
    step_minutes: u64,
    lesson_minutes: u64,
    reminder_minutes: Vec<u64>,
    payment_reminder_days: Vec<u64>,
    homework_reminder_hours: Vec<u64>,
}

impl From<&BehaviorSettings> for SettingsDto {
    fn from(behavior: &BehaviorSettings) -> SettingsDto {
        SettingsDto {
            digest_time: behavior.digest_time.map(|at| at.format("%H:%M").to_string()),
            timezone: behavior.timezone.name().to_string(),
            work_start: behavior.day_start.format("%H:%M").to_string(),
            work_end: behavior.day_end.format("%H:%M").to_string(),
            step_minutes: behavior.step_minutes,
            lesson_minutes: behavior.lesson_minutes,
            reminder_minutes: behavior.reminders.clone(),
            payment_reminder_days: behavior.payment_reminders.clone(),
            homework_reminder_hours: behavior.homework_reminders.clone(),
        }
    }
}

impl SettingsBody {
    /// Тело в снимок теми же парсерами и валидатором, что у env и строки БД.
    /// Отсутствие `digest_time` — 400 «Неверный запрос».
    fn into_behavior(self) -> Result<BehaviorSettings, ApiError> {
        let digest_time = self
            .digest_time
            .ok_or_else(|| ApiError::BadRequest(BAD_REQUEST.to_string()))?;
        let settings = BehaviorSettings {
            digest_time: match digest_time {
                Some(value) => Some(parse_clock("DIGEST_TIME", &value).map_err(bad_request)?),
                None => None,
            },
            timezone: parse_zone("TIMEZONE", &self.timezone).map_err(bad_request)?,
            reminders: parse_list("REMINDER_MINUTES", &self.reminder_minutes)?,
            payment_reminders: parse_list("PAYMENT_REMINDER_DAYS", &self.payment_reminder_days)?,
            homework_reminders: parse_list(
                "HOMEWORK_REMINDER_HOURS",
                &self.homework_reminder_hours,
            )?,
            day_start: parse_clock("WORK_START", &self.work_start).map_err(bad_request)?,
            day_end: parse_clock("WORK_END", &self.work_end).map_err(bad_request)?,
            step_minutes: self.step_minutes,
            lesson_minutes: self.lesson_minutes,
        };
        validate_new_behavior(&settings).map_err(bad_request)?;
        Ok(settings)
    }
}

/// Ошибка разбора или правила — 400 с текстом, как у env.
fn bad_request(err: anyhow::Error) -> ApiError {
    ApiError::BadRequest(err.to_string())
}

/// Список из тела: сервер сам сортирует и убирает повторы, пустой и с нулём — 400.
fn parse_list(field: &str, values: &[u64]) -> Result<Vec<u64>, ApiError> {
    let joined = values
        .iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join(",");
    parse_minutes_list(&joined).ok_or_else(|| {
        ApiError::BadRequest(format!(
            "{field} должен быть списком чисел больше нуля через запятую, а получено «{joined}»"
        ))
    })
}

/// Строка для `save_app_settings`: `to_row` паникует на значениях больше i64,
/// поэтому такое число из запроса — 400, а не паника в хендлере.
fn row_for_db(settings: &BehaviorSettings) -> Result<crate::models::AppSettings, ApiError> {
    for (field, value) in [
        ("STEP_MINUTES", settings.step_minutes),
        ("LESSON_MINUTES", settings.lesson_minutes),
    ] {
        if i64::try_from(value).is_err() {
            return Err(ApiError::BadRequest(format!("{field} не помещается в настройки")));
        }
    }
    Ok(settings.to_row())
}

/// Настройки из живого снимка кабинета: память — фактическое поведение,
/// БД — персистентность.
pub async fn get(tutor: Tutor) -> Json<SettingsDto> {
    Json(SettingsDto::from(&tutor.config.behavior()))
}

/// Полная замена: разобрать → проверить → записать в БД → обновить снимок и кэш
/// кабинета. При ошибке записи ни один снимок не меняется: сеттеры идут после
/// `await`. Кэш — тот же, что у бота, и публикует уже сохранённый снимок, поэтому
/// после коммита нет повторного чтения, которое могло бы отказать.
///
/// Запись и публикация — одна задача: отмена HTTP-запроса после коммита не
/// оставит живой снимок и кэш бота со старыми настройками.
pub async fn save(
    State(state): State<AppState>,
    tutor: Tutor,
    ApiJson(body): ApiJson<SettingsBody>,
) -> Result<Json<SettingsDto>, ApiError> {
    let settings = body.into_behavior()?;
    let row = row_for_db(&settings)?;
    let tutor_id = tutor.tutor;
    let db = tutor.db;
    let configs = state.configs.clone();
    let config = tokio::spawn(async move {
        configs.save(&db, tutor_id, &row, settings).await
    })
    .await
    .map_err(|err| ApiError::Internal(anyhow::anyhow!("сохранение настроек: {err}")))??;
    Ok(Json(SettingsDto::from(&config.behavior())))
}

#[cfg(test)]
mod tests {
    use super::row_for_db;
    use crate::{
        config::BehaviorSettings,
        web::{
            auth::{NO_AUTH, TUTOR_ONLY},
            testing::{self, TUTOR_ID, parent, second_tutor, student},
        },
    };
    use axum::http::{Method, StatusCode};
    use serde_json::{Value, json};

    const BAD: &str = "Неверный запрос";
    const URI: &str = "/api/settings";

    fn err(text: &str) -> Value {
        json!({"error": text})
    }

    /// Полное валидное тело PUT; тесты меняют нужные поля.
    fn full_body() -> Value {
        json!({
            "digest_time": null,
            "timezone": "Europe/Moscow",
            "work_start": "09:00",
            "work_end": "21:00",
            "step_minutes": 60,
            "lesson_minutes": 45,
            "reminder_minutes": [5, 30, 1440],
            "payment_reminder_days": [1, 3],
            "homework_reminder_hours": [3, 24],
        })
    }

    /// Валидное тело с одним заменённым полем.
    fn changed(field: &str, value: Value) -> Value {
        let mut body = full_body();
        body[field] = value;
        body
    }

    async fn get(app: &testing::TestApp, uri: &str, user: Option<i64>) -> (StatusCode, Value) {
        testing::call(&app.router, Method::GET, uri, user, None).await
    }

    async fn put(app: &testing::TestApp, user: Option<i64>, body: Value) -> (StatusCode, Value) {
        testing::call(&app.router, Method::PUT, URI, user, Some(body)).await
    }

    #[tokio::test]
    async fn settings_roles_and_live_snapshot() {
        let app = testing::app("settings-roles").await;
        let state = &app.state;
        student(&state.db, 42, "Иван").await;
        parent(&state.db, 55, "Ольга").await;

        // Без входа — 401 и на чтение, и на запись.
        assert_eq!(
            get(&app, URI, None).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
        assert_eq!(
            put(&app, None, full_body()).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );

        // Ученик, родитель и посторонний — 403 TUTOR_ONLY: `Tutor` отвергает
        // любого не-репетитора одним и тем же текстом.
        for user in [Some(42), Some(55), Some(777)] {
            assert_eq!(
                get(&app, URI, user).await,
                (StatusCode::FORBIDDEN, err(TUTOR_ONLY))
            );
            assert_eq!(
                put(&app, user, full_body()).await,
                (StatusCode::FORBIDDEN, err(TUTOR_ONLY))
            );
        }
        assert_eq!(state.db.app_settings().await.unwrap(), None);

        // Репетитор видит снимок из env-дефолтов, хотя строки в БД ещё нет.
        assert_eq!(
            get(&app, URI, Some(TUTOR_ID)).await,
            (
                StatusCode::OK,
                json!({
                    "digest_time": null, "timezone": "UTC",
                    "work_start": "09:00", "work_end": "21:00",
                    "step_minutes": 60, "lesson_minutes": 60,
                    "reminder_minutes": [], "payment_reminder_days": [],
                    "homework_reminder_hours": [],
                })
            )
        );

        // GET читает кэш кабинета, а не базовый снимок и не БД: правка кэша
        // видна сразу, строка не создаётся.
        state.configs.store(
            TUTOR_ID,
            BehaviorSettings { step_minutes: 25, ..BehaviorSettings::test_default() },
        );
        assert_eq!(get(&app, URI, Some(TUTOR_ID)).await.1["step_minutes"], 25);
        assert_eq!(state.db.app_settings().await.unwrap(), None);
    }

    #[tokio::test]
    async fn save_refreshes_shared_tutor_cache() {
        let app = testing::app("settings-cache").await;
        let scoped = app.state.db.scoped(TUTOR_ID);
        // Бот уже брал конфиг кабинета: в кэше снимок env-дефолтов.
        let before = app.state.configs.get(&scoped).await.unwrap();
        assert_eq!(before.behavior().step_minutes, 60);

        let (status, saved) =
            put(&app, Some(TUTOR_ID), changed("step_minutes", json!(45))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(saved["step_minutes"], 45);

        // Тот же кэш, что у бота, отдаёт новую настройку без перезапуска.
        let after = app.state.configs.get(&scoped).await.unwrap();
        assert_eq!(after.behavior().step_minutes, 45);
        // Старый Arc не менялся: обновление — замена снимка, как и ожидает бот.
        assert_eq!(before.behavior().step_minutes, 60);
        // Снимок опубликован из уже сохранённого результата, строка в базе — та же.
        assert_eq!(
            app.state.db.app_settings().await.unwrap().unwrap().step_minutes,
            45
        );
    }

    /// Настройки одного кабинета не видны и не пишутся в другой: строка, живой
    /// снимок и кэш остаются раздельными.
    #[tokio::test]
    async fn two_tutors_settings_are_separate() {
        let app = testing::app("settings-two-tutors").await;
        let other = second_tutor(&app).await;
        let a = app.state.db.scoped(TUTOR_ID);
        let b = app.state.db.scoped(other);

        // До сохранения у второго кабинета нет строки: снимок из общих умолчаний.
        let (status, before_b) = get(&app, URI, Some(other)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(before_b["timezone"], "UTC");

        let (status, saved) = put(
            &app,
            Some(TUTOR_ID),
            changed("timezone", json!("Asia/Vladivostok")),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(saved["timezone"], "Asia/Vladivostok");

        // Строка настроек — только у первого кабинета.
        assert_eq!(
            a.app_settings().await.unwrap().unwrap().timezone,
            "Asia/Vladivostok"
        );
        assert!(b.app_settings().await.unwrap().is_none());

        // Живой снимок тоже обновился только у первого.
        assert_eq!(
            get(&app, URI, Some(TUTOR_ID)).await,
            (StatusCode::OK, saved.clone())
        );
        assert_eq!(get(&app, URI, Some(other)).await, (StatusCode::OK, before_b));
    }

    /// Два одновременных сохранения: пока первое стоит между коммитом и
    /// публикацией, второе уже ждёт на границе записи и не должно успеть
    /// записать в базу. Иначе порядок коммитов и публикаций разойдётся, и живой
    /// снимок останется от той записи, что закоммитилась раньше.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_saves_keep_db_and_live_snapshot_in_commit_order() {
        let app = testing::app("settings-race").await;
        let state = &app.state;

        // Экстрактор `Tutor` и `Configs::save` читают кэш кабинета. Прогрев до
        // захвата write-lock: `Configs::save` должен дойти до публикации, а не
        // застрять на первом чтении.
        let scoped = state.db.scoped(TUTOR_ID);
        state.configs.get(&scoped).await.unwrap();

        // Держим кэш кабинетов: первое сохранение после коммита
        // останавливается на публикации снимка, пока тест не отпустит.
        let held = state.configs.lock_entries();

        let first = {
            let configs = state.configs.clone();
            let db = scoped.clone();
            tokio::spawn(async move {
                let behavior = BehaviorSettings {
                    step_minutes: 30,
                    reminders: vec![5],
                    payment_reminders: vec![1],
                    homework_reminders: vec![3],
                    ..BehaviorSettings::test_default()
                };
                let row = row_for_db(&behavior).unwrap();
                configs.save(&db, TUTOR_ID, &row, behavior).await
            })
        };
        let mut committed = false;
        for _ in 0..200 {
            if let Some(row) = state.db.app_settings().await.unwrap() {
                assert_eq!(row.step_minutes, 30);
                committed = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(committed, "первое сохранение не дошло до базы");

        let second = {
            let configs = state.configs.clone();
            let db = scoped.clone();
            tokio::spawn(async move {
                let behavior = BehaviorSettings {
                    step_minutes: 45,
                    reminders: vec![5],
                    payment_reminders: vec![1],
                    homework_reminders: vec![3],
                    ..BehaviorSettings::test_default()
                };
                let row = row_for_db(&behavior).unwrap();
                configs.save(&db, TUTOR_ID, &row, behavior).await
            })
        };
        // Ждём, пока второе сохранение встанет в очередь за мьютексом: только
        // тогда оно гарантированно дошло до записи, а не просто медленно
        // стартует. Пока первое не опубликовало снимок, мьютекс у него, поэтому
        // второе освободиться не может и ожидание не закончится само.
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while state.configs.save_waiters() == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("второе сохранение не дошло до границы записи");

        // Второе стоит в очереди за первым — в базе всё ещё коммит первого.
        assert_eq!(
            state.db.app_settings().await.unwrap().unwrap().step_minutes,
            30,
            "второе сохранение записало базу до публикации первого"
        );

        drop(held);
        let first = first.await.unwrap().unwrap();
        let second = second.await.unwrap().unwrap();
        // Возвращённые снимки отражают собственные сохранения.
        assert_eq!(first.behavior().step_minutes, 30);
        assert_eq!(second.behavior().step_minutes, 45);
        // Оба сохранения прошли границу записи: очередь за мьютексом пуста.
        assert_eq!(state.configs.save_waiters(), 0);

        // Последнее сохранение — и в базе, и в живом кэше кабинета.
        assert_eq!(
            state.db.app_settings().await.unwrap().unwrap().step_minutes,
            45
        );
        assert_eq!(
            state.configs.get(&scoped).await.unwrap().behavior().step_minutes,
            45
        );
        assert_eq!(
            get(&app, URI, Some(TUTOR_ID)).await.1["step_minutes"],
            45
        );
    }

    #[tokio::test]
    async fn put_saves_row_snapshot_and_me() {
        let app = testing::app("settings-save").await;
        let state = &app.state;

        // Списки вразнобой и с повторами: сервер приводит порядок сам.
        let request = json!({
            "digest_time": "21:00",
            "timezone": "Europe/Moscow",
            "work_start": "10:00",
            "work_end": "19:00",
            "step_minutes": 30,
            "lesson_minutes": 90,
            "reminder_minutes": [30, 5, 30],
            "payment_reminder_days": [3, 1],
            "homework_reminder_hours": [24, 3, 24],
        });
        let expected = json!({
            "digest_time": "21:00",
            "timezone": "Europe/Moscow",
            "work_start": "10:00",
            "work_end": "19:00",
            "step_minutes": 30,
            "lesson_minutes": 90,
            "reminder_minutes": [5, 30],
            "payment_reminder_days": [1, 3],
            "homework_reminder_hours": [3, 24],
        });
        assert_eq!(
            put(&app, Some(TUTOR_ID), request).await,
            (StatusCode::OK, expected.clone())
        );
        assert_eq!(
            get(&app, URI, Some(TUTOR_ID)).await,
            (StatusCode::OK, expected)
        );

        // В базе — env-форматы, списки отсортированы и без повторов.
        assert_eq!(
            state.db.app_settings().await.unwrap(),
            Some(crate::models::AppSettings {
                digest_time: Some("21:00".into()),
                timezone: "Europe/Moscow".into(),
                work_start: "10:00".into(),
                work_end: "19:00".into(),
                step_minutes: 30,
                lesson_minutes: 90,
                reminder_minutes: "5,30".into(),
                payment_reminder_days: "1,3".into(),
                homework_reminder_hours: "3,24".into(),
            })
        );

        // Снимок кабинета обновился без перезапуска.
        let behavior = state.configs.get(&state.db.scoped(TUTOR_ID)).await.unwrap().behavior();
        assert_eq!(behavior.timezone, chrono_tz::Europe::Moscow);
        assert_eq!(
            behavior.digest_time,
            Some(chrono::NaiveTime::from_hms_opt(21, 0, 0).unwrap())
        );
        assert_eq!(
            behavior.day_start,
            chrono::NaiveTime::from_hms_opt(10, 0, 0).unwrap()
        );
        assert_eq!(
            behavior.day_end,
            chrono::NaiveTime::from_hms_opt(19, 0, 0).unwrap()
        );
        assert_eq!(behavior.step_minutes, 30);
        assert_eq!(behavior.lesson_minutes, 90);
        assert_eq!(behavior.reminders, vec![5, 30]);
        assert_eq!(behavior.payment_reminders, vec![1, 3]);
        assert_eq!(behavior.homework_reminders, vec![3, 24]);

        // /api/me читает тот же снимок: новые пояс и часы без перезапуска.
        let (status, me) = get(&app, "/api/me", Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(me["tz"], "Europe/Moscow");
        assert_eq!(me["work_start"], "10:00");
        assert_eq!(me["work_end"], "19:00");
        assert_eq!(me["step_minutes"], 30);
        assert_eq!(me["lesson_minutes"], 90);
    }

    #[tokio::test]
    async fn put_digest_time_null_and_back() {
        let app = testing::app("settings-digest").await;
        let state = &app.state;

        // Включённая сводка сохраняется как ЧЧ:ММ.
        assert_eq!(
            put(&app, Some(TUTOR_ID), changed("digest_time", json!("07:30")))
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            state
                .db
                .app_settings()
                .await
                .unwrap()
                .unwrap()
                .digest_time
                .as_deref(),
            Some("07:30")
        );
        assert_eq!(
            state
                .configs
                .get(&state.db.scoped(TUTOR_ID))
                .await
                .unwrap()
                .behavior()
                .digest_time,
            Some(chrono::NaiveTime::from_hms_opt(7, 30, 0).unwrap())
        );

        // null принимается и выключает сводку; повторный GET это подтверждает.
        let (status, saved) = put(&app, Some(TUTOR_ID), full_body()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(saved["digest_time"], Value::Null);
        assert_eq!(
            state.db.app_settings().await.unwrap().unwrap().digest_time,
            None
        );
        assert_eq!(
            state
                .configs
                .get(&state.db.scoped(TUTOR_ID))
                .await
                .unwrap()
                .behavior()
                .digest_time,
            None
        );
        assert_eq!(
            get(&app, URI, Some(TUTOR_ID)).await.1["digest_time"],
            Value::Null
        );
    }

    #[tokio::test]
    async fn put_rejects_invalid_settings() {
        let app = testing::app("settings-invalid").await;
        let state = &app.state;

        let cases = [
            (
                changed("work_start", json!("25:00")),
                "WORK_START должен быть временем в формате ЧЧ:ММ, а получено «25:00»",
            ),
            (
                changed("timezone", json!("Марс")),
                "TIMEZONE должен быть названием часового пояса, например Europe/Moscow, а получено «Марс»",
            ),
            (
                changed("work_start", json!("21:00")),
                "WORK_START (21:00) должен быть раньше WORK_END (21:00)",
            ),
            (
                changed("step_minutes", json!(0)),
                "STEP_MINUTES должен быть больше нуля",
            ),
            (
                changed("lesson_minutes", json!(0)),
                "LESSON_MINUTES должен быть больше нуля",
            ),
            (
                changed("reminder_minutes", json!([])),
                "REMINDER_MINUTES должен быть списком чисел больше нуля через запятую, а получено «»",
            ),
            (
                changed("reminder_minutes", json!([5, 0])),
                "REMINDER_MINUTES должен быть списком чисел больше нуля через запятую, а получено «5,0»",
            ),
            (
                changed("homework_reminder_hours", json!([3, 24, 0])),
                "HOMEWORK_REMINDER_HOURS должен быть списком чисел больше нуля через запятую, а получено «3,24,0»",
            ),
            (
                changed(
                    "reminder_minutes",
                    json!([crate::config::MAX_REMINDER_MINUTES + 1]),
                ),
                "REMINDER_MINUTES должен содержать значения не больше 43200 минут, а получено 43201",
            ),
            (
                changed(
                    "payment_reminder_days",
                    json!([crate::config::MAX_PAYMENT_REMINDER_DAYS + 1]),
                ),
                "PAYMENT_REMINDER_DAYS должен содержать значения не больше 365 дней, а получено 366",
            ),
            (
                changed(
                    "homework_reminder_hours",
                    json!([crate::config::MAX_HOMEWORK_REMINDER_HOURS + 1]),
                ),
                "HOMEWORK_REMINDER_HOURS должен содержать значения не больше 720 часов, а получено 721",
            ),
            (
                changed("step_minutes", json!(u64::MAX)),
                "STEP_MINUTES не помещается в настройки",
            ),
        ];
        for (body, text) in cases {
            assert_eq!(
                put(&app, Some(TUTOR_ID), body).await,
                (StatusCode::BAD_REQUEST, err(text)),
                "{text}"
            );
        }

        // Поле digest_time обязательно: без него — общий отказ разбора.
        let mut missing = full_body();
        missing.as_object_mut().unwrap().remove("digest_time");
        assert_eq!(
            put(&app, Some(TUTOR_ID), missing).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );

        // Неверный тип — тоже 400 «Неверный запрос» через ApiJson.
        assert_eq!(
            put(&app, Some(TUTOR_ID), changed("step_minutes", json!("60"))).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );

        // Ни один отказ не тронул ни строку, ни снимок.
        assert_eq!(state.db.app_settings().await.unwrap(), None);
        let behavior = state.configs.get(&state.db.scoped(TUTOR_ID)).await.unwrap().behavior();
        assert_eq!(behavior.step_minutes, 60);
        assert_eq!(behavior.timezone, chrono_tz::UTC);
    }
}