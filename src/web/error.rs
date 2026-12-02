//! Ошибки API: всегда JSON `{"error": "<текст по-русски>"}`.
use crate::service::Refusal;
use axum::{
    Json,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;

#[derive(Debug)]
pub enum ApiError {
    /// 400: запрос разобрать нельзя.
    BadRequest(String),
    /// 401: нет, неверная или просроченная подпись.
    Unauthorized(&'static str),
    /// 403: роль не подходит.
    Forbidden(&'static str),
    /// 404 / 409 / 422: отказ сервиса.
    Refused(Refusal),
    /// 429: слишком много попыток; retry_after — секунды до заголовка Retry-After.
    TooManyRequests { text: String, retry_after: i64 },
    /// 500: сбой инфраструктуры, подробности только в лог.
    Internal(anyhow::Error),
}

impl ApiError {
    pub fn status(&self) -> StatusCode {
        match self {
            ApiError::BadRequest(_) => StatusCode::BAD_REQUEST,
            ApiError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            ApiError::Forbidden(_) => StatusCode::FORBIDDEN,
            ApiError::Refused(Refusal::NotFound(_)) => StatusCode::NOT_FOUND,
            ApiError::Refused(Refusal::Locked(_) | Refusal::Changed) => StatusCode::CONFLICT,
            ApiError::Refused(Refusal::Invalid(_)) => StatusCode::UNPROCESSABLE_ENTITY,
            ApiError::TooManyRequests { .. } => StatusCode::TOO_MANY_REQUESTS,
            ApiError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        match self {
            ApiError::TooManyRequests { text, retry_after } => (
                status,
                [(header::RETRY_AFTER, retry_after.to_string())],
                Json(json!({ "error": text })),
            )
                .into_response(),
            other => {
                let text = match other {
                    ApiError::BadRequest(text) => text,
                    ApiError::Unauthorized(text) | ApiError::Forbidden(text) => text.to_string(),
                    ApiError::Refused(refusal) => refusal.text(),
                    ApiError::TooManyRequests { .. } => unreachable!(),
                    ApiError::Internal(err) => {
                        log::error!("Сбой в веб-запросе: {err:#}");
                        "Внутренняя ошибка".to_string()
                    }
                };
                (status, Json(json!({ "error": text }))).into_response()
            }
        }
    }
}

impl From<Refusal> for ApiError {
    fn from(refusal: Refusal) -> Self {
        ApiError::Refused(refusal)
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(err: anyhow::Error) -> Self {
        ApiError::Internal(err)
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(err: serde_json::Error) -> Self {
        ApiError::Internal(err.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[tokio::test]
    async fn statuses_and_bodies() {
        let cases = [
            (ApiError::BadRequest("плохо".into()), 400, "плохо"),
            (ApiError::Unauthorized("нет подписи"), 401, "нет подписи"),
            (ApiError::Forbidden("нельзя"), 403, "нельзя"),
            (ApiError::from(Refusal::NotFound("нет")), 404, "нет"),
            (
                ApiError::from(Refusal::Locked("Урок отменён")),
                409,
                "Урок отменён",
            ),
            (
                ApiError::from(Refusal::Changed),
                409,
                "Пока вы выбирали, часть времени заняли",
            ),
            (
                ApiError::from(Refusal::Invalid("не так".into())),
                422,
                "не так",
            ),
            (
                ApiError::from(anyhow::anyhow!("секрет базы")),
                500,
                "Внутренняя ошибка",
            ),
        ];
        for (error, status, text) in cases {
            let response = error.into_response();
            assert_eq!(response.status().as_u16(), status);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body, json!({ "error": text }));
        }
    }

    #[tokio::test]
    async fn too_many_requests_has_retry_after() {
        let response = ApiError::TooManyRequests {
            text: "Слишком много попыток".to_string(),
            retry_after: 42,
        }
        .into_response();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()[header::RETRY_AFTER], "42");
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body, json!({ "error": "Слишком много попыток" }));
    }
}
