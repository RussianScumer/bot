//! Извлечение параметров запроса с ответом об ошибке в JSON.
use super::error::ApiError;
use axum::{
    extract::{FromRequestParts, Path},
    http::request::Parts,
};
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
