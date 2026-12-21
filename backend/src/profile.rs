use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
};
use chrono::Utc;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{ApiResult, App, Error, auth::Account, read};

const HOME_APPS: [&str; 10] = [
    "passwords",
    "finances",
    "relationships",
    "projects",
    "spaces",
    "team",
    "kaban",
    "contracts",
    "meeting-room",
    "applications",
];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Layout {
    version: u8,
    rows: Vec<Row>,
    hidden: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Row {
    align: Alignment,
    cards: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Alignment {
    Left,
    Center,
    Right,
}

impl Layout {
    fn valid(&self) -> bool {
        let ids: Vec<_> = self
            .rows
            .iter()
            .flat_map(|row| &row.cards)
            .chain(&self.hidden)
            .collect();
        self.version == 1
            && self.rows.iter().all(|row| !row.cards.is_empty())
            && ids.len() == HOME_APPS.len()
            && HOME_APPS
                .iter()
                .all(|expected| ids.iter().any(|id| id.as_str() == *expected))
    }
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            version: 1,
            rows: vec![Row {
                align: Alignment::Center,
                cards: HOME_APPS.map(str::to_owned).into(),
            }],
            hidden: vec![],
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LayoutResponse {
    layout: Layout,
    revision: i32,
}

pub(crate) async fn get_layout(
    State(app): State<App>,
    user: Account,
) -> ApiResult<Json<LayoutResponse>> {
    let rows: Vec<LayoutResponse> = read(
        app.request(Method::GET, "/rest/v1/account_home_layouts")
            .query(&[
                ("select", "layout,revision".into()),
                ("user_id", format!("eq.{}", user.id)),
            ]),
    )
    .await
    .map_err(|error| {
        if error.is_decode() {
            Error::unavailable("Не удалось прочитать настройки главной страницы.")
        } else {
            Error::unavailable("Не удалось загрузить настройки главной страницы.")
        }
    })?;
    let saved = rows.into_iter().next().unwrap_or(LayoutResponse {
        layout: Layout::default(),
        revision: 0,
    });
    if !saved.layout.valid() {
        return Err(Error::unavailable(
            "Не удалось прочитать настройки главной страницы.",
        ));
    }
    Ok(Json(saved))
}

#[derive(Deserialize)]
struct Revision {
    revision: i32,
}

pub(crate) async fn save_layout(
    State(app): State<App>,
    user: Account,
    body: Result<Json<LayoutResponse>, JsonRejection>,
) -> ApiResult<Json<LayoutResponse>> {
    let Json(body) = body.map_err(|_| Error::invalid())?;
    if !(0..i32::MAX).contains(&body.revision) || !body.layout.valid() {
        return Err(Error::invalid());
    }
    let failure = || Error::unavailable("Не удалось сохранить настройки главной страницы.");
    let conflict = || {
        Error(
            StatusCode::CONFLICT,
            "Настройки изменены на другом устройстве. Загрузите сохранённый вариант и повторите изменения.",
        )
    };
    let revision = body.revision + 1;
    let mut value = json!({ "layout": body.layout, "revision": revision, "updated_at": Utc::now() .to_rfc3339() });
    let path = "/rest/v1/account_home_layouts";
    let request = if body.revision == 0 {
        value["user_id"] = json!(user.id);
        app.request(Method::POST, path)
    } else {
        app.request(Method::PATCH, path).query(&[
            ("user_id", format!("eq.{}", user.id)),
            ("revision", format!("eq.{}", body.revision)),
        ])
    };
    let response = request
        .query(&[("select", "revision")])
        .header("Prefer", "return=representation")
        .json(&value)
        .send()
        .await
        .map_err(|_| failure())?;
    if response.status() == StatusCode::CONFLICT && body.revision == 0 {
        return Err(conflict());
    }
    let rows: Vec<Revision> = response
        .error_for_status()
        .map_err(|_| failure())?
        .json()
        .await
        .map_err(|_| failure())?;
    let saved = rows.first().ok_or_else(conflict)?;
    Ok(Json(LayoutResponse {
        layout: body.layout,
        revision: saved.revision,
    }))
}

#[derive(Deserialize)]
struct StoredAccess {
    remember_password: bool,
    logout_minutes: i32,
}

pub(crate) async fn access(app: &App, user: &Account) -> ApiResult<Json<Value>> {
    let rows: Vec<StoredAccess> = read(
        app.request(Method::GET, "/rest/v1/account_access_settings")
            .query(&[
                ("select", "remember_password,logout_minutes".into()),
                ("user_id", format!("eq.{}", user.id)),
            ]),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось загрузить настройки входа."))?;
    let row = rows.first();
    Ok(Json(json!({
        "rememberPassword": row.is_some_and(|settings| settings.remember_password),
        "logoutMinutes": row.map_or(5, |settings| settings.logout_minutes),
        "configured": row.is_some()
    })))
}

pub(crate) async fn get_access(State(app): State<App>, user: Account) -> ApiResult<Json<Value>> {
    access(&app, &user).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AccessInput {
    remember_password: bool,
    logout_minutes: i32,
    #[serde(default)]
    only_if_missing: bool,
}

pub(crate) async fn save_access(
    State(app): State<App>,
    user: Account,
    body: Result<Json<AccessInput>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(body) = body.map_err(|_| Error::invalid())?;
    if ![0, 5, 10, 15, 20, 30, 60, 120].contains(&body.logout_minutes) {
        return Err(Error::invalid());
    }
    let resolution = if body.only_if_missing {
        "resolution=ignore-duplicates"
    } else {
        "resolution=merge-duplicates"
    };
    app.request(Method::POST, "/rest/v1/account_access_settings")
        .query(&[("on_conflict", "user_id")])
        .header("Prefer", resolution)
        .json(&json!({
            "user_id": user.id, "remember_password": body.remember_password,
            "logout_minutes": body.logout_minutes, "updated_at": Utc::now().to_rfc3339()
        }))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::unavailable("Не удалось сохранить настройки входа."))?;
    access(&app, &user).await
}

pub(crate) async fn projects_access(_user: Account) -> Json<Value> {
    Json(json!({ "allowed": true }))
}
