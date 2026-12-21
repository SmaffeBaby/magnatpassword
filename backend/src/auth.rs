use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use axum::{
    Json,
    extract::{ConnectInfo, FromRequestParts},
    http::{Method as HttpMethod, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::{ApiResult, App, Error, read};

pub(crate) struct Account {
    pub(crate) id: Uuid,
    pub(crate) session: Uuid,
    email: Option<String>,
    pub(crate) light_brand: bool,
}

#[derive(Deserialize)]
struct Identity {
    id: Uuid,
    email: Option<String>,
    #[serde(default)]
    user_metadata: serde_json::Value,
}

#[derive(Deserialize)]
struct Claims {
    session_id: Uuid,
}

pub(crate) enum Rejection {
    Api(Error),
    Quota(i64),
}

impl From<Error> for Rejection {
    fn from(error: Error) -> Self {
        Self::Api(error)
    }
}

impl IntoResponse for Rejection {
    fn into_response(self) -> Response {
        match self {
            Self::Api(error) => error.into_response(),
            Self::Quota(seconds) => (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, seconds.to_string())],
                Json(json!({
                    "statusCode": 429,
                    "statusMessage": "Too Many Requests",
                    "message": format!("Слишком много запросов. Повторите через {seconds} сек."),
                    "data": { "retryAfterSeconds": seconds }
                })),
            )
                .into_response(),
        }
    }
}

pub(crate) async fn limit(app: &App, bucket: &str, max: u32) -> Result<(), Rejection> {
    let key = format!("magnat:v1:budget:{bucket}");
    let mut redis = app.redis.clone();
    let mut cmd = redis::cmd("EVAL");
    cmd.arg(
        r#"
        local count = tonumber(redis.call('GET', KEYS[1]) or '0')
        if count >= tonumber(ARGV[1]) then
          return redis.call('PTTL', KEYS[1])
        end
        if redis.call('INCR', KEYS[1]) == 1 then
          redis.call('PEXPIRE', KEYS[1], 60000)
        end
        return -1
    "#,
    )
    .arg(1)
    .arg(key)
    .arg(max);
    let remaining: i64 = tokio::time::timeout(Duration::from_secs(1), cmd.query_async(&mut redis))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| Error::unavailable("Не удалось проверить лимит запросов."))?;
    if remaining >= 0 {
        return Err(Rejection::Quota(((remaining + 999) / 1000).max(1)));
    }
    Ok(())
}

pub(crate) fn peer_address(parts: &Parts) -> String {
    // The internal gateway overwrites this header with its observed peer address.
    let ip = parts
        .headers
        .get("x-magnat-peer-ip")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<IpAddr>().ok())
        .or_else(|| {
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|peer| peer.0.ip())
        });
    ip.map_or_else(|| "unknown".to_owned(), |ip| ip.to_string())
}

fn session_id(token: &str) -> ApiResult<Uuid> {
    let claims = token
        .split('.')
        .nth(1)
        .and_then(|part| URL_SAFE_NO_PAD.decode(part).ok())
        .and_then(|bytes| serde_json::from_slice::<Claims>(&bytes).ok());
    claims.map(|claim| claim.session_id).ok_or_else(expired)
}

fn expired() -> Error {
    Error(StatusCode::UNAUTHORIZED, "Сессия завершена. Войдите снова.")
}

impl FromRequestParts<App> for Account {
    type Rejection = Rejection;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Rejection> {
        let peer = peer_address(parts);
        limit(app, &format!("ingress:{peer}"), 12000).await?;

        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split_once(' '))
            .filter(|(scheme, token)| {
                scheme.eq_ignore_ascii_case("bearer")
                    && !token.is_empty()
                    && !token.chars().any(char::is_whitespace)
            })
            .map(|(_, token)| token);
        let Some(token) = token else {
            limit(app, &format!("invalid:{peer}"), 60).await?;
            return Err(Error(StatusCode::UNAUTHORIZED, "Войдите в аккаунт").into());
        };

        let user = read::<Identity>(
            app.http
                .get(app.supabase.join("/auth/v1/user").unwrap())
                .header("apikey", &app.service_key)
                .bearer_auth(token),
        )
        .await;
        let Ok(user) = user else {
            limit(app, &format!("invalid:{peer}"), 60).await?;
            return Err(expired().into());
        };

        let session = session_id(token)?;
        let active: bool = read(
            app.request(Method::POST, "/rest/v1/rpc/account_session_active")
                .json(&json!({ "p_actor": user.id, "p_session": session })),
        )
        .await
        .map_err(|_| Error::unavailable("Не удалось проверить сессию устройства."))?;
        if !active {
            return Err(Error(
                StatusCode::UNAUTHORIZED,
                "Доступ с этого устройства завершён. Войдите снова.",
            )
            .into());
        }

        let resource = parts.uri.path().split('/').nth(2).unwrap_or("api");
        let (mode, max) = if matches!(parts.method, HttpMethod::GET | HttpMethod::HEAD) {
            (
                "read",
                match resource {
                    "personal-vault" => 60,
                    "projects" | "kaban" => 600,
                    _ => 180,
                },
            )
        } else {
            ("write", 120)
        };
        limit(app, &format!("account:{}:{mode}:{resource}", user.id), max).await?;
        Ok(Self {
            id: user.id,
            session,
            email: user.email,
            light_brand: user.user_metadata["account_brand"] == "light",
        })
    }
}

pub(crate) struct Admin(pub(crate) Account);

impl FromRequestParts<App> for Admin {
    type Rejection = Rejection;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Rejection> {
        let user = Account::from_request_parts(parts, app).await?;
        let rows: Vec<Identity> = read(app.request(Method::GET, "/rest/v1/site_admins").query(&[
            ("select", "id:user_id".to_owned()),
            ("user_id", format!("eq.{}", user.id)),
        ]))
        .await
        .map_err(|_| Error::unavailable("Unable to verify access"))?;
        if rows.is_empty() {
            return Err(Error(StatusCode::FORBIDDEN, "Administrator access required").into());
        }
        Ok(Self(user))
    }
}

pub(crate) async fn admin_me(Admin(user): Admin) -> Json<serde_json::Value> {
    let mut value = json!({ "id": user.id });
    if let Some(email) = user.email {
        value["email"] = json!(email);
    }
    Json(value)
}
