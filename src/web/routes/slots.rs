//! Репетитор: свободное время для записи и для переноса урока.
use crate::{
    config::Config,
    models::Who,
    service::{self, Refusal},
    web::{
        auth::Tutor,
        dto::WhoDto,
        error::ApiError,
        extract::{ApiPath, ApiQuery, BAD_REQUEST, near_date},
    },
};
use axum::Json;
use chrono::{NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};

pub const DEFAULT_DAYS: u32 = 14;
pub const MAX_DAYS: u32 = 31;

#[derive(Deserialize)]
pub struct SlotsQuery {
    /// Кого записывают: JSON `WhoDto` в URL-кодировке. Нет — глобальная длительность.
    who: Option<String>,
    from: Option<NaiveDate>,
    days: Option<u32>,
}

#[derive(Deserialize)]
pub struct MoveSlotsQuery {
    #[serde(default)]
    whole_series: bool,
    /// Отдать ещё и занятые начала, с которыми возможен обмен.
    #[serde(default)]
    busy: bool,
    from: Option<NaiveDate>,
    days: Option<u32>,
}

#[derive(Serialize)]
pub struct BusyStart {
    start: NaiveDateTime,
    lesson_id: i64,
    /// Имя ученика, чей урок стоит на этом времени.
    title: String,
}

#[derive(Serialize)]
pub struct Day {
    day: NaiveDate,
    starts: Vec<NaiveDateTime>,
    /// Начала, занятые чужим уроком, с которым можно поменяться. Пусто, если флаг не просили.
    busy: Vec<BusyStart>,
}

#[derive(Serialize)]
pub struct Slots {
    days: Vec<Day>,
}

fn slots(list: Vec<(NaiveDate, Vec<NaiveDateTime>)>) -> Slots {
    Slots {
        days: list
            .into_iter()
            .map(|(day, starts)| Day {
                day,
                starts,
                busy: Vec::new(),
            })
            .collect(),
    }
}

fn range(
    config: &Config,
    from: Option<NaiveDate>,
    days: Option<u32>,
) -> Result<(NaiveDate, u32), ApiError> {
    let today = config.now().date_naive();
    let from = near_date(today, from.unwrap_or(today))?;
    let days = days.unwrap_or(DEFAULT_DAYS);
    if !(1..=MAX_DAYS).contains(&days) {
        return Err(ApiError::BadRequest(BAD_REQUEST.to_string()));
    }
    Ok((from, days))
}

pub async fn free(
    tutor: Tutor,
    ApiQuery(query): ApiQuery<SlotsQuery>,
) -> Result<Json<Slots>, ApiError> {
    let (from, days) = range(&tutor.config, query.from, query.days)?;
    let who = match query.who {
        None => None,
        Some(raw) => {
            let who: WhoDto = serde_json::from_str(&raw)
                .map_err(|_| ApiError::BadRequest(BAD_REQUEST.to_string()))?;
            Some(who.into())
        }
    };
    // Явно названный чужой или отсутствующий ученик (группа) не получает чужую
    // сетку: ответ тот же 404, что и у несуществующего. Свой неактивный ученик
    // существует и получает прежнюю сетку по умолчанию. Без who — тоже она.
    if let Some(who) = who {
        let exists = match who {
            Who::Student(id) => tutor.db.student_by_id(id).await?.is_some(),
            Who::Group(id) => tutor.db.group_by_id(id).await?.is_some(),
        };
        if !exists {
            return Err(Refusal::NotFound(match who {
                Who::Student(_) => service::people::STUDENT_GONE,
                Who::Group(_) => service::people::GROUP_GONE,
            })
            .into());
        }
    }
    let list = service::booking::free_days(&tutor.config, &tutor.db, who, from, days).await?;
    Ok(Json(slots(list)))
}

