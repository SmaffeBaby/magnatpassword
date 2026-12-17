use axum::{
    Json, Router,
    extract::{FromRequestParts, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header, request::Parts},
    routing::post,
};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    ApiResult, App, Error,
    auth::{Account, Rejection, limit, peer_address},
    crypto::random,
    devices::fallback,
    read,
};

const TABLE: &str = "/rest/v1/qr_login_requests";

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/auth/qr/create", post(create))
        .route("/api/auth/qr/inspect", post(inspect))
        .route("/api/auth/qr/approve", post(approve))
        .route("/api/auth/qr/poll", post(poll))
        .route("/api/auth/qr/claim", post(claim))
}

struct Budget;
impl FromRequestParts<App> for Budget {
    type Rejection = Rejection;
    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Rejection> {
        let (action, max) = match parts.uri.path().rsplit('/').next() {
            Some("create") => ("create", 20),
            Some("poll" | "claim") => ("poll", 600),
            _ => ("scan", 120),
        };
        limit(app, &format!("qr:{action}:{}", peer_address(parts)), max).await?;
        Ok(Self)
    }
}

fn expired() -> Error {
    Error(
        StatusCode::GONE,
        "QR-код истёк или уже использован. Обновите его на компьютере.",
    )
}

fn hash(proof: &str) -> ApiResult<String> {
    if proof.len() != 64
        || !proof
            .bytes()
            .all(|value| matches!(value, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(Error::invalid());
    }
    Ok(format!("{:x}", Sha256::digest(proof.as_bytes())))
}

fn secret() -> ApiResult<String> {
    let bytes = random::<32>().map_err(|_| Error::unavailable("Не удалось создать QR-код."))?;
    use std::fmt::Write;
    let mut token = String::with_capacity(64);
    for byte in bytes {
        write!(token, "{byte:02x}").expect("writing to a string");
    }
    Ok(token)
}

fn code() -> ApiResult<String> {
    // Rejection sampling preserves an equal probability for all six-digit codes.
    const RANGE: u32 = 900_000;
    loop {
        let sample = u32::from_ne_bytes(
            random().map_err(|_| Error::unavailable("Не удалось создать QR-код."))?,
        );
        if sample < u32::MAX - u32::MAX % RANGE {
            return Ok((100_000 + sample % RANGE).to_string());
        }
    }
}

fn origin(value: &str) -> Option<String> {
    let url = Url::parse(value).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none())
    .then(|| url.origin().ascii_serialization())
}

