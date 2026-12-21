use std::{
    collections::{HashMap, HashSet},
    io::{Cursor, Read, Write},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Multipart, Path, State, multipart::MultipartRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::{
    ApiResult, App, Error,
    auth::Account,
    postgrest, project_documents as docs, vault_data as vd,
    vaults::{Body, payload},
};

const MAX_ARCHIVE: usize = 100 * 1024 * 1024;
const MANIFEST: &str = ".magnat-documents.json";
const FORMAT: &str = "magnat-project-documents-v1";

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/projects/{id}/documents/export", post(export))
        .route("/api/projects/{id}/documents/{file}/extract", post(extract))
        .merge(
            Router::new()
                .route("/api/projects/{id}/documents/import", post(import))
                .layer(DefaultBodyLimit::max(MAX_ARCHIVE + 1024 * 1024)),
        )
}

pub(crate) struct Entry {
    pub(crate) path: String,
    pub(crate) bytes: Option<Bytes>,
}

fn invalid_archive(message: &'static str) -> Error {
    Error(StatusCode::BAD_REQUEST, message)
}

fn archive_error() -> Error {
    invalid_archive("Не удалось прочитать ZIP")
}

pub(crate) fn read_archive(bytes: Bytes) -> ApiResult<Vec<Entry>> {
    if bytes.is_empty() || bytes.len() > MAX_ARCHIVE {
        return Err(invalid_archive("ZIP должен быть не больше 100 МБ"));
    }
    let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(|_| archive_error())?;
    if zip.has_duplicate_names() {
        return Err(invalid_archive("В архиве обнаружены повторяющиеся пути"));
    }
    if zip.len() > 1001 {
        return Err(invalid_archive(
            "В архиве допускается до 500 файлов и 500 папок",
        ));
    }
    let mut entries = Vec::new();
    let mut total = 0;
    let mut paths = HashSet::new();
    for index in 0..zip.len() {
        let header = zip.by_index_data(index).map_err(|_| archive_error())?;
        if header.encrypted() {
            return Err(invalid_archive("Архивы с паролем не поддерживаются"));
        }
        if header.is_symlink() {
            return Err(invalid_archive(
                "Символические ссылки в архиве не поддерживаются",
            ));
        }
        let directory = header.is_dir();
        let name = header.name().map_err(|_| archive_error())?;
        let path = name.strip_suffix('/').unwrap_or(&name);
        let mut parts = path.split('/');
        let first = parts.next().unwrap_or("");
        let drive = first.as_bytes().get(1) == Some(&b':')
            && first
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic);
        if drive
            || path.split('/').count() > if directory { 20 } else { 21 }
            || !docs::file_name(&mut json!(first))
            || parts.any(|part| !docs::file_name(&mut json!(part)))
        {
            return Err(invalid_archive("В архиве обнаружен недопустимый путь"));
        }
        let path = path.to_owned();
        if !paths.insert(path.clone()) {
            return Err(invalid_archive("В архиве обнаружены повторяющиеся пути"));
        }
        let bytes = if directory {
            None
        } else {
            let maximum = docs::MAX_BYTES.min(MAX_ARCHIVE - total);
            if header.size() > maximum as u64 {
                return Err(invalid_archive(
                    "После распаковки: до 20 МБ на файл и до 100 МБ суммарно",
                ));
            }
            let size = header.size() as usize;
            let file = zip.by_index(index).map_err(|_| archive_error())?;
            let mut data = Vec::with_capacity(size);
            file.take(maximum as u64 + 1)
                .read_to_end(&mut data)
                .map_err(|_| invalid_archive("Архив повреждён"))?;
            if data.len() != size {
                return Err(invalid_archive("Архив повреждён"));
            }
            total += size;
            Some(Bytes::from(data))
        };
        entries.push(Entry { path, bytes });
    }
    Ok(entries)
}

