use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
};

use axum::{
    Json,
    body::Body,
    extract::{Path as Parts, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::Utc;
use regex::Regex;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::{fs, io::AsyncReadExt};
use tokio_util::io::ReaderStream;

use crate::{ApiResult, App, Error, auth::Admin, read};

static VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+$").unwrap());
static ASSET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^Magnat-[A-Za-z0-9_.-]+\.(exe|dmg|apk|ipa|app\.tar\.gz)$").unwrap()
});

#[derive(Deserialize)]
struct Pointer {
    version: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Release {
    version: String,
    notes: String,
    published_at: String,
    downloads: Vec<Download>,
    updates: std::collections::BTreeMap<String, Update>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Download {
    platform: Platform,
    label: String,
    asset: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    signing_expires_at: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Platform {
    Windows,
    Macos,
    Android,
    Ios,
}

#[derive(Deserialize)]
struct Update {
    asset: String,
    signature: String,
}

fn not_found() -> Error {
    Error(StatusCode::NOT_FOUND, "Release unavailable")
}

async fn root(app: &App) -> ApiResult<PathBuf> {
    if app.releases.as_os_str().is_empty() {
        return Err(Error::unavailable("Release SSD is not configured"));
    }
    fs::canonicalize(&app.releases)
        .await
        .map_err(|_| Error::unavailable("Release SSD unavailable"))
}

async fn open_in(root: &Path, relative: &Path) -> ApiResult<(fs::File, u64)> {
    let path = fs::canonicalize(root.join(relative))
        .await
        .map_err(|_| not_found())?;
    if !path.starts_with(root) {
        return Err(not_found());
    }
    let metadata = fs::metadata(&path).await.map_err(|_| not_found())?;
    if !metadata.is_file() {
        return Err(not_found());
    }
    let file = fs::File::open(path).await.map_err(|_| not_found())?;
    let metadata = file.metadata().await.map_err(|_| not_found())?;
    if !metadata.is_file() {
        return Err(not_found());
    }
    Ok((file, metadata.len()))
}

async fn manifest<T: serde::de::DeserializeOwned>(root: &Path, relative: &Path) -> ApiResult<T> {
    let (file, len) = open_in(root, relative).await?;
    if len > 100_000 {
        return Err(not_found());
    }
    let mut bytes = Vec::new();
    file.take(100_001)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| not_found())?;
    if bytes.len() > 100_000 {
        return Err(not_found());
    }
    serde_json::from_slice(&bytes).map_err(|_| not_found())
}

fn valid_date(value: &str) -> bool {
    value.ends_with('Z') && chrono::DateTime::parse_from_rfc3339(value).is_ok()
}

async fn release(root: &Path, version: &str) -> ApiResult<Release> {
    if !VERSION.is_match(version) {
        return Err(not_found());
    }
    let value: Release = manifest(root, &Path::new(version).join("release.json")).await?;
    if value.version != version
        || !(1..=30_000).contains(&value.notes.encode_utf16().count())
        || !valid_date(&value.published_at)
        || value.downloads.iter().any(|entry| {
            !ASSET.is_match(&entry.asset)
                || entry
                    .signing_expires_at
                    .as_deref()
                    .is_some_and(|date| !valid_date(date))
        })
        || value
            .updates
            .values()
            .any(|entry| !ASSET.is_match(&entry.asset) || entry.signature.is_empty())
    {
        return Err(not_found());
    }
    Ok(value)
}

pub(crate) async fn latest(State(app): State<App>) -> ApiResult<Json<serde_json::Value>> {
    let root = root(&app).await?;
    let pointer: Pointer = manifest(&root, Path::new("latest.json"))
        .await
        .map_err(|_| Error(StatusCode::NOT_FOUND, "No published release"))?;
    let data = release(&root, &pointer.version).await?;
    let downloads: Vec<_> = data
        .downloads
        .iter()
        .map(|entry| PublicDownload {
            entry,
            url: format!("/api/releases/files/{}/{}", data.version, entry.asset),
        })
        .collect();
    Ok(Json(json!({ "version": data.version, "notes": data.notes,
        "publishedAt": data.published_at, "downloads": downloads })))
}

#[derive(Serialize)]
struct PublicDownload<'a> {
    #[serde(flatten)]
    entry: &'a Download,
    url: String,
}

pub(crate) async fn file(
    State(app): State<App>,
    Parts((version, name)): Parts<(String, String)>,
) -> ApiResult<Response> {
    let path = root(&app).await?;
    let release = release(&path, &version).await?;
    if !release.downloads.iter().any(|entry| entry.asset == name)
        && !release.updates.values().any(|entry| entry.asset == name)
    {
        return Err(not_found());
    }
    let (file, len) = open_in(&path, &Path::new(&version).join(&name)).await?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")).unwrap(),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (header::CONTENT_LENGTH, HeaderValue::from(len)),
        ],
        Body::from_stream(ReaderStream::new(file)),
    )
        .into_response())
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Plan {
    version: String,
    notes: String,
}

