use std::sync::LazyLock;

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    ApiResult, App, Error,
    auth::Account,
    cards,
    crypto::{self, Encrypted},
    read, vault_data as vd,
    vaults::{self, Body, now, payload, rev},
};

const TABLE: &str = "/rest/v1/vaults";
static LEGACY_WORKERS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(4));

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/personal-vault", get(load).put(save))
        .route("/api/personal-vault/backup", get(backup))
        .route("/api/personal-vault/migrate", post(migrate))
}

#[derive(Deserialize)]
pub(crate) struct Row {
    pub(crate) revision: i64,
    pub(crate) encryption_mode: String,
    salt: String,
    updated_at: String,
    encrypted_data: Encrypted,
}

impl Row {
    pub(crate) fn decode(&self, app: &App, user: Uuid) -> ApiResult<Value> {
        let unavailable = || Error::unavailable("Не удалось открыть личное хранилище");
        let mut data = app
            .open(self.encrypted_data.clone(), &context(user), 1)
            .map_err(|_| unavailable())?;
        if !vd::validate(&mut data) {
            return Err(unavailable());
        }
        vd::remove_defaults(&mut data);
        Ok(data)
    }
}

pub(crate) fn context(user: Uuid) -> String {
    format!("personal:{user}")
}

pub(crate) async fn row(app: &App, user: Uuid) -> ApiResult<Option<Row>> {
    let rows: Vec<Row> = read(
        app.request(Method::GET, TABLE)
            .query(&[("user_id", format!("eq.{user}"))]),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось загрузить личное хранилище"))?;
    Ok(rows.into_iter().next())
}

async fn load(State(app): State<App>, user: Account) -> ApiResult<Json<Value>> {
    let stored = match row(&app, user.id).await? {
        Some(row) => row,
        None => {
            let failure = || Error::unavailable("Не удалось создать личное хранилище");
            let salt = STANDARD.encode(crypto::random::<32>().map_err(|_| failure())?);
            let encrypted = app.seal(
                &json!({"version": 1, "entries": [], "categories": []}),
                &context(user.id),
                1,
            )?;
            app.request(Method::POST, TABLE).query(&[("on_conflict", "user_id")])
                .header("Prefer", "resolution=ignore-duplicates").json(&json!({
                    "user_id": user.id, "salt": salt, "encryption_mode": "server", "encrypted_data": encrypted
                })).send().await.and_then(reqwest::Response::error_for_status).map_err(|_| failure())?;
            row(&app, user.id).await?.ok_or_else(failure)?
        }
    };
    if stored.encryption_mode == "client" {
        return Ok(Json(json!({"migrationRequired": true})));
    }
    Ok(Json(
        json!({"migrationRequired": false, "data": stored.decode(&app, user.id)?, "revision": stored.revision}),
    ))
}

#[derive(Deserialize)]
struct Revision {
    revision: i64,
}

async fn patch(
    app: &App,
    user: Uuid,
    mode: &str,
    revision: i64,
    data: Encrypted,
) -> reqwest::Result<Vec<Revision>> {
    read(app.request(Method::PATCH, TABLE).query(&[
        ("select", "revision".into()), ("user_id", format!("eq.{user}")),
        ("encryption_mode", format!("eq.{mode}")), ("revision", format!("eq.{revision}")),
    ]).header("Prefer", "return=representation").json(&json!({
        "encrypted_data": data, "revision": revision + 1, "encryption_mode": "server", "updated_at": now()
    }))).await
}

async fn save(State(app): State<App>, user: Account, body: Body) -> ApiResult<Json<Value>> {
    let input = vd::request(
        payload(body)?,
        &[("revision", vd::revision), ("data", vd::validate)],
        &[],
    )?;
    let old = rev(&input["revision"]);
    let encrypted = app.seal(&input["data"], &context(user.id), 1)?;
    let rows = patch(&app, user.id, "server", old, encrypted)
        .await
        .map_err(|_| Error::unavailable("Не удалось сохранить личное хранилище"))?;
    let updated = rows.first().ok_or(Error(
        StatusCode::CONFLICT,
        "Хранилище изменилось. Обновите страницу и повторите изменение.",
    ))?;
    Ok(Json(json!({"revision": updated.revision})))
}

async fn migrate(State(app): State<App>, user: Account, body: Body) -> ApiResult<Json<Value>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        password: String,
    }
    let Json(input) = body.map_err(|_| Error::invalid())?;
    let input: Request = serde_json::from_value(input).map_err(|_| Error::invalid())?;
    let password = Zeroizing::new(input.password);
    if !(1..=1024).contains(&password.encode_utf16().count()) {
        return Err(Error::invalid());
    }
    let stored = row(&app, user.id)
        .await?
        .filter(|row| row.encryption_mode == "client")
        .ok_or(Error(
            StatusCode::CONFLICT,
            "Обновите страницу: перенос уже выполнен.",
        ))?;
    let invalid = || {
        Error(
            StatusCode::BAD_REQUEST,
            "Неверный прежний мастер-пароль или повреждённое хранилище",
        )
    };
    let user_id = user.id.to_string();
    let revision = stored.revision;
    let permit = LEGACY_WORKERS
        .acquire()
        .await
        .map_err(|_| Error::unavailable("Перенос хранилища временно недоступен"))?;
    let mut data: Value = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        crypto::open_legacy(
            &user_id,
            password.as_str(),
            &stored.salt,
            &stored.encrypted_data,
        )
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(invalid)?;
    if !vd::validate(&mut data) {
        return Err(invalid());
    }
    vd::remove_defaults(&mut data);
    let encrypted = app.seal(&data, &context(user.id), 1)?;
    let conflict = || {
        Error(
            StatusCode::CONFLICT,
            "Не удалось завершить перенос. Обновите страницу и повторите.",
        )
    };
    let rows = patch(&app, user.id, "client", revision, encrypted)
        .await
        .map_err(|_| conflict())?;
    let updated = rows.first().ok_or_else(conflict)?;
    Ok(Json(
        json!({"migrationRequired": false, "data": data, "revision": updated.revision}),
    ))
}

async fn backup(State(app): State<App>, user: Account) -> ApiResult<Json<Value>> {
    let stored = row(&app, user.id)
        .await?
        .ok_or(Error(StatusCode::NOT_FOUND, "Vault not found"))?;
    let server = stored.encryption_mode == "server";
    let encrypted = if server {
        let access = vaults::load_access(&app, user.id).await?;
        let personal: Vec<_> = cards::visible(&app, user.id, &access)
            .await?
            .into_iter()
            .filter(|card| card.vault_ids.is_empty())
            .collect();
        if personal.is_empty() {
            stored.encrypted_data.clone()
        } else {
            let mut plain = stored.decode(&app, user.id)?;
            plain["entries"].as_array_mut().unwrap().extend(
                personal
                    .iter()
                    .filter(|card| !card.archived)
                    .map(|card| card.entry.clone()),
            );
            let mut payments = vd::values(&plain, "subscriptionPayments").to_vec();
            payments.extend(personal.into_iter().flat_map(|card| card.payments));
            plain["subscriptionPayments"] = json!(payments);
            app.seal(&plain, &context(user.id), 1)?
        }
    } else {
        stored.encrypted_data
    };
    Ok(Json(json!({
        "format": if server { "magnat-password-server-v1" } else { "magnat-password-v1" },
        "owner": user.id, "salt": stored.salt, "encrypted_data": encrypted, "revision": stored.revision,
        "updated_at": stored.updated_at, "encryption_mode": stored.encryption_mode
    })))
}