async fn create(State(app): State<App>, _: Budget, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let configured = headers
        .get("x-magnat-configured-origin")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .or(app.server_origin.as_deref());
    let origin = configured
        .map(|value| {
            origin(value)
                .ok_or_else(|| Error::unavailable("Не настроен адрес сервера для QR-входа."))
        })
        .transpose()?;
    let now = Utc::now();
    app.request(Method::DELETE, TABLE)
        .query(&[("expires_at", format!("lt.{}", now.to_rfc3339()))])
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::unavailable("Вход по QR временно недоступен."))?;

    let id = Uuid::new_v4();
    let token = secret()?;
    let secret = self::secret()?;
    let code = code()?;
    let agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let (platform, browser) = fallback(agent);
    let expires = (now + TimeDelta::minutes(2)).to_rfc3339_opts(SecondsFormat::Millis, true);
    app.request(Method::POST, TABLE).json(&json!({
        "id": id, "scan_hash": hash(&token)?, "browser_hash": hash(&secret)?,
        "verification_code": code, "device_label": format!("{browser} · {platform}"), "expires_at": expires
    })).send().await.and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::unavailable("Не удалось создать QR-код."))?;
    let mut response =
        json!({ "id": id, "token": token, "secret": secret, "code": code, "expiresAt": expires });
    if let Some(origin) = origin {
        response["origin"] = json!(origin);
    }
    Ok(Json(response))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scan {
    token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    token: String,
    approve: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Browser {
    id: Uuid,
    secret: String,
}

#[derive(Deserialize)]
struct Inspection {
    verification_code: String,
    device_label: String,
    expires_at: String,
    state: String,
}

#[derive(Deserialize)]
struct Status {
    state: String,
    expires_at: DateTime<Utc>,
}

#[derive(Deserialize)]
struct Claim {
    approved_user_id: Option<Uuid>,
}

async fn inspect(
    State(app): State<App>,
    _: Budget,
    body: Result<Json<Scan>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(body) = body.map_err(|_| Error::invalid())?;
    let rows: Vec<Inspection> = read(app.request(Method::GET, TABLE).query(&[
        (
            "select",
            "verification_code,device_label,expires_at,state".into(),
        ),
        ("scan_hash", format!("eq.{}", hash(&body.token)?)),
        ("expires_at", format!("gt.{}", Utc::now().to_rfc3339())),
    ]))
    .await
    .map_err(|_| Error::unavailable("Не удалось проверить QR-код."))?;
    let row = rows
        .first()
        .filter(|row| row.state == "pending")
        .ok_or_else(expired)?;
    Ok(Json(
        json!({"code": row.verification_code, "device": row.device_label, "expiresAt": row.expires_at}),
    ))
}

async fn approve(
    State(app): State<App>,
    _: Budget,
    user: Account,
    body: Result<Json<Decision>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(body) = body.map_err(|_| Error::invalid())?;
    let rows: Vec<Value> = read(
        app.request(Method::PATCH, TABLE)
            .query(&[
                ("select", "id".into()),
                ("scan_hash", format!("eq.{}", hash(&body.token)?)),
                ("state", "eq.pending".into()),
                ("expires_at", format!("gt.{}", Utc::now().to_rfc3339())),
            ])
            .header("Prefer", "return=representation")
            .json(&json!({
                "state": if body.approve { "approved" } else { "rejected" },
                "approved_user_id": body.approve.then_some(user.id)
            })),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось подтвердить вход."))?;
    if rows.is_empty() {
        return Err(expired());
    }
    Ok(Json(json!({"ok": true})))
}

async fn poll(
    State(app): State<App>,
    _: Budget,
    body: Result<Json<Browser>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(body) = body.map_err(|_| Error::invalid())?;
    let rows: Vec<Status> = read(app.request(Method::GET, TABLE).query(&[
        ("select", "state,expires_at".into()),
        ("id", format!("eq.{}", body.id)),
        ("browser_hash", format!("eq.{}", hash(&body.secret)?)),
    ]))
    .await
    .map_err(|_| Error::unavailable("Не удалось проверить подтверждение."))?;
    let row = rows
        .first()
        .filter(|row| row.expires_at > Utc::now())
        .ok_or_else(expired)?;
    Ok(Json(json!({"state": row.state})))
}

#[derive(Deserialize)]
struct Email {
    email: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AuthUser {
    Wrapped { user: Email },
    Direct(Email),
}

#[derive(Deserialize)]
struct Link {
    id: Uuid,
    hashed_token: String,
}

#[derive(Deserialize)]
struct UserId {
    id: Uuid,
}

#[derive(Deserialize)]
struct Session {
    access_token: String,
    refresh_token: String,
    user: UserId,
}

async fn claim(
    State(app): State<App>,
    _: Budget,
    body: Result<Json<Browser>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(body) = body.map_err(|_| Error::invalid())?;
    let rows: Vec<Claim> = read(
        app.request(Method::PATCH, TABLE)
            .query(&[
                ("select", "approved_user_id".into()),
                ("id", format!("eq.{}", body.id)),
                ("browser_hash", format!("eq.{}", hash(&body.secret)?)),
                ("state", "eq.approved".into()),
                ("expires_at", format!("gt.{}", Utc::now().to_rfc3339())),
            ])
            .header("Prefer", "return=representation")
            .json(&json!({ "state": "consumed" })),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось завершить вход."))?;
    let user = rows
        .first()
        .and_then(|row| row.approved_user_id)
        .ok_or_else(expired)?;

    let account: AuthUser = read(app.request(Method::GET, &format!("/auth/v1/admin/users/{user}")))
        .await
        .map_err(|_| expired())?;
    let (AuthUser::Wrapped { user: email } | AuthUser::Direct(email)) = account;
    let unavailable = || Error::unavailable("Не удалось создать сессию. Обновите QR-код.");
    let link: Link = read(
        app.request(Method::POST, "/auth/v1/admin/generate_link")
            .json(&json!({"type": "magiclink", "email": email.email})),
    )
    .await
    .map_err(|_| unavailable())?;
    if link.id != user || link.hashed_token.is_empty() {
        return Err(unavailable());
    }
    let session: Session = read(
        app.request(Method::POST, "/auth/v1/verify")
            .json(&json!({ "type": "email", "token_hash": link.hashed_token })),
    )
    .await
    .map_err(|_| unavailable())?;
    if session.user.id != user
        || session.access_token.is_empty()
        || session.refresh_token.is_empty()
    {
        return Err(unavailable());
    }
    Ok(Json(
        json!({"access_token": session.access_token, "refresh_token": session.refresh_token}),
    ))
}