pub(crate) async fn plan(State(app): State<App>, headers: HeaderMap) -> ApiResult<Json<Plan>> {
    let supplied = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.strip_prefix("Bearer ").unwrap_or(value))
        .unwrap_or_default();
    if app.release_token.is_empty()
        || supplied.is_empty()
        || !bool::from(
            Sha256::digest(app.release_token.as_bytes())
                .ct_eq(&Sha256::digest(supplied.as_bytes())),
        )
    {
        return Err(Error(StatusCode::UNAUTHORIZED, "Unauthorized"));
    }
    load_plan(&app)
        .await?
        .map(|stored| Json(stored.plan))
        .ok_or(Error(
            StatusCode::CONFLICT,
            "Сначала сохраните версию и изменения в админ-панели",
        ))
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredPlan {
    #[serde(flatten)]
    plan: Plan,
    #[serde(alias = "updated_at")]
    updated_at: String,
}

async fn load_plan(app: &App) -> ApiResult<Option<StoredPlan>> {
    let rows: Vec<StoredPlan> = read(
        app.request(Method::GET, "/rest/v1/app_release_plan")
            .query(&[("select", "version,notes,updated_at"), ("id", "eq.true")]),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось загрузить настройки релиза"))?;
    Ok(rows.into_iter().next())
}

pub(crate) async fn admin_plan(
    State(app): State<App>,
    _admin: Admin,
) -> ApiResult<Json<serde_json::Value>> {
    Ok(Json(json!({ "plan": load_plan(&app).await? })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlanInput {
    version: String,
    notes: String,
}

pub(crate) async fn save_plan(
    State(app): State<App>,
    Admin(user): Admin,
    body: Result<Json<PlanInput>, JsonRejection>,
) -> ApiResult<Json<serde_json::Value>> {
    let Json(body) = body.map_err(|_| Error::invalid())?;
    let version = body.version.trim();
    let notes = body.notes.trim();
    if !VERSION.is_match(version)
        || version
            .split('.')
            .any(|part| part.len() > 1 && part.starts_with('0'))
        || !(1..=30_000).contains(&notes.encode_utf16().count())
    {
        return Err(Error::invalid());
    }
    app.request(Method::POST, "/rest/v1/app_release_plan")
        .header("Prefer", "resolution=merge-duplicates")
        .json(&json!({
            "id": true, "version": version, "notes": notes,
            "updated_at": Utc::now().to_rfc3339(), "updated_by": user.id
        }))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::unavailable("Не удалось сохранить настройки релиза"))?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Default, Serialize)]
pub(crate) struct PlatformBytes {
    windows: u64,
    macos: u64,
    android: u64,
    ios: u64,
}

pub(crate) async fn asset_storage(app: &App) -> Option<(u64, PlatformBytes)> {
    let mut version_dirs = fs::read_dir(root(app).await.ok()?).await.ok()?;
    let mut totals = PlatformBytes::default();
    while let Some(dir) = version_dirs.next_entry().await.ok()? {
        if !dir.file_type().await.ok()?.is_dir()
            || !VERSION.is_match(dir.file_name().to_str().unwrap_or(""))
        {
            continue;
        }
        let mut entries = fs::read_dir(dir.path()).await.ok()?;
        while let Some(entry) = entries.next_entry().await.ok()? {
            let name = entry.file_name();
            let name = name.to_str().unwrap_or("");
            if !ASSET.is_match(name) || !entry.file_type().await.ok()?.is_file() {
                continue;
            }
            let metadata = fs::symlink_metadata(entry.path()).await.ok()?;
            if !metadata.is_file() {
                continue;
            }
            let size = match name.rsplit('.').next()? {
                "exe" => &mut totals.windows,
                "apk" => &mut totals.android,
                "ipa" => &mut totals.ios,
                _ => &mut totals.macos,
            };
            *size = size.checked_add(metadata.len())?;
        }
    }
    let total = totals
        .windows
        .checked_add(totals.android)?
        .checked_add(totals.ios)?
        .checked_add(totals.macos)?;
    Some((total, totals))
}
