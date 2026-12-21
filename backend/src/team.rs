use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
    time::Duration,
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        DefaultBodyLimit, Multipart, Path, Query, State, multipart::MultipartRejection,
        rejection::JsonRejection,
    },
    http::StatusCode,
    routing::{delete, get, post, put},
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
        .route("/api/team/{id}", get(profile_detail))
        .route("/api/profile", get(own_profile).put(update_profile))
        .route("/api/profile/work-state", put(work_state))
        .route("/api/profile/avatar", delete(delete_avatar))
        .route(
            "/api/profile/avatar",
            post(upload_avatar).layer(DefaultBodyLimit::max(2_113_536)),
        )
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

pub(crate) async fn avatar_urls(
    app: &App,
    account: Uuid,
    paths: HashSet<&str>,
) -> HashMap<String, String> {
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

#[derive(Deserialize)]
struct ProfileRow {
    #[serde(flatten)]
    person: Person,
    work_status: Option<String>,
    workload: Option<i32>,
    mood: Option<i32>,
}

#[derive(Deserialize)]
struct Assignment {
    role_id: Uuid,
}

async fn profile_row(app: &App, id: Uuid) -> ApiResult<ProfileRow> {
    let rows: Vec<ProfileRow> = read(
        app.request(Method::GET, PROFILES)
            .query(&[("select", "*".into()), ("user_id", format!("eq.{id}"))]),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось загрузить профиль"))?;
    rows.into_iter()
        .next()
        .ok_or(Error(StatusCode::NOT_FOUND, "Участник не найден"))
}

async fn assignments(app: &App, id: Uuid) -> ApiResult<Vec<Uuid>> {
    let rows: Vec<Assignment> = read(
        app.request(Method::GET, "/rest/v1/team_role_assignments")
            .query(&[
                ("select", "role_id".into()),
                ("user_id", format!("eq.{id}")),
            ]),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось загрузить профиль"))?;
    Ok(rows.into_iter().map(|row| row.role_id).collect())
}

fn lineage(units: &[Unit], roles: &[Uuid], light: bool) -> Vec<Uuid> {
    let mut ids = Vec::new();
    if roles.is_empty() {
        ids.extend(
            units
                .iter()
                .filter(|unit| {
                    matches!(unit.kind, Kind::Company)
                        && matches!(
                            (&unit.brand, light),
                            (Some(Brand::Light), true) | (Some(Brand::Magnat), false)
                        )
                })
                .map(|unit| unit.id),
        );
    }
    for role in roles {
        let mut current = Some(*role);
        while let Some(id) = current {
            let Some(unit) = units.iter().find(|unit| unit.id == id) else {
                break;
            };
            if ids.contains(&id) {
                break;
            }
            ids.push(id);
            current = unit.parent_id;
        }
    }
    ids
}

async fn full_profile(app: &App, user: &Account, id: Uuid) -> ApiResult<Json<Value>> {
    let vaults = async {
        crate::postgrest::rpc(
            app,
            "team_common_vaults",
            json!({"p_actor":user.id,"p_target":id}),
        )
        .await
        .map_err(|_| Error::unavailable("Не удалось загрузить профиль"))
    };
    let (mut row, roles, units, vaults, mine) = tokio::try_join!(
        profile_row(app, id),
        assignments(app, id),
        units(app),
        vaults,
        assignments(app, user.id)
    )?;
    let mine = lineage(&units, &mine, user.light_brand);
    let theirs = lineage(&units, &roles, matches!(row.person.brand, Brand::Light));
    let common: Vec<_> = mine.into_iter().filter(|id| theirs.contains(id)).collect();
    row.person.role_ids = Some(roles);
    let ids: Vec<_> = vaults
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["id"].as_str())
        .collect();
    let groups: Vec<crate::vaults::Group> = if ids.is_empty() {
        vec![]
    } else {
        read(app.request(Method::GET, crate::vaults::GROUPS).query(&[
            ("select", "*".to_owned()),
            ("id", crate::vaults::in_list(ids)),
        ]))
        .await
        .map_err(|_| Error::unavailable("Не удалось загрузить изображения хранилищ"))?
    };
    let mut result = Vec::new();
    for vault in vaults.as_array().into_iter().flatten() {
        let mut item = json!({"id":vault["id"],"name":vault["name"],"role":vault["member_role"],"owner":vault["owner"]});
        if let Some(group) = groups.iter().find(|group| vault["id"] == group.id) {
            let data = group.decode(app)?;
            if let Some(svg) = data.get("svg") {
                item["svg"] = svg.clone();
            }
        }
        result.push(item);
    }
    let state = json!({"status":row.work_status,"workload":row.workload,"mood":row.mood});
    let person = people(app, user.id, vec![row.person])
        .await
        .pop()
        .ok_or_else(Error::invalid)?;
    Ok(Json(
        json!({"person":person,"workState":state,"units":units,"commonUnits":common,"commonVaults":result}),
    ))
}

async fn profile_detail(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = id.parse::<Uuid>().map_err(|_| Error::invalid())?;
    full_profile(&app, &user, id).await
}
async fn own_profile(State(app): State<App>, user: Account) -> ApiResult<Json<Value>> {
    full_profile(&app, &user, user.id).await
}

async fn update_profile(
    State(app): State<App>,
    user: Account,
    body: crate::vaults::Body,
) -> ApiResult<Json<Value>> {
    use crate::vault_data as vd;
    let mut input = vd::request(
        crate::vaults::payload(body)?,
        &[
            ("fullName", |value| vd::trimmed(value, 2, 120)),
            ("workEmail", |value| {
                vd::text(value, 0, 254)
                    && value
                        .as_str()
                        .is_some_and(|s| s.is_empty() || crate::brand::EMAIL.is_match(s))
            }),
            ("telegram", |value| vd::text(value, 0, 120)),
        ],
        &[],
    )?;
    let raw = input["telegram"].as_str().unwrap_or("").trim();
    let value = TELEGRAM_PREFIX.replace(raw, "");
    let value = value.strip_prefix('@').unwrap_or(&value);
    let value = value.strip_suffix('/').unwrap_or(value);
    static TELEGRAM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_]{4,31}$").unwrap());
    if !value.is_empty() && !TELEGRAM.is_match(value) {
        return Err(Error::invalid());
    }
    input["telegram"] = json!(value.to_ascii_lowercase());
    crate::postgrest::rpc(
        &app,
        "update_team_profile",
        json!({"p_actor":user.id,"p_profile":input}),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось сохранить профиль"))?;
    full_profile(&app, &user, user.id).await
}

fn score(value: &mut Value) -> bool {
    value.is_null()
        || value
            .as_f64()
            .is_some_and(|n| n.fract() == 0.0 && (1.0..=10.0).contains(&n))
}
async fn work_state(
    State(app): State<App>,
    user: Account,
    body: crate::vaults::Body,
) -> ApiResult<Json<Value>> {
    use crate::vault_data as vd;
    let input = vd::request(
        crate::vaults::payload(body)?,
        &[],
        &[
            ("status", |value| {
                value.is_null()
                    || vd::trimmed(value, 1, 60)
                        && value
                            .as_str()
                            .is_some_and(|s| !s.chars().any(char::is_control))
            }),
            ("workload", score),
            ("mood", score),
        ],
    )?;
    if input.as_object().is_none_or(|fields| fields.is_empty()) {
        return Err(Error::invalid());
    }
    let mut values = json!({"updated_at":crate::vaults::now()});
    for (from, to) in [
        ("status", "work_status"),
        ("workload", "workload"),
        ("mood", "mood"),
    ] {
        if let Some(value) = input.get(from) {
            values[to] = value.clone();
        }
    }
    let rows: Vec<Value> = read(
        app.request(Method::PATCH, PROFILES)
            .header("Prefer", "return=representation")
            .query(&[
                ("user_id", format!("eq.{}", user.id)),
                ("select", "user_id".to_owned()),
            ])
            .json(&values),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось сохранить рабочее состояние"))?;
    if rows.is_empty() {
        return Err(Error::unavailable("Не удалось сохранить рабочее состояние"));
    }
    full_profile(&app, &user, user.id).await
}

const AVATAR_BUCKET: &str = "/storage/v1/object/profile-avatars";
const MAX_AVATAR: usize = 2 * 1024 * 1024;

fn avatar_type(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.len() >= 24 && bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        Some(("image/png", "png"))
    } else if bytes.len() >= 4 && bytes.starts_with(&[255, 216, 255]) {
        Some(("image/jpeg", "jpg"))
    } else if bytes.len() >= 16 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some(("image/webp", "webp"))
    } else {
        None
    }
}

async fn remove_avatar_file(app: &App, path: &str) {
    let _ = app
        .request(Method::DELETE, AVATAR_BUCKET)
        .json(&json!({"prefixes":[path]}))
        .send()
        .await;
}

async fn set_avatar(
    app: &App,
    user: &Account,
    previous: Option<&str>,
    next: Option<&str>,
) -> ApiResult<()> {
    let previous_filter =
        previous.map_or_else(|| "is.null".to_owned(), |path| format!("eq.{path}"));
    let response = app
        .request(Method::PATCH, PROFILES)
        .header("Prefer", "return=representation")
        .query(&[
            ("user_id", format!("eq.{}", user.id)),
            ("avatar_path", previous_filter),
            ("select", "user_id".to_owned()),
        ])
        .json(&json!({"avatar_path":next,"updated_at":crate::vaults::now()}))
        .send()
        .await;
    let failure = || Error::unavailable("Не удалось сохранить аватар");
    let response = response.map_err(|_| failure())?;
    if !response.status().is_success() {
        // A server error might be reported after the update committed.
        if response.status().is_client_error()
            && let Some(path) = next
        {
            remove_avatar_file(app, path).await;
        }
        return Err(failure());
    }
    let rows: Vec<Value> = response.json().await.map_err(|_| failure())?;
    if rows.is_empty() {
        if let Some(path) = next {
            remove_avatar_file(app, path).await;
        }
        return Err(Error(
            StatusCode::CONFLICT,
            "Аватар изменился. Повторите действие.",
        ));
    }
    if let Some(path) = previous {
        remove_avatar_file(app, path).await;
    }
    Ok(())
}

async fn upload_avatar(
    State(app): State<App>,
    user: Account,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Json<Value>> {
    let invalid = || Error(StatusCode::BAD_REQUEST, "Выберите изображение");
    let mut body = body.map_err(|_| invalid())?;
    let mut file: Option<(Bytes, String)> = None;
    while let Some(field) = body
        .next_field()
        .await
        .map_err(|err| Error(err.status(), "Некорректное изображение"))?
    {
        if field.name() == Some("avatar") {
            if file.is_some() {
                return Err(invalid());
            }
            let mime = field.content_type().unwrap_or("").to_owned();
            file = Some((
                field
                    .bytes()
                    .await
                    .map_err(|err| Error(err.status(), "Некорректное изображение"))?,
                mime,
            ));
        }
    }
    let (bytes, mime) = file.ok_or_else(invalid)?;
    if bytes.is_empty() {
        return Err(invalid());
    }
    if bytes.len() > MAX_AVATAR {
        return Err(Error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Аватар должен быть не больше 2 МБ",
        ));
    }
    let (kind, extension) = avatar_type(&bytes)
        .filter(|(kind, _)| *kind == mime)
        .ok_or(Error(
            StatusCode::BAD_REQUEST,
            "Поддерживаются изображения PNG, JPEG и WebP",
        ))?;
    let previous = profile_row(&app, user.id).await?.person.avatar_path;
    let path = format!("{}/{}.{extension}", user.id, Uuid::new_v4());
    app.request(Method::POST, &format!("{AVATAR_BUCKET}/{path}"))
        .header("Content-Type", kind)
        .header("Cache-Control", "max-age=3600")
        .header("x-upsert", "false")
        .body(bytes)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::unavailable("Не удалось загрузить аватар"))?;
    set_avatar(&app, &user, previous.as_deref(), Some(&path)).await?;
    full_profile(&app, &user, user.id).await
}

async fn delete_avatar(State(app): State<App>, user: Account) -> ApiResult<Json<Value>> {
    let previous = profile_row(&app, user.id).await?.person.avatar_path;
    set_avatar(&app, &user, previous.as_deref(), None).await?;
    full_profile(&app, &user, user.id).await
}