fn folder_path<'a>(folders: &'a [Value], mut id: Option<&'a str>) -> ApiResult<Vec<&'a Value>> {
    let missing = || Error(StatusCode::NOT_FOUND, "Папка не найдена");
    let mut path: Vec<&Value> = Vec::new();
    while let Some(current) = id {
        if path.len() == 20 || path.iter().any(|folder| folder["id"] == current) {
            return Err(missing());
        }
        let folder = folders
            .iter()
            .find(|folder| folder["id"] == current)
            .ok_or_else(missing)?;
        path.push(folder);
        id = folder["parentId"].as_str();
    }
    path.reverse();
    Ok(path)
}

fn names(path: &[&Value]) -> String {
    path.iter()
        .filter_map(|folder| folder["name"].as_str())
        .collect::<Vec<_>>()
        .join("/")
}

async fn import(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Json<Value>> {
    let project = docs::project_id(&project)?;
    docs::rows(&app, user.id, project, None).await?;
    let invalid = || invalid_archive("Выберите ZIP-архив и папку назначения");
    let mut body = body.map_err(|_| invalid())?;
    let mut bytes = None;
    let mut folder = None;
    while let Some(field) = body
        .next_field()
        .await
        .map_err(|error| Error(error.status(), "Некорректный архив"))?
    {
        match field.name() {
            Some("file") if bytes.is_none() => {
                if !field
                    .file_name()
                    .is_some_and(|name| name.to_ascii_lowercase().ends_with(".zip"))
                {
                    return Err(invalid());
                }
                bytes = Some(
                    field
                        .bytes()
                        .await
                        .map_err(|error| Error(error.status(), "Некорректный архив"))?,
                );
            }
            Some("folderId") if folder.is_none() => {
                folder = Some(field.text().await.map_err(|_| invalid())?)
            }
            _ => {}
        }
    }
    let folder = docs::folder_id(folder.as_ref()).map_err(|_| invalid())?;
    import_archive(&app, user.id, project, folder, bytes.ok_or_else(invalid)?).await
}

async fn extract(
    State(app): State<App>,
    user: Account,
    Path((project, id)): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let project = docs::project_id(&project)?;
    let row = docs::one(&app, user.id, project, docs::file_id(&id)?).await?;
    let input = vd::request(
        payload(body)?,
        &[
            ("folderId", |value| value.is_null() || vd::uuid(value)),
            ("revision", vd::revision),
        ],
        &[],
    )?;
    if !row
        .metadata(&app, project)?
        .name
        .to_ascii_lowercase()
        .ends_with(".zip")
    {
        return Err(invalid_archive("Распаковка доступна для ZIP"));
    }
    if crate::vaults::rev(&input["revision"]) != row.revision {
        return Err(Error(
            StatusCode::CONFLICT,
            "Архив изменился. Обновите список.",
        ));
    }
    let bytes = docs::collected(docs::fetch_file(&app, &row.path).await?).await?;
    import_archive(&app, user.id, project, input["folderId"].as_str(), bytes).await
}

#[derive(Deserialize)]
struct Manifest {
    format: String,
    files: Vec<Value>,
}

fn manifest_metadata(bytes: &[u8]) -> Option<HashMap<String, Value>> {
    let manifest: Manifest = serde_json::from_slice(bytes).ok()?;
    if manifest.format != FORMAT {
        return None;
    }
    manifest
        .files
        .into_iter()
        .map(|file| {
            let path = file["path"].as_str()?.to_owned();
            let metadata = vd::request(
                json!({
                    "name":file["name"],"description":file["description"],"tags":file["tags"],
                }),
                &[
                    ("name", docs::file_name),
                    ("description", |value| vd::text(value, 0, 4000)),
                    ("tags", docs::tags),
                ],
                &[],
            )
            .ok()?;
            Some((path, metadata))
        })
        .collect()
}

async fn import_archive(
    app: &App,
    actor: Uuid,
    project: &str,
    target: Option<&str>,
    bytes: Bytes,
) -> ApiResult<Json<Value>> {
    docs::permission(app, actor, project, "Нет прав на импорт файлов").await?;
    let folders = docs::folder_rows(app, actor, project).await?;
    let depth = folder_path(&folders, target)?.len();
    let mut entries = tokio::task::spawn_blocking(move || read_archive(bytes))
        .await
        .map_err(|_| archive_error())??;
    let mut metadata = HashMap::new();
    if let Some((index, catalog)) = entries.iter().enumerate().find_map(|(index, entry)| {
        (entry.path == MANIFEST)
            .then_some(entry.bytes.as_deref())
            .flatten()
            .and_then(manifest_metadata)
            .map(|catalog| (index, catalog))
    }) {
        metadata = catalog;
        entries.remove(index);
    }
    if entries.is_empty() {
        return Err(invalid_archive("Архив не содержит файлов или папок"));
    }
    let mut known: HashMap<_, _> = folders
        .iter()
        .filter_map(|folder| {
            let id = folder["id"].as_str()?.to_owned();
            let key = (
                folder["parentId"].as_str().map(str::to_owned),
                docs::normalized_name(folder["name"].as_str()?),
            );
            Some((key, id))
        })
        .collect();
    let mut new_folders = Vec::new();
    let mut files = Vec::new();
    for entry in entries {
        let parts: Vec<_> = entry.path.split('/').collect();
        let folders = parts.len() - usize::from(entry.bytes.is_some());
        if depth + folders > 20 {
            return Err(invalid_archive("Путь превышает 20 уровней папок"));
        }
        let mut parent = target.map(str::to_owned);
        for name in &parts[..folders] {
            let key = (parent.clone(), docs::normalized_name(name));
            let id = if let Some(id) = known.get(&key) {
                id.clone()
            } else {
                let id = Uuid::new_v4().to_string();
                new_folders.push(docs::folder_data(
                    app,
                    project,
                    &id,
                    name,
                    parent.as_deref(),
                )?);
                known.insert(key, id.clone());
                id
            };
            parent = Some(id);
        }
        if let Some(bytes) = entry.bytes {
            let data = metadata.get(&entry.path);
            let name = data
                .and_then(|data| data["name"].as_str())
                .unwrap_or(parts[folders]);
            let description = data
                .and_then(|data| data["description"].as_str())
                .unwrap_or("");
            let tags = data
                .map(|data| data["tags"].clone())
                .unwrap_or_else(|| json!([]));
            let id = Uuid::new_v4().to_string();
            let path = format!("{project}/{id}/{}", Uuid::new_v4());
            let encrypted = app.seal(&json!({"name":name,"description":description,"tags":tags,"size":bytes.len(),"type":"application/octet-stream"}), &docs::context(project, &id), 1)?;
            files.push((
                path.clone(),
                json!({"id":id,"path":path,"folderId":parent,"encryptedData":encrypted}),
                bytes,
            ));
        }
    }
    let total = files.len();
    let mut staged = Vec::with_capacity(total);
    let mut uploaded = Vec::with_capacity(total);
    for (path, data, bytes) in files {
        if let Err(error) = docs::put_file(app, &path, bytes).await {
            staged.push(path);
            discard(app, &staged).await;
            return Err(error);
        }
        staged.push(path);
        uploaded.push(data);
    }
    let folder_count = new_folders.len();
    if let Err(error) = postgrest::rpc(
        app,
        "project_document_import",
        json!({"p_actor":actor,"p_project":project,"p_folders":new_folders,"p_files":uploaded}),
    )
    .await
    {
        if error.rejected {
            discard(app, &staged).await;
        }
        return Err(docs::error(&error.message));
    }
    Ok(Json(json!({"files":total,"folders":folder_count})))
}

async fn discard(app: &App, paths: &[String]) {
    docs::discard(app, &paths.iter().map(String::as_str).collect::<Vec<_>>()).await;
}

async fn export(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Response> {
    let project = docs::project_id(&project)?;
    let rows = docs::rows(&app, user.id, project, None).await?;
    let folders = docs::folder_rows(&app, user.id, project).await?;
    let input = vd::request(
        payload(body)?,
        &[("folderId", |value| value.is_null() || vd::uuid(value))],
        &[("fileIds", |value| vd::array(value, 0, 500, vd::uuid))],
    )?;
    let target = input["folderId"].as_str();
    let base = folder_path(&folders, target)?.len();
    let selection = input["fileIds"].as_array();
    if selection.is_some_and(|ids| ids.iter().any(|id| !rows.iter().any(|row| *id == row.id))) {
        return Err(Error(
            StatusCode::NOT_FOUND,
            "Файл не найден или недоступен",
        ));
    }
    let mut entries = Vec::new();
    let mut paths = HashSet::from([MANIFEST.to_owned()]);
    let mut tree = HashSet::new();
    for folder in &folders {
        let id = folder["id"].as_str().ok_or_else(|| docs::error(""))?;
        let path = folder_path(&folders, Some(id))?;
        if target.is_none_or(|target| path.iter().any(|folder| folder["id"] == target)) {
            tree.insert(id);
            if selection.is_none() && target != Some(id) {
                let path = names(&path[base..]);
                paths.insert(path.clone());
                entries.push(Entry { path, bytes: None });
            }
        }
    }
    let mut files = Vec::new();
    let mut total = 0usize;
    for row in rows {
        if selection.map_or_else(
            || {
                row.folder_id.as_deref() == target
                    || row.folder_id.as_deref().is_some_and(|id| tree.contains(id))
            },
            |ids| ids.iter().any(|id| *id == row.id),
        ) {
            let metadata = row.metadata(&app, project)?;
            total = total.saturating_add(metadata.size);
            files.push((row, metadata));
        }
    }
    if total > MAX_ARCHIVE {
        return Err(Error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Экспортируйте папку меньшего размера: до 100 МБ за один раз",
        ));
    }
    let mut manifest = Vec::new();
    total = 0;
    for (row, metadata) in files {
        let path = folder_path(&folders, row.folder_id.as_deref())?;
        let mut parent = names(&path[if selection.is_some() { 0 } else { base }..]);
        if !parent.is_empty() {
            parent.push('/');
        }
        let mut path = format!("{parent}{}", metadata.name);
        let mut suffix = 1;
        while !paths.insert(path.clone()) {
            path = format!("{parent}{suffix} — {}", metadata.name);
            suffix += 1;
        }
        let failure = || Error::unavailable("Не удалось прочитать файл");
        let bytes = docs::collected(
            docs::fetch_file(&app, &row.path)
                .await
                .map_err(|_| failure())?,
        )
        .await
        .map_err(|_| failure())?;
        total += bytes.len();
        if total > MAX_ARCHIVE {
            return Err(Error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Размер экспорта превышает 100 МБ",
            ));
        }
        manifest.push(json!({"path":path,"name":metadata.name,"description":metadata.description,"tags":metadata.tags}));
        entries.push(Entry {
            path,
            bytes: Some(bytes),
        });
    }
    entries.push(Entry {
        path: MANIFEST.into(),
        bytes: Some(Bytes::from(
            json!({"format":FORMAT,"files":manifest}).to_string(),
        )),
    });
    let bytes = tokio::task::spawn_blocking(move || write_archive(entries))
        .await
        .map_err(|_| Error::unavailable("Не удалось создать ZIP"))??;
    Ok((
        [
            (header::CONTENT_TYPE, "application/zip"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename*=UTF-8''project-documents.zip",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}

pub(crate) fn write_archive(entries: Vec<Entry>) -> ApiResult<Vec<u8>> {
    let failed = || Error::unavailable("Не удалось создать ZIP");
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for entry in entries {
        if let Some(bytes) = entry.bytes {
            zip.start_file(&entry.path, options).map_err(|_| failed())?;
            zip.write_all(&bytes).map_err(|_| failed())?;
        } else {
            zip.add_directory(&entry.path, options)
                .map_err(|_| failed())?;
        }
    }
    let bytes = zip.finish().map_err(|_| failed())?.into_inner();
    if bytes.len() > MAX_ARCHIVE {
        return Err(Error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "ZIP больше 100 МБ. Экспортируйте документы по папкам.",
        ));
    }
    Ok(bytes)
}
