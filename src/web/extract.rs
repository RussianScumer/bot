//! Извлечение параметров запроса с ответом об ошибке в JSON.
use super::error::ApiError;
use axum::{
    Json,
    extract::{FromRequest, FromRequestParts, Path, Query, Request},
    http::request::Parts,
};
use chrono::NaiveDate;
use serde::de::DeserializeOwned;

/// Ответ на запрос, который не удалось разобрать.
pub const BAD_REQUEST: &str = "Неверный запрос";

/// `Path<T>`, у которого отказ — JSON 400, а не текст axum.
pub struct ApiPath<T>(pub T);

impl<T, S> FromRequestParts<S> for ApiPath<T>
where
    T: DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Path::<T>::from_request_parts(parts, state).await {
            Ok(Path(value)) => Ok(ApiPath(value)),
            Err(_) => Err(ApiError::BadRequest(BAD_REQUEST.to_string())),
        }
    }
}

/// `Query<T>`, у которого отказ — JSON 400, а не текст axum.
pub struct ApiQuery<T>(pub T);

impl<T, S> FromRequestParts<S> for ApiQuery<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(ApiQuery(value)),
            Err(_) => Err(ApiError::BadRequest(BAD_REQUEST.to_string())),
        }
    }
}

/// `Json<T>`, у которого любой отказ (нет `content-type`, битый JSON, не та форма) — JSON 400.
pub struct ApiJson<T>(pub T);

impl<T, S> FromRequest<S> for ApiJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(ApiJson(value)),
            Err(_) => Err(ApiError::BadRequest(BAD_REQUEST.to_string())),
        }
    }
}

/// Присутствующий `null` — это `Some(None)`, а не `None`: иначе serde
/// не отличает «поля нет» от `null` (см. `PriceBody`, `LessonMinutesBody`).
pub(crate) fn double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    serde::Deserialize::deserialize(de).map(Some)
}

/// Насколько далеко от сегодняшнего дня можно спрашивать: дальше — 400, а не паника в арифметике дат.
pub const MAX_DATE_DISTANCE_DAYS: i64 = 3660;

pub fn near_date(today: NaiveDate, date: NaiveDate) -> Result<NaiveDate, ApiError> {
    if (date - today).num_days().abs() <= MAX_DATE_DISTANCE_DAYS {
        Ok(date)
    } else {
        Err(ApiError::BadRequest(BAD_REQUEST.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_date_bounds() {
        let today = NaiveDate::from_ymd_opt(2026, 11, 2).unwrap();
        let day = |n: i64| today + chrono::TimeDelta::days(n);
        assert_eq!(near_date(today, day(3660)).unwrap(), day(3660));
        assert_eq!(near_date(today, day(-3660)).unwrap(), day(-3660));
        assert!(near_date(today, day(3661)).is_err());
        assert!(near_date(today, day(-3661)).is_err());
        assert!(near_date(today, NaiveDate::MAX).is_err());
        assert!(near_date(today, NaiveDate::MIN).is_err());
    }
}
