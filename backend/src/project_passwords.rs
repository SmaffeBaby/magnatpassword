use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::get,
};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    ApiResult, App, Error,
    auth::Account,
    cards,
    crypto::Encrypted,
    personal_vault, projects, vault_data as vd,
    vaults::{self, Body, now, payload, rev},
};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/projects/{id}/passwords", get(list).post(create))
        .route("/api/projects/{id}/passwords/choices", get(choices))
        .route(
            "/api/projects/{id}/passwords/{password_id}",
            axum::routing::put(save).delete(remove),
        )
}

fn project_id(project: &str) -> ApiResult<&str> {
    if vd::uuid_text(project) {
        Ok(project)
    } else {
        Err(Error(StatusCode::BAD_REQUEST, "Некорректный проект"))
    }
}
fn password_id(password: &str) -> ApiResult<&str> {
    if vd::uuid_text(password) {
        Ok(password)
    } else {
        Err(Error(
            StatusCode::BAD_REQUEST,
            "Некорректный пароль проекта",
        ))
    }
}

fn password_error(message: &str) -> Error {
    if message.contains("PASSWORD_NOT_FOUND") {
        return Error(StatusCode::NOT_FOUND, "Пароль больше не доступен в проекте");
    }
    if message.contains("PASSWORD_LIMIT") {
        return Error(
            StatusCode::BAD_REQUEST,
            "В проекте может быть до 500 паролей",
        );
    }
    projects::project_error(message)
}

