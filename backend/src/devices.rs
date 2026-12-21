use axum::{
    Json,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{ApiResult, App, Error, auth::Account, profile::access, read};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    id: Uuid,
    kind: Option<String>,
    platform: Option<String>,
    browser: Option<String>,
    user_agent: Option<String>,
    created_at: String,
    last_seen: String,
}

pub(crate) fn fallback(agent: &str) -> (&'static str, &'static str) {
    let agent = agent
        .chars()
        .take(2000)
        .collect::<String>()
        .to_ascii_lowercase();
    let platform = if agent.contains("android") {
        "Android"
    } else if ["iphone", "ipad", "ipod"]
        .iter()
        .any(|name| agent.contains(name))
    {
        "iOS"
    } else if agent.contains("windows") {
        "Windows"
    } else if agent.contains("mac") {
        "macOS"
    } else if agent.contains("linux") {
        "Linux"
    } else {
        "Неизвестное устройство"
    };
    let browser = if agent.contains("edg/") {
        "Edge"
    } else if agent.contains("opr/") {
        "Opera"
    } else if agent.contains("firefox") || agent.contains("fxios") {
        "Firefox"
    } else if agent.contains("chrome") || agent.contains("crios") {
        "Chrome"
    } else if agent.contains("safari") {
        "Safari"
    } else {
        "Браузер"
    };
    (platform, browser)
}

pub(crate) async fn list(State(app): State<App>, user: Account) -> ApiResult<Json<Vec<Value>>> {
    let devices: Vec<Device> = read(
        app.request(Method::POST, "/rest/v1/rpc/account_device_list")
            .json(&json!({ "p_actor": user.id })),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось загрузить устройства."))?;
    Ok(Json(devices.into_iter().map(|device| {
        let (platform, browser) = fallback(device.user_agent.as_deref().unwrap_or_default());
        json!({
            "id": device.id,
            "kind": if device.kind.as_deref() == Some("app") { "app" } else { "web" },
            "platform": device.platform.as_deref().filter(|name| !name.is_empty()).unwrap_or(platform),
            "browser": device.browser.as_deref().filter(|name| !name.is_empty()).unwrap_or(browser),
            "createdAt": device.created_at,
            "lastSeen": device.last_seen,
            "current": device.id == user.session
        })
    }).collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Touch {
    kind: String,
    platform: String,
    browser: String,
}

pub(crate) async fn touch(
    State(app): State<App>,
    user: Account,
    body: Result<Json<Touch>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(body) = body.map_err(|_| Error::invalid())?;
    let platform = body.platform.trim();
    let browser = body.browser.trim();
    if !matches!(body.kind.as_str(), "web" | "app")
        || !(1..=80).contains(&platform.encode_utf16().count())
        || !(1..=80).contains(&browser.encode_utf16().count())
    {
        return Err(Error::invalid());
    }
    let active: bool = read(
        app.request(Method::POST, "/rest/v1/rpc/account_device_touch")
            .json(&json!({
                "p_actor": user.id, "p_session": user.session, "p_kind": body.kind,
                "p_platform": platform, "p_browser": browser
            })),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось обновить устройство."))?;
    if !active {
        return Err(expired());
    }
    let Json(settings) = access(&app, &user).await?;
    Ok(Json(json!({ "ok": true, "accessSettings": settings })))
}

fn expired() -> Error {
    Error(StatusCode::UNAUTHORIZED, "Сессия устройства завершена.")
}

pub(crate) async fn revoke(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = Uuid::parse_str(&id)
        .ok()
        .filter(|uuid| uuid.to_string().eq_ignore_ascii_case(&id))
        .ok_or(Error(StatusCode::BAD_REQUEST, "Некорректное устройство."))?;
    let revoked: bool = read(
        app.request(Method::POST, "/rest/v1/rpc/account_device_revoke")
            .json(&json!({ "p_actor": user.id, "p_session": id })),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось завершить сеанс устройства."))?;
    if !revoked {
        return Err(Error(StatusCode::NOT_FOUND, "Устройство не найдено."));
    }
    Ok(Json(json!({ "ok": true, "current": id == user.session })))
}

pub(crate) async fn revoke_others(State(app): State<App>, user: Account) -> ApiResult<Json<Value>> {
    let revoked: Option<i64> = read(
        app.request(Method::POST, "/rest/v1/rpc/account_device_revoke_others")
            .json(&json!({ "p_actor": user.id, "p_current_session": user.session })),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось выйти с других устройств."))?;
    Ok(Json(json!({ "revoked": revoked.ok_or_else(expired)? })))
}