pub async fn move_free(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiQuery(query): ApiQuery<MoveSlotsQuery>,
) -> Result<Json<Slots>, ApiError> {
    let (from, days) = range(&tutor.config, query.from, query.days)?;
    if query.busy {
        let (_, list) =
            service::swapping::days(&tutor.config, &tutor.db, id, query.whole_series, from, days)
                .await??;
        Ok(Json(Slots {
            days: list
                .into_iter()
                .map(|d| Day {
                    day: d.day,
                    starts: d.free,
                    busy: d
                        .swaps
                        .into_iter()
                        .map(|(start, other)| BusyStart {
                            start,
                            lesson_id: other.id,
                            title: other.title,
                        })
                        .collect(),
                })
                .collect(),
        }))
    } else {
        let (_, list) = service::moving::free_days(
            &tutor.config,
            &tutor.db,
            id,
            query.whole_series,
            from,
            days,
        )
        .await??;
        Ok(Json(slots(list)))
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        models::Who,
        web::{
            auth::{NO_AUTH, TUTOR_ONLY},
            testing::{self, TUTOR_ID, book, iso, second_tutor, student, tomorrow},
        },
    };
    use axum::http::{Method, StatusCode};
    use chrono::TimeDelta;
    use serde_json::{Value, json};

    const BAD: &str = "Неверный запрос";

    fn starts(body: &Value) -> Vec<String> {
        body["days"][0]["starts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect()
    }

    #[tokio::test]
    async fn booking_slots() {
        let app = testing::app("slots-booking").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let day = tomorrow(config, 10).date();
        let today = config.now().date_naive();
        let router = &app.router;
        let get = |uri: String, id| async move {
            testing::call(router, Method::GET, &uri, id, None).await
        };

        let (status, body) = get(format!("/api/slots?from={day}&days=1"), Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["days"].as_array().unwrap().len(), 1);
        assert_eq!(body["days"][0]["day"], day.to_string());
        let expected: Vec<String> = [9, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20]
            .iter()
            .map(|h| iso(tomorrow(config, *h)))
            .collect();
        assert_eq!(starts(&body), expected);

        let bad = (StatusCode::BAD_REQUEST, json!({"error": BAD}));
        let far = today + TimeDelta::days(3661);
        for query in [
            "days=0".to_string(),
            "days=32".into(),
            "days=x".into(),
            "from=bad".into(),
            format!("from={far}"),
        ] {
            assert_eq!(
                get(format!("/api/slots?{query}"), Some(TUTOR_ID)).await,
                bad,
                "{query}"
            );
        }
        let (status, body) = get("/api/slots".into(), Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        let listed: Vec<String> = body["days"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["day"].as_str().unwrap().to_string())
            .collect();
        let last = today + TimeDelta::days(13);
        assert!(
            listed
                .iter()
                .all(|d| d.as_str() <= last.to_string().as_str())
        );
        assert!(listed.contains(&day.to_string()));
        assert!(
            listed
                .iter()
                .any(|d| d.as_str() > (today + TimeDelta::days(7)).to_string().as_str())
        );
        assert_eq!(
            get("/api/slots".into(), Some(42)).await,
            (StatusCode::FORBIDDEN, json!({"error": TUTOR_ONLY}))
        );
    }

    #[tokio::test]
    async fn booking_slots_who() {
        let app = testing::app("slots-booking-who").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        state.db.set_student_lesson_minutes(ivan.id, Some(90)).await.unwrap();
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.set_group_lesson_minutes(group.id, Some(180)).await.unwrap();
        let petr = student(&state.db, 43, "Пётр").await;
        state.db.set_student_lesson_minutes(petr.id, Some(90)).await.unwrap();
        state.db.deactivate_student(petr.user_id).await.unwrap();
        let day = tomorrow(config, 10).date();
        let router = &app.router;
        let get = |uri: String| async move {
            testing::call(router, Method::GET, &uri, Some(TUTOR_ID), None).await
        };
        // Кандидаты 09:00–20:00 с шагом 60; длительность обрезает хвост.
        let expected = |last: u32| -> Vec<String> {
            (9..=last).map(|h| iso(tomorrow(config, h))).collect()
        };
        let query = |raw: &str| {
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("who", raw)
                .finish()
        };

        // Кто с полем 90: последний старт 19:00.
        let who = format!(r#"{{"kind":"student","id":{}}}"#, ivan.id);
        let (status, body) = get(format!("/api/slots?{}&from={day}&days=1", query(&who))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(starts(&body), expected(19));

        // Группа 180: последний старт 18:00.
        let who = format!(r#"{{"kind":"group","id":{}}}"#, group.id);
        let (status, body) = get(format!("/api/slots?{}&from={day}&days=1", query(&who))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(starts(&body), expected(18));

        // Без who — прежняя сетка до 20:00.
        let (status, body) = get(format!("/api/slots?from={day}&days=1")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(starts(&body), expected(20));
        // Неизвестный ученик — 404, как у чужого.
        let missing = r#"{"kind":"student","id":999}"#.to_string();
        assert_eq!(
            get(format!("/api/slots?{}&from={day}&days=1", query(&missing))).await,
            (StatusCode::NOT_FOUND, json!({"error": "Ученика нет в списке"})),
        );
        // Свой неактивный ученик существует: прежняя сетка по умолчанию.
        let inactive = format!(r#"{{"kind":"student","id":{}}}"#, petr.id);
        let (status, body) =
            get(format!("/api/slots?{}&from={day}&days=1", query(&inactive))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(starts(&body), expected(20));

        // Чужой ученик и группа — тот же 404, что у несуществующих.
        let other = second_tutor(&app).await;
        let b = state.db.scoped(other);
        let foreign_student = student(&b, 77, "Чужой").await;
        let foreign_group = b.upsert_group("Чужая").await.unwrap();
        for (kind, id, text) in [
            ("student", foreign_student.id, "Ученика нет в списке"),
            ("group", foreign_group.id, "Группы нет в списке"),
        ] {
            let raw = format!(r#"{{"kind":"{kind}","id":{id}}}"#);
            assert_eq!(
                get(format!("/api/slots?{}&from={day}&days=1", query(&raw))).await,
                (StatusCode::NOT_FOUND, json!({"error": text})),
                "{kind}"
            );
        }

        // Битый who — 400, не 500.
        let bad = (StatusCode::BAD_REQUEST, json!({"error": BAD}));
        for raw in ["not-json", "", r#"{"kind":"teacher","id":1}"#, r#"{"kind":"student"}"#] {
            assert_eq!(
                get(format!("/api/slots?{}&from={day}&days=1", query(raw))).await,
                bad,
                "{raw}"
            );
        }
    }

    #[tokio::test]
    async fn move_slots() {
        let app = testing::app("slots-move").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let lesson = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        book(state, Who::Student(petr.id), tomorrow(config, 12)).await;
        let day = tomorrow(config, 10).date();
        let router = &app.router;
        let get = |uri: String, id| async move {
            testing::call(router, Method::GET, &uri, id, None).await
        };

        let (status, body) = get(
            format!("/api/lessons/{lesson}/move/slots?from={day}&days=1"),
            Some(TUTOR_ID),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let found = starts(&body);
        assert_eq!(found.len(), 10);
        assert!(found.contains(&iso(tomorrow(config, 9))));
        assert!(found.contains(&iso(tomorrow(config, 11))));
        assert!(!found.contains(&iso(tomorrow(config, 10))));
        assert!(!found.contains(&iso(tomorrow(config, 12))));

        let (status, body) = get(
            format!("/api/lessons/{lesson}/move/slots?whole_series=true&from={day}&days=1"),
            Some(TUTOR_ID),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(starts(&body).len(), 10);

        assert_eq!(
            get(
                format!("/api/lessons/{lesson}/move/slots?whole_series=maybe"),
                Some(TUTOR_ID)
            )
            .await,
            (StatusCode::BAD_REQUEST, json!({"error": BAD}))
        );
        assert_eq!(
            get(
                format!("/api/lessons/{}/move/slots", lesson + 1000),
                Some(TUTOR_ID)
            )
            .await,
            (StatusCode::NOT_FOUND, json!({"error": "Урок не найден"}))
        );
        assert_eq!(
            get("/api/lessons/abc/move/slots".into(), Some(TUTOR_ID)).await,
            (StatusCode::BAD_REQUEST, json!({"error": BAD}))
        );
        assert_eq!(
            get(format!("/api/lessons/{lesson}/move/slots"), None).await,
            (StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))
        );
        state.db.cancel_lesson(lesson).await.unwrap();
        assert_eq!(
            get(format!("/api/lessons/{lesson}/move/slots"), Some(TUTOR_ID)).await,
            (StatusCode::CONFLICT, json!({"error": "Урок отменён"}))
        );
    }

    #[tokio::test]
    async fn move_slots_busy_flag() {
        let app = testing::app("slots-move-busy").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let lesson = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let other = book(state, Who::Student(petr.id), tomorrow(config, 12)).await;
        let day = tomorrow(config, 10).date();
        let router = &app.router;
        let get = |uri: String| async move {
            testing::call(router, Method::GET, &uri, Some(TUTOR_ID), None).await
        };

        let (status, plain) = get(format!(
            "/api/lessons/{lesson}/move/slots?from={day}&days=1"
        ))
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(plain["days"][0]["busy"], json!([]));

        let (status, body) = get(format!(
            "/api/lessons/{lesson}/move/slots?busy=true&from={day}&days=1"
        ))
        .await;
        assert_eq!(status, StatusCode::OK);
        // Свободная половина не изменилась: своё время и занятое чужое не предлагаются.
        assert_eq!(starts(&body), starts(&plain));
        assert!(!starts(&body).contains(&iso(tomorrow(config, 10))));
        assert!(!starts(&body).contains(&iso(tomorrow(config, 12))));
        assert_eq!(
            body["days"][0]["busy"],
            json!([{ "start": iso(tomorrow(config, 12)), "lesson_id": other, "title": "Пётр" }])
        );

        // Бронирование видит только пустой добавочный список.
        let (_, booking) = get(format!("/api/slots?from={day}&days=1")).await;
        assert!(
            booking["days"]
                .as_array()
                .unwrap()
                .iter()
                .all(|d| d["busy"] == json!([]))
        );

        // Групповой урок время блокирует, но в обмен не предлагается.
        let app = testing::app("slots-move-busy-group").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let own = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let group = state.db.upsert_group("Python").await.unwrap();
        book(state, Who::Group(group.id), tomorrow(config, 12)).await;
        let day = tomorrow(config, 10).date();
        let (status, body) = testing::call(
            &app.router,
            Method::GET,
            &format!("/api/lessons/{own}/move/slots?busy=true&from={day}&days=1"),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["days"][0]["busy"], json!([]));
        assert!(!starts(&body).contains(&iso(tomorrow(config, 12))));
    }
}
