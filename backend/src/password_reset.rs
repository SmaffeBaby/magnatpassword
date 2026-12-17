use axum::{
    Json, Router,
    extract::{FromRequestParts, State, rejection::JsonRejection},
    http::{StatusCode, request::Parts},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    ApiResult, App, Error,
    auth::{Admin, Rejection, limit, peer_address},
    brand::EMAIL,
    crypto::{Encrypted, random},
    read,
};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/auth/password-reset/request", post(request))
        .route("/api/auth/password-reset/verify", post(verify))
        .route("/api/auth/password-reset/complete", post(complete))
        .route("/api/admin/password-resets", get(inbox))
}

struct Budget;
impl FromRequestParts<App> for Budget {
    type Rejection = Rejection;
    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Rejection> {
        let (action, max) = if parts.uri.path().ends_with("/request") {
            ("request", 30)
        } else {
            ("verify", 60)
        };
        limit(
            app,
            &format!("password-reset:{action}:{}", peer_address(parts)),
            max,
        )
        .await?;
        Ok(Self)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    email: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    email: String,
    code: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Completion {
    email: String,
    code: String,
    password: String,
}

fn email(value: &str) -> Option<String> {
    let normalized = value.trim().to_lowercase();
    (normalized.len() <= 254 && EMAIL.is_match(&normalized)).then_some(normalized)
}

fn unavailable() -> Error {
    Error::unavailable("Сброс пароля временно недоступен. Повторите позже.")
}

async fn request(
    State(app): State<App>,
    _: Budget,
    body: Result<Json<Request>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let invalid = || Error(StatusCode::BAD_REQUEST, "Укажите корректный email.");
    let Json(body) = body.map_err(|_| invalid())?;
    let email = email(&body.email).ok_or_else(invalid)?;
    let code = URL_SAFE_NO_PAD.encode(random::<16>().map_err(|_| unavailable())?);
    let hash = format!("{:x}", Sha256::digest(code.as_bytes()));
    let sealed = app.seal(&code, &format!("password-reset:{hash}"), 1)?;
    app.request(Method::POST, "/rest/v1/rpc/password_reset_request")
        .json(&json!({ "p_email": email, "p_code_hash": hash, "p_sealed_code": sealed }))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| unavailable())?;
    Ok(Json(json!({"ok": true})))
}

async fn verify(
    State(app): State<App>,
    _: Budget,
    body: Result<Json<Proof>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let invalid = || Error(StatusCode::BAD_REQUEST, "Проверьте email и код сброса.");
    let Json(body) = body.map_err(|_| invalid())?;
    apply(&app, &body.email, &body.code, None, invalid()).await
}

async fn complete(
    State(app): State<App>,
    _: Budget,
    body: Result<Json<Completion>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let invalid = || {
        Error(
            StatusCode::BAD_REQUEST,
            "Проверьте код и длину нового пароля.",
        )
    };
    let Json(body) = body.map_err(|_| invalid())?;
    if body.password.chars().count() < 12
        || body.password.len() > 72
        || body.password.contains('\0')
    {
        return Err(invalid());
    }
    apply(
        &app,
        &body.email,
        &body.code,
        Some(&body.password),
        invalid(),
    )
    .await
}

async fn apply(
    app: &App,
    address: &str,
    proof: &str,
    password: Option<&str>,
    invalid: Error,
) -> ApiResult<Json<Value>> {
    let code = proof.trim();
    let address = email(address).filter(|_| {
        code.len() == 22
            && code
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    });
    let email = address.ok_or(invalid)?;
    let hash = format!("{:x}", Sha256::digest(code.as_bytes()));
    let accepted: bool = read(
        app.request(Method::POST, "/rest/v1/rpc/password_reset_apply")
            .json(&json!({ "p_email": email, "p_code_hash": hash, "p_password": password })),
    )
    .await
    .map_err(|_| unavailable())?;
    if !accepted {
        return Err(Error(
            StatusCode::GONE,
            "Код неверный, истёк или уже использован.",
        ));
    }
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct Message {
    email: String,
    code_hash: String,
    sealed_code: Encrypted,
    created_at: String,
    expires_at: String,
}

async fn inbox(State(app): State<App>, _: Admin) -> ApiResult<Json<Vec<Value>>> {
    let messages: Vec<Message> = read(
        app.request(Method::POST, "/rest/v1/rpc/password_reset_inbox")
            .json(&json!({})),
    )
    .await
    .map_err(|_| unavailable())?;
    let values = messages.into_iter().map(|message| {
        let code: String = app.open(message.sealed_code, &format!("password-reset:{}", message.code_hash), 1)?;
        Ok(json!({ "email": message.email, "code": code, "createdAt": message.created_at, "expiresAt": message.expires_at }))
    }).collect::<ApiResult<Vec<_>>>()?;
    Ok(Json(values))
}