async fn rpc(app: &App, path: &str, data: Value) -> ApiResult<Value> {
    let response = app
        .request(Method::POST, path)
        .json(&data)
        .send()
        .await
        .map_err(|_| password_error(""))?;
    if response.status().is_success() {
        if response.status() == StatusCode::NO_CONTENT {
            return Ok(Value::Null);
        }
        return response.json().await.map_err(|_| password_error(""));
    }
    let body = response.json::<Value>().await.unwrap_or_default();
    Err(password_error(body["message"].as_str().unwrap_or_default()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Row {
    pub(crate) id: String,
    revision: i64,
    created_by: Option<String>,
    created_at: String,
    updated_at: String,
    can_edit: bool,
    encrypted_data: Encrypted,
}

pub(crate) async fn rows(app: &App, user: Uuid, project: &str) -> ApiResult<Vec<Row>> {
    let data = rpc(
        app,
        "/rest/v1/rpc/project_passwords_read",
        json!({"p_actor": user, "p_project": project}),
    )
    .await?;
    serde_json::from_value(data).map_err(|_| password_error(""))
}

fn context(project: &str, id: &str) -> String {
    format!("project-password:{project}:{id}")
}

pub(crate) fn decode(app: &App, project: &str, row: &Row) -> ApiResult<Value> {
    let failure = || Error::unavailable("Не удалось открыть пароль проекта");
    let mut entry = app
        .open(row.encrypted_data.clone(), &context(project, &row.id), 1)
        .map_err(|_| failure())?;
    if !vd::entry(&mut entry) {
        return Err(failure());
    }
    Ok(entry)
}

pub(crate) struct Candidate {
    pub(crate) source: Value,
    pub(crate) name: String,
    pub(crate) entry: Value,
}

fn add_entries(
    items: &mut Vec<Candidate>,
    kind: &str,
    source: &str,
    name: &str,
    entries: &[Value],
    include_subscriptions: bool,
) {
    items.extend(
        entries
            .iter()
            .filter(|entry| {
                entry["kind"].is_null() || include_subscriptions && entry["kind"] == "subscription"
            })
            .map(|entry| Candidate {
                source: json!({"kind": kind, "sourceId": source, "entryId": entry["id"]}),
                name: name.into(),
                entry: entry.clone(),
            }),
    );
}

pub(crate) async fn candidates(
    app: &App,
    user: Uuid,
    include_subscriptions: bool,
) -> ApiResult<Vec<Candidate>> {
    let mut result = Vec::new();
    if let Some(row) = personal_vault::row(app, user)
        .await?
        .filter(|row| row.encryption_mode == "server")
    {
        add_entries(
            &mut result,
            "personal",
            &user.to_string(),
            "Личное хранилище",
            vd::values(&row.decode(app, user)?, "entries"),
            include_subscriptions,
        );
    }
    let access = vaults::load_access(app, user).await?;
    for group in vaults::groups(app, &access, false).await? {
        let Some(grant) = access.iter().find(|grant| grant.vault_id == group.id) else {
            continue;
        };
        let scoped = vd::restrict(&group.decode(app)?, grant.category_ids.as_deref());
        add_entries(
            &mut result,
            "vault",
            &group.id,
            &group.name,
            vd::values(&scoped, "entries"),
            include_subscriptions,
        );
    }
    for card in cards::visible(app, user, &access)
        .await?
        .into_iter()
        .filter(|card| !card.archived)
    {
        add_entries(
            &mut result,
            "card",
            &card.id,
            if card.vault_ids.is_empty() {
                "Личная карточка"
            } else {
                "Общая карточка"
            },
            &[card.entry],
            include_subscriptions,
        );
    }
    Ok(result)
}

fn fields(value: &mut Value) -> bool {
    vd::object(
        value,
        &[
            ("title", |v| vd::trimmed(v, 1, 120)),
            ("url", |v| vd::text(v, 0, 2000)),
            ("username", |v| vd::text(v, 0, 300)),
            ("password", |v| vd::text(v, 0, 1024)),
            ("notes", |v| vd::text(v, 0, 10000)),
        ],
        &[("accounts", vd::accounts)],
    )
}

fn source(value: &mut Value) -> bool {
    vd::object(
        value,
        &[
            ("kind", |v| vd::one_of(v, &["personal", "vault", "card"])),
            ("sourceId", vd::uuid),
            ("entryId", vd::uuid),
        ],
        &[],
    )
}

async fn mutate(
    app: &App,
    user: Uuid,
    project: &str,
    id: &str,
    revision: i64,
    action: &str,
    data: Value,
) -> ApiResult<Json<Value>> {
    rpc(app, "/rest/v1/rpc/project_password_mutate", json!({
        "p_actor": user, "p_project": project, "p_id": id, "p_revision": revision, "p_action": action, "p_data": data
    })).await?;
    Ok(Json(json!({"id": id})))
}

async fn list(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
) -> ApiResult<Json<Vec<Value>>> {
    let project = project_id(&project)?;
    let records = rows(&app, user.id, project).await?.into_iter().map(|row| {
        let entry = decode(&app, project, &row)?;
        Ok(json!({"id": row.id,"revision": row.revision,"createdBy": row.created_by, "createdAt": row.created_at,
            "updatedAt": row.updated_at,"canEdit": row.can_edit,"entry": entry}))
    }).collect::<ApiResult<Vec<_>>>()?;
    Ok(Json(records))
}

async fn choices(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
) -> ApiResult<Json<Vec<Value>>> {
    rows(&app, user.id, project_id(&project)?).await?;
    Ok(Json(candidates(&app, user.id, false).await?.into_iter().map(|record| json!({
        "source": record.source, "sourceName": record.name, "title": record.entry["title"], "username": record.entry["username"]
    })).collect()))
}

async fn create(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let project = project_id(&project)?;
    rows(&app, user.id, project).await?;
    let input = payload(body)?;
    let mut entry = if input.get("source").is_some() {
        let input = vd::request(input, &[("source", source)], &[])?;
        let record = candidates(&app, user.id, false)
            .await?
            .into_iter()
            .find(|candidate| candidate.source == input["source"])
            .ok_or(Error(
                StatusCode::NOT_FOUND,
                "Пароль не найден в доступных вам хранилищах",
            ))?;
        let mut copy = json!({});
        for key in [
            "title", "url", "username", "password", "notes", "accounts", "images",
        ] {
            if let Some(value) = record.entry.get(key) {
                copy[key] = value.clone();
            }
        }
        if let Some(fields) = record.entry["customFields"].as_array() {
            copy["customFields"] = json!(
                fields
                    .iter()
                    .filter(|field| field["type"] != "subscription")
                    .collect::<Vec<_>>()
            );
        }
        copy
    } else {
        vd::request(input, &[("fields", fields)], &[])?["fields"].take()
    };
    let id = Uuid::new_v4().to_string();
    let time = now();
    entry["id"] = json!(id);
    entry["categoryId"] = json!("");
    entry["favorite"] = json!(false);
    entry["createdAt"] = json!(time);
    entry["updatedAt"] = json!(time);
    if !vd::entry(&mut entry) {
        return Err(Error::invalid());
    }
    let sealed = app.seal(&entry, &context(project, &id), 1)?;
    mutate(&app, user.id, project, &id, 0, "create", json!(sealed)).await
}

async fn save(
    State(app): State<App>,
    user: Account,
    Path((project, id)): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (project, id) = (project_id(&project)?, password_id(&id)?);
    let input = vd::request(
        payload(body)?,
        &[("revision", vd::revision), ("fields", fields)],
        &[],
    )?;
    let row = rows(&app, user.id, project)
        .await?
        .into_iter()
        .find(|row| row.id == id)
        .ok_or(Error(StatusCode::NOT_FOUND, "Пароль не найден"))?;
    if !row.can_edit {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Изменять пароль может его автор или создатель проекта",
        ));
    }
    let mut entry = decode(&app, project, &row)?;
    entry
        .as_object_mut()
        .unwrap()
        .extend(input["fields"].as_object().unwrap().clone());
    entry["updatedAt"] = json!(now());
    let sealed = app.seal(&entry, &context(project, id), 1)?;
    mutate(
        &app,
        user.id,
        project,
        id,
        rev(&input["revision"]),
        "update",
        json!(sealed),
    )
    .await
}

async fn remove(
    State(app): State<App>,
    user: Account,
    Path((project, id)): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (project, id) = (project_id(&project)?, password_id(&id)?);
    let input = vd::request(payload(body)?, &[("revision", vd::revision)], &[])?;
    mutate(
        &app,
        user.id,
        project,
        id,
        rev(&input["revision"]),
        "delete",
        json!({}),
    )
    .await
}
