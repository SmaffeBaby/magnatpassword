use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, put},
};
use chrono::Utc;
use regex::Regex;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    ApiResult, App, Error,
    auth::{Account, Admin},
    read,
};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/team", get(directory))
        .route("/api/team/search", get(search))
        .route("/api/team/{id}/overview", get(overview))
        .route("/api/projects/people", get(project_people))
        .route("/api/projects/units", get(project_units))
        .route("/api/projects/{id}/member-candidates", get(candidates))
        .route("/api/admin/team", get(admin_directory))
        .route("/api/admin/team/search", get(admin_search))
        .route("/api/admin/team/units", put(save_unit))
        .route("/api/admin/team/assignments", put(assign))
        .route("/api/admin/team/visibility", put(visibility))
}

const UNITS: &str = "/rest/v1/team_units";
const PROFILES: &str = "/rest/v1/team_profiles";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Company,
    Department,
    Role,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Brand {
    Magnat,
    Light,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Unit {
    id: Uuid,
    #[serde(alias = "parent_id")]
    parent_id: Option<Uuid>,
    name: String,
    kind: Kind,
    brand: Option<Brand>,
}

pub(crate) async fn units(app: &App) -> ApiResult<Vec<Unit>> {
    read(app.request(Method::GET, UNITS).query(&[
        ("select", "id,parent_id,name,kind,brand"),
        ("order", "name.asc"),
    ]))
    .await
    .map_err(|_| Error::unavailable("Не удалось загрузить структуру команды"))
}

#[derive(Deserialize)]
struct Person {
    user_id: Uuid,
    full_name: String,
    account_email: String,
    work_email: String,
    telegram: String,
    brand: Brand,
    is_hidden: Option<bool>,
    role_ids: Option<Vec<Uuid>>,
    common_vault_count: Option<u64>,
    avatar_path: Option<String>,
    total: Option<u64>,
}

#[derive(Deserialize)]
struct Signed {
    path: Option<String>,
    #[serde(rename = "signedURL")]
    signed_url: Option<String>,
}

async fn avatar_urls(app: &App, account: Uuid, paths: HashSet<&str>) -> HashMap<String, String> {
    let mut urls = HashMap::new();
    if paths.is_empty() {
        return urls;
    }
    let mut redis = app.redis.clone();
    let keys: HashMap<_, _> = paths
        .into_iter()
        .map(|path| {
            (
                path,
                format!(
                    "magnat:v1:avatar:{account}:{:x}",
                    Sha256::digest(path.as_bytes())
                ),
            )
        })
        .collect();
    let ordered: Vec<_> = keys.iter().collect();
    let mut lookup = redis::cmd("MGET");
    for (_, key) in &ordered {
        lookup.arg(*key);
    }
    if let Ok(Ok(found)) = tokio::time::timeout(
        Duration::from_millis(500),
        lookup.query_async::<Vec<Option<String>>>(&mut redis),
    )
    .await
    {
        for ((path, _), value) in ordered.into_iter().zip(found) {
            if let Some(value) = value {
                urls.insert((*path).to_owned(), value);
            }
        }
    }

    let missing: HashSet<_> = keys
        .keys()
        .copied()
        .filter(|path| !urls.contains_key(*path))
        .collect();
    if missing.is_empty() {
        return urls;
    }
    let result: reqwest::Result<Vec<Signed>> = read(
        app.request(Method::POST, "/storage/v1/object/sign/profile-avatars")
            .json(&json!({"paths": missing, "expiresIn": 3600})),
    )
    .await;
    if let Ok(signatures) = result {
        let mut writes = redis::pipe();
        for signature in signatures {
            let (Some(path), Some(signed)) = (signature.path, signature.signed_url) else {
                continue;
            };
            if !missing.contains(path.as_str())
                || !signed.starts_with("/object/sign/profile-avatars/")
            {
                continue;
            }
            let url = format!("/supabase/storage/v1{signed}");
            writes
                .cmd("SET")
                .arg(&keys[path.as_str()])
                .arg(&url)
                .arg("EX")
                .arg(3300)
                .ignore();
            urls.insert(path, url);
        }
        let _ = tokio::time::timeout(
            Duration::from_millis(500),
            writes.query_async::<()>(&mut redis),
        )
        .await;
    }
    urls
}

async fn people(app: &App, account: Uuid, rows: Vec<Person>) -> Vec<Value> {
    let urls = avatar_urls(
        app,
        account,
        rows.iter()
            .filter_map(|row| row.avatar_path.as_deref())
            .filter(|path| !path.is_empty())
            .collect(),
    )
    .await;
    rows.into_iter().map(|row| json!({
        "id": row.user_id, "fullName": row.full_name, "email": row.account_email,
        "workEmail": row.work_email, "telegram": row.telegram, "brand": row.brand,
        "isHidden": row.is_hidden.unwrap_or(false), "roleIds": row.role_ids.unwrap_or_default(),
        "commonVaultCount": row.common_vault_count.unwrap_or(0),
        "avatarUrl": row.avatar_path.as_ref().and_then(|path| urls.get(path)).map_or("", String::as_str)
    })).collect()
}

static TELEGRAM_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:https?://)?(?:www\.)?(?:t\.me|telegram\.me)/").unwrap());

fn normalized_search(value: &str) -> String {
    let value = TELEGRAM_PREFIX.replace(value.trim(), "");
    let value = value.strip_prefix('@').unwrap_or(&value);
    value
        .strip_suffix('/')
        .unwrap_or(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Deserialize)]
struct Search {
    q: String,
}

#[derive(Deserialize)]
pub(crate) struct Directory {
    #[serde(default)]
    q: String,
    #[serde(default = "first_page")]
    page: u32,
    company: Option<Uuid>,
}
fn first_page() -> u32 {
    1
}

async fn directory_rows(
    app: &App,
    user: Uuid,
    query: &str,
    page: u32,
    company: Option<Uuid>,
    size: u32,
    hidden: bool,
) -> ApiResult<Vec<Person>> {
    let result: Option<Vec<Person>> = read(
        app.request(Method::POST, "/rest/v1/rpc/search_team")
            .json(&json!({
                "p_actor": user, "p_query": normalized_search(query), "p_limit": size,
                "p_offset": (page - 1) * size, "p_company": company, "p_include_hidden": hidden
            })),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось найти участников"))?;
    Ok(result.unwrap_or_default())
}

async fn directory(
    State(app): State<App>,
    user: Account,
    input: Result<Query<Directory>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<Json<Value>> {
    let Query(query) = input.map_err(|_| Error::invalid())?;
    if !(1..=10000).contains(&query.page) || query.q.encode_utf16().count() > 120 {
        return Err(Error::invalid());
    }
    let (rows, units) = tokio::try_join!(
        directory_rows(
            &app,
            user.id,
            &query.q,
            query.page,
            query.company,
            50,
            false
        ),
        units(&app)
    )?;
    let total = rows.first().and_then(|row| row.total).unwrap_or(0);
    Ok(Json(
        json!({"people": people(&app, user.id, rows).await, "page": query.page, "total": total, "units": units}),
    ))
}

fn validate_search(value: &str) -> bool {
    (2..=120).contains(&value.trim().encode_utf16().count())
}

async fn search(
    State(app): State<App>,
    user: Account,
    Query(query): Query<Search>,
) -> ApiResult<Json<Vec<Value>>> {
    if !validate_search(&query.q) {
        return Err(Error::invalid());
    }
    let rows = directory_rows(&app, user.id, &query.q, 1, None, 12, false).await?;
    Ok(Json(people(&app, user.id, rows).await))
}

async fn admin_search(
    State(app): State<App>,
    Admin(user): Admin,
    Query(query): Query<Search>,
) -> ApiResult<Json<Vec<Value>>> {
    if !validate_search(&query.q) {
        return Err(Error::invalid());
    }
    let rows = directory_rows(&app, user.id, &query.q, 1, None, 12, true).await?;
    Ok(Json(people(&app, user.id, rows).await))
}

async fn overview(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let target: Uuid = id
        .parse()
        .map_err(|_| Error(StatusCode::BAD_REQUEST, "Некорректный профиль"))?;
    let row: Option<Value> = read(
        app.request(Method::POST, "/rest/v1/rpc/team_profile_overview")
            .json(&json!({"p_actor": user.id, "p_target": target})),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось загрузить сведения профиля"))?;
    row.map(Json)
        .ok_or(Error(StatusCode::NOT_FOUND, "Участник не найден"))
}

async fn project_people(
    State(app): State<App>,
    user: Account,
    query: Result<Query<Search>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<Json<Vec<Value>>> {
    let error = || {
        Error(
            StatusCode::BAD_REQUEST,
            "Укажите минимум два символа для поиска",
        )
    };
    let Query(query) = query.map_err(|_| error())?;
    if !validate_search(&query.q) {
        return Err(error());
    }
    let rows: Option<Vec<Person>> = read(
        app.request(Method::POST, "/rest/v1/rpc/search_project_people")
            .json(&json!({"p_actor": user.id, "p_query": normalized_search(&query.q)})),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось найти участников проектов"))?;
    Ok(Json(people(&app, user.id, rows.unwrap_or_default()).await))
}

#[derive(Deserialize)]
struct Candidates {
    #[serde(default)]
    q: String,
    #[serde(default = "first_page")]
    page: u32,
}

async fn candidates(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    Query(input): Query<Candidates>,
) -> ApiResult<Json<Value>> {
    let target: Uuid = id
        .parse()
        .map_err(|_| Error(StatusCode::BAD_REQUEST, "Некорректный проект"))?;
    if !(1..=1000000).contains(&input.page) || input.q.encode_utf16().count() > 120 {
        return Err(Error::invalid());
    }
    let failure = || Error::unavailable("Не удалось загрузить список участников");
    let response = app.request(Method::POST, "/rest/v1/rpc/project_member_candidates").json(&json!({
        "p_actor": user.id, "p_id": target, "p_query": normalized_search(&input.q), "p_offset": (input.page - 1) * 30
    })).send().await.map_err(|_| failure())?;
    if !response.status().is_success() {
        let error = response.json::<Value>().await.unwrap_or_default();
        if error["message"]
            .as_str()
            .is_some_and(|message| message.contains("ACCESS_DENIED"))
        {
            return Err(Error(
                StatusCode::FORBIDDEN,
                "Недостаточно прав для добавления участников",
            ));
        }
        return Err(failure());
    }
    let mut rows: Vec<Person> = response
        .json::<Option<_>>()
        .await
        .map_err(|_| failure())?
        .unwrap_or_default();
    let has_more = rows.len() > 30;
    rows.truncate(30);
    Ok(Json(
        json!({"people": people(&app, user.id, rows).await, "hasMore": has_more}),
    ))
}

async fn project_units(State(app): State<App>, _: Account) -> ApiResult<Json<Vec<Unit>>> {
    Ok(Json(units(&app).await?))
}

async fn admin_directory(State(app): State<App>, _: Admin) -> ApiResult<Json<Value>> {
    Ok(Json(json!({"units": units(&app).await?})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UnitInput {
    #[serde(default, deserialize_with = "present")]
    id: Option<Uuid>,
    name: String,
    kind: Kind,
    #[serde(deserialize_with = "Option::deserialize")]
    parent_id: Option<Uuid>,
    brand: Option<Brand>,
}
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize, Serialize)]
struct Id {
    id: Uuid,
}

async fn save_unit(
    State(app): State<App>,
    _: Admin,
    body: Result<Json<UnitInput>, JsonRejection>,
) -> ApiResult<Json<Id>> {
    let Json(input) = body.map_err(|_| Error::invalid())?;
    let name = input.name.trim();
    if !(1..=80).contains(&name.encode_utf16().count()) {
        return Err(Error::invalid());
    }
    let brand = if matches!(input.kind, Kind::Company) {
        input.brand
    } else {
        None
    };
    let request = match input.id {
        Some(id) => app
            .request(Method::PATCH, UNITS)
            .query(&[("id", format!("eq.{id}"))]),
        None => app.request(Method::POST, UNITS),
    };
    read(request.query(&[("select", "id")]).header("Prefer", "return=representation")
        .header("Accept", "application/vnd.pgrst.object+json")
        .json(&json!({"name": name, "kind": input.kind, "parent_id": input.parent_id, "brand": brand})))
        .await.map(Json).map_err(|_| Error(StatusCode::BAD_REQUEST, "Проверьте родительский отдел, компанию и уникальность названия"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Assign {
    user_id: Uuid,
    role_ids: Vec<Uuid>,
}

async fn assign(
    State(app): State<App>,
    Admin(actor): Admin,
    body: Result<Json<Assign>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(input) = body.map_err(|_| Error::invalid())?;
    if input.role_ids.len() > 100 {
        return Err(Error::invalid());
    }
    let mut seen = HashSet::new();
    let roles: Vec<_> = input
        .role_ids
        .into_iter()
        .filter(|id| seen.insert(*id))
        .collect();
    app.request(Method::POST, "/rest/v1/rpc/set_team_assignments")
        .json(&json!({"p_actor": actor.id, "p_user": input.user_id, "p_roles": roles}))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| {
            Error(
                StatusCode::BAD_REQUEST,
                "Можно назначить только существующие компании, отделы и должности",
            )
        })?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Visibility {
    user_id: Uuid,
    hidden: bool,
}

async fn visibility(
    State(app): State<App>,
    _: Admin,
    body: Result<Json<Visibility>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(input) = body.map_err(|_| Error::invalid())?;
    let rows: Vec<Value> = read(
        app.request(Method::PATCH, PROFILES)
            .query(&[
                ("select", "user_id".to_owned()),
                ("user_id", format!("eq.{}", input.user_id)),
            ])
            .header("Prefer", "return=representation")
            .json(&json!({"is_hidden": input.hidden, "updated_at": Utc::now().to_rfc3339()})),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось изменить видимость аккаунта"))?;
    if rows.is_empty() {
        return Err(Error(StatusCode::NOT_FOUND, "Аккаунт не найден"));
    }
    Ok(Json(json!({"ok": true})))
}

pub(crate) async fn by_ids(app: &App, user: Uuid, ids: &[String]) -> ApiResult<Vec<Value>> {
    let mut rows = Vec::new();
    for batch in ids.chunks(100) {
        let data: Vec<Person> = read(app.request(Method::GET, PROFILES).query(&[
            ("select", "*".into()),
            ("user_id", crate::vaults::in_list(batch)),
        ]))
        .await
        .map_err(|_| Error::unavailable("Не удалось загрузить участников бесед"))?;
        rows.extend(data);
    }
    Ok(people(app, user, rows).await)
}

pub(crate) async fn chat_directory(
    State(app): State<App>,
    user: Account,
    query: Result<Query<Directory>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<Json<Value>> {
    let invalid = || {
        Error(
            StatusCode::BAD_REQUEST,
            "Некорректный запрос поиска сотрудников",
        )
    };
    let Query(query) = query.map_err(|_| invalid())?;
    if !(1..=10000).contains(&query.page) || query.q.trim().encode_utf16().count() > 120 {
        return Err(invalid());
    }
    directory(
        State(app),
        user,
        Ok(Query(Directory {
            company: None,
            q: query.q.trim().into(),
            ..query
        })),
    )
    .await
}
