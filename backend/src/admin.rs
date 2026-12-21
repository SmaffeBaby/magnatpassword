use std::{collections::HashMap, path::PathBuf};

use axum::{Json, Router, extract::State, routing::get};
use chrono::{DateTime, Utc};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{ApiResult, App, Error, auth::Admin, read, releases};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/admin/overview", get(overview))
        .route("/api/admin/metrics", get(metrics))
        .route("/api/admin/module-storage", get(module_storage))
}

#[derive(Deserialize)]
struct User {
    id: Uuid,
    email: Option<String>,
    created_at: String,
    last_sign_in_at: Option<String>,
}
#[derive(Deserialize)]
struct Users {
    users: Vec<User>,
}
#[derive(Deserialize)]
struct Visibility {
    user_id: Uuid,
    is_hidden: bool,
}

async fn overview(State(app): State<App>, _: Admin) -> ApiResult<Json<Value>> {
    let failure = || Error::unavailable("Unable to load users");
    let response = app
        .request(Method::GET, "/auth/v1/admin/users")
        .query(&[("page", 1), ("per_page", 1000)])
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| failure())?;
    let total: u64 = response
        .headers()
        .get("x-total-count")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .unwrap_or_default();
    let users: Users = response.json().await.map_err(|_| failure())?;
    let vaults = app
        .request(Method::HEAD, "/rest/v1/vaults")
        .query(&[("select", "user_id")])
        .header("Prefer", "count=exact")
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::unavailable("Unable to count vaults"))?;
    let count: u64 = vaults
        .headers()
        .get("content-range")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.rsplit('/').next())
        .and_then(|value| value.parse().ok())
        .unwrap_or_default();
    let mut hidden = HashMap::new();
    for batch in users.users.chunks(100) {
        let ids = batch
            .iter()
            .map(|user| user.id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let rows: Vec<Visibility> =
            read(app.request(Method::GET, "/rest/v1/team_profiles").query(&[
                ("select", "user_id,is_hidden".to_owned()),
                ("user_id", format!("in.({ids})")),
            ]))
            .await
            .map_err(|_| Error::unavailable("Не удалось загрузить видимость аккаунтов"))?;
        hidden.extend(rows.into_iter().map(|row| (row.user_id, row.is_hidden)));
    }
    let users: Vec<_> = users.users.into_iter().map(|user| {
        let mut row = json!({ "id": user.id, "createdAt": user.created_at, "isHidden": hidden.get(&user.id).copied().unwrap_or(false) });
        if let Some(email) = user.email { row["email"] = json!(email); }
        if let Some(last) = user.last_sign_in_at { row["lastSignIn"] = json!(last); }
        row
    }).collect();
    Ok(Json(
        json!({"vaults": count, "totalUsers": total, "users": users}),
    ))
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Capacity {
    total_bytes: u64,
    available_bytes: u64,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Service {
    service: String,
    name: String,
    state: String,
    writable_bytes: Option<u64>,
    total_bytes: Option<u64>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DockerStorage {
    image_bytes: Option<u64>,
    writable_bytes: Option<u64>,
    volume_bytes: Option<u64>,
    build_cache_bytes: Option<u64>,
    exclusive_cache_bytes: Option<u64>,
    app_image_bytes: Option<u64>,
    total_bytes: Option<u64>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DockerMetrics {
    sampled_at: DateTime<Utc>,
    cpu_percent: Option<f64>,
    load_average: [f64; 3],
    memory: Capacity,
    disk: Capacity,
    services: Option<Vec<Service>>,
    services_sampled_at: Option<DateTime<Utc>>,
    storage: Option<DockerStorage>,
    storage_sampled_at: Option<DateTime<Utc>>,
}

async fn docker_metrics() -> Option<DockerMetrics> {
    let bytes = tokio::fs::read("/metrics/snapshot.json").await.ok()?;
    let mut data: DockerMetrics = serde_json::from_slice(&bytes).ok()?;
    let now = Utc::now();
    if (now - data.sampled_at).num_milliseconds() > 60_000
        || data
            .cpu_percent
            .is_some_and(|cpu| !(0.0..=100.0).contains(&cpu))
    {
        return None;
    }
    if data
        .services_sampled_at
        .is_some_and(|sample| (now - sample).num_milliseconds() > 300_000)
    {
        data.services = None;
        data.services_sampled_at = None;
    }
    if data
        .storage_sampled_at
        .is_some_and(|sample| (now - sample).num_milliseconds() > 300_000)
    {
        data.storage = None;
        data.storage_sampled_at = None;
    }
    Some(data)
}

async fn capacity(path: PathBuf) -> Option<Capacity> {
    if path.as_os_str().is_empty() {
        return None;
    }
    tokio::task::spawn_blocking(move || {
        let disk = nix::sys::statvfs::statvfs(&path).ok()?;
        #[allow(clippy::unnecessary_cast)] // The integer width depends on the platform.
        Some(Capacity {
            total_bytes: (disk.blocks() as u64).checked_mul(disk.fragment_size() as u64)?,
            available_bytes: (disk.blocks_available() as u64)
                .checked_mul(disk.fragment_size() as u64)?,
        })
    })
    .await
    .ok()
    .flatten()
}

async fn metrics(State(app): State<App>, _: Admin) -> Json<Value> {
    let (presence, docker, releases_disk) = tokio::join!(
        read::<f64>(
            app.request(Method::POST, "/rest/v1/rpc/admin_online_users")
                .json(&json!({}))
        ),
        docker_metrics(),
        capacity(app.releases.clone())
    );
    Json(json!({"onlineUsers": presence.ok(), "docker": docker, "releasesDisk": releases_disk}))
}

#[derive(Deserialize, Serialize, Eq, PartialEq, Hash)]
#[serde(rename_all = "camelCase")]
enum Module {
    Kaban,
    Passwords,
    Finances,
    Relationships,
    Team,
    Projects,
    Contracts,
    Spaces,
    Chat,
    SharedVaults,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    database_bytes: u64,
    file_bytes: u64,
}

async fn module_storage(State(app): State<App>, _: Admin) -> Json<Value> {
    let (usage, releases) = tokio::join!(
        read::<HashMap<Module, Usage>>(
            app.request(Method::POST, "/rest/v1/rpc/admin_module_storage")
                .json(&json!({}))
        ),
        releases::asset_storage(&app)
    );
    Json(json!({
        "modules": usage.ok(), "releaseBytes": releases.as_ref().map(|(bytes, _)| bytes),
        "releasePlatformBytes": releases.map(|(_, platforms)| platforms)
    }))
}
