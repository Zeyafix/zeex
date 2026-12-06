use std::net::SocketAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::{Body, Bytes};
use axum::response::Response;
use http::header::{AUTHORIZATION, CONTENT_TYPE, HOST, ORIGIN};
use http::{HeaderMap, HeaderValue, StatusCode};
use serde::{Deserialize, Serialize};
use zeex_core::TransportSecurityMode;

use crate::api::ApiEnvelope;
use crate::server::budget::{BudgetedBody, ResponseBudgetPermit, ResponseMemoryBudget};
use crate::transport::{PerimeterPolicy, PerimeterViolation};

pub const WS_BINDING_HEADER_NAME: &str = "x-zeex-ws-binding";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConnectionContext {
    pub(crate) transport_mode: TransportSecurityMode,
    pub(crate) peer_addr: SocketAddr,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiErrorResponse {
    pub code: String,
    pub message: String,
}

pub(crate) fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

pub(crate) fn validate_request_perimeter(
    headers: &HeaderMap,
    policy: &PerimeterPolicy,
    transport_mode: TransportSecurityMode,
) -> Result<(), PerimeterViolation> {
    let mut host_values = headers.get_all(HOST).iter();
    let Some(first_host) = host_values.next() else {
        return Err(PerimeterViolation::MissingHostHeader);
    };
    if host_values.next().is_some() {
        return Err(PerimeterViolation::InvalidHostHeader {
            header: String::from("<multiple>"),
        });
    }
    let host = first_host
        .to_str()
        .map_err(|_| PerimeterViolation::InvalidHostHeader {
            header: String::from("<non-utf8>"),
        })?;

    let mut origin_values = headers.get_all(ORIGIN).iter();
    let origin = match (origin_values.next(), origin_values.next()) {
        (None, _) => None,
        (Some(_), Some(_)) => {
            return Err(PerimeterViolation::InvalidOriginHeader {
                header: String::from("<multiple>"),
            });
        }
        (Some(value), None) => {
            let parsed = value
                .to_str()
                .map_err(|_| PerimeterViolation::InvalidOriginHeader {
                    header: String::from("<non-utf8>"),
                })?;
            Some(parsed)
        }
    };

    policy.validate_request_headers(Some(host), origin, transport_mode)
}

pub(crate) fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let raw = first.to_str().ok()?;
    let (scheme, token) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    if token.is_empty() || token.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return None;
    }
    Some(token)
}

pub(crate) fn extract_ws_binding_token(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(WS_BINDING_HEADER_NAME).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let token = first.to_str().ok()?;
    if token.is_empty() || token.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return None;
    }
    Some(token)
}

pub(crate) fn json_envelope_response<T: Serialize>(status: StatusCode, payload: T) -> Response {
    let envelope = ApiEnvelope::new(payload);
    let body = serde_json::to_vec(&envelope).map_or_else(
        |_| Body::from("{\"data\":{\"code\":\"serialization_error\"}}"),
        Body::from,
    );
    let mut response = Response::new(body);
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

pub(crate) fn budgeted_json_envelope_response<T: Serialize>(
    budget: &ResponseMemoryBudget,
    reserved_permit: Option<ResponseBudgetPermit>,
    status: StatusCode,
    payload: T,
) -> Response {
    let envelope = ApiEnvelope::new(payload);
    let Ok(serialized) = serde_json::to_vec(&envelope) else {
        return json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "serialization_error",
            String::from("failed to serialize JSON response"),
        );
    };
    let actual_len = serialized.len();
    let permit = if let Some(mut existing) = reserved_permit {
        if !existing.adjust_to_bytes(budget, actual_len) {
            return memory_budget_exhausted_response();
        }
        existing
    } else {
        let Some(acquired) = budget.try_acquire_bytes(actual_len) else {
            return memory_budget_exhausted_response();
        };
        acquired
    };
    let budgeted_body = BudgetedBody::new(Bytes::from(serialized), permit);
    let mut response = Response::new(Body::new(budgeted_body));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

pub(crate) fn memory_budget_exhausted_response() -> Response {
    json_error_response(
        StatusCode::SERVICE_UNAVAILABLE,
        "memory_budget_exhausted",
        String::from("in-flight HTTP response memory budget exhausted; retry shortly"),
    )
}

pub(crate) fn json_error_response(status: StatusCode, code: &str, message: String) -> Response {
    json_envelope_response(
        status,
        ApiErrorResponse {
            code: code.to_owned(),
            message,
        },
    )
}
