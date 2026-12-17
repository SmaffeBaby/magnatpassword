use axum::{
    Json, Router,
    extract::{State, rejection::JsonRejection},
    routing::{delete, post, put},
};
use chrono::{NaiveDate, Utc};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{ApiResult, App, Error, auth::Account};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/notifications", delete(dismiss))
        .route("/api/notifications/read", post(read))
        .route("/api/notifications/settings", put(settings))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ids {
    ids: Vec<Uuid>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct All {
    all: bool,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Dismiss {
    Ids(Ids),
    All(All),
}

async fn patch(
    app: &App,
    user: Account,
    ids: Option<&[Uuid]>,
    values: Value,
    failure: &'static str,
) -> ApiResult<Json<Value>> {
    let mut request = app
        .request(Method::PATCH, "/rest/v1/app_notifications")
        .query(&[
            ("user_id", format!("eq.{}", user.id)),
            ("dismissed_at", "is.null".into()),
        ]);
    if let Some(ids) = ids {
        let ids = ids
            .iter()
            .map(Uuid::to_string)
            .collect::<Vec<_>>()
            .join(",");
        request = request.query(&[("id", format!("in.({ids})"))]);
    }
    request
        .json(&values)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::unavailable(failure))?;
    Ok(Json(json!({"ok": true})))
}

async fn dismiss(
    State(app): State<App>,
    user: Account,
    body: Result<Json<Dismiss>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(body) = body.map_err(|_| Error::invalid())?;
    let ids = match &body {
        Dismiss::Ids(body) if (1..=100).contains(&body.ids.len()) => Some(body.ids.as_slice()),
        Dismiss::All(body) if body.all => None,
        _ => return Err(Error::invalid()),
    };
    patch(
        &app,
        user,
        ids,
        json!({
            "dismissed_at": Utc::now().to_rfc3339(), "title": "", "message": "",
            "vault_id": null, "entry_id": null, "field_id": null
        }),
        "Не удалось очистить уведомления",
    )
    .await
}

async fn read(
    State(app): State<App>,
    user: Account,
    body: Result<Json<Ids>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(body) = body.map_err(|_| Error::invalid())?;
    if body.ids.len() > 100 {
        return Err(Error::invalid());
    }
    if body.ids.is_empty() {
        return Ok(Json(json!({"ok": true})));
    }
    patch(
        &app,
        user,
        Some(&body.ids),
        json!({"read_at": Utc::now().to_rfc3339()}),
        "Notifications unavailable",
    )
    .await
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Settings {
    lead_days: Vec<u16>,
    repeat_every_days: u16,
    custom_dates: Vec<String>,
    shared_changes: bool,
    #[serde(default = "yes")]
    meeting_room: bool,
    subscriptions: bool,
    #[serde(default = "yes")]
    push_enabled: bool,
}
fn yes() -> bool {
    true
}

async fn settings(
    State(app): State<App>,
    user: Account,
    body: Result<Json<Settings>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(mut settings) = body.map_err(|_| Error::invalid())?;
    if settings.lead_days.len() > 12
        || settings.lead_days.iter().any(|days| *days > 3650)
        || settings.repeat_every_days > 365
        || settings.custom_dates.len() > 12
        || settings.custom_dates.iter().any(|value| {
            value.len() != 10
                || value.starts_with("0000")
                || !NaiveDate::parse_from_str(value, "%Y-%m-%d")
                    .is_ok_and(|date| date.to_string() == *value)
        })
    {
        return Err(Error::invalid());
    }
    settings.lead_days.sort_unstable_by(|a, b| b.cmp(a));
    settings.lead_days.dedup();
    app.request(Method::POST, "/rest/v1/notification_preferences").header("Prefer", "resolution=merge-duplicates")
        .json(&json!({"user_id": user.id, "settings": settings, "updated_at": Utc::now().to_rfc3339()}))
        .send().await.and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::unavailable("Notifications unavailable"))?;
    Ok(Json(json!({"settings": settings})))
}
