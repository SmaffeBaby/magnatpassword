use std::collections::HashSet;

use axum::{
    Json, Router,
    body::{Body as StreamBody, Bytes},
    extract::{DefaultBodyLimit, Multipart, Path, Query, State, multipart::MultipartRejection},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use futures_util::stream;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    ApiResult, App, Error,
    auth::Account,
    crypto::Encrypted,
    postgrest, projects, read, vault_data as vd,
    vaults::{Body, payload, rev},
};

pub(crate) const MAX_BYTES: usize = 20 * 1024 * 1024;
const MULTIPART_LIMIT: usize = 21_135_360;
const BUCKET: &str = "/storage/v1/object/project-documents";
const CLEANUP: &str = "/rest/v1/project_document_cleanup";

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/projects/{id}/documents", get(list))
        .route(
            "/api/projects/{id}/documents/{file}",
            put(metadata).delete(remove),
        )
        .route("/api/projects/{id}/documents/{file}/access", put(access))
        .route("/api/projects/{id}/documents/{file}/history", get(history))
        .route(
            "/api/projects/{id}/documents/{file}/transfer",
            post(transfer),
        )
        .route("/api/projects/{id}/documents/{file}/content", get(download))
        .route(
            "/api/projects/{id}/documents/delete",
            post(remove_selection),
        )
        .route(
            "/api/projects/{id}/documents/folders",
            get(folders).post(folder_action),
        )
        .route(
            "/api/projects/{id}/documents/folders/{folder}/deletion",
            get(folder_plan).delete(folder_delete),
        )
        .merge(
            Router::new()
                .route("/api/projects/{id}/documents", post(upload))
                .route("/api/projects/{id}/documents/{file}/content", put(replace))
                .layer(DefaultBodyLimit::max(MULTIPART_LIMIT)),
        )
}

pub(crate) fn error(message: &str) -> Error {
    let known = [
        (
            "FOLDER_NOT_FOUND",
            StatusCode::NOT_FOUND,
            "Папка не найдена",
        ),
        (
            "FOLDER_EXISTS",
            StatusCode::CONFLICT,
            "Папка с таким названием уже существует",
        ),
        (
            "FOLDER_NOT_EMPTY",
            StatusCode::CONFLICT,
            "Сначала переместите или удалите содержимое папки",
        ),
        (
            "FOLDER_LIMIT",
            StatusCode::BAD_REQUEST,
            "В проекте можно создать до 500 папок",
        ),
        (
            "FOLDER_DEPTH",
            StatusCode::BAD_REQUEST,
            "Допускается до 20 уровней папок",
        ),
        (
            "FILE_NOT_FOUND",
            StatusCode::NOT_FOUND,
            "Файл не найден или недоступен",
        ),
        (
            "FILE_LIMIT",
            StatusCode::BAD_REQUEST,
            "В проекте можно сохранить до 500 файлов",
        ),
        ("INVALID_FILE", StatusCode::BAD_REQUEST, "Некорректный файл"),
    ];
    known
        .into_iter()
        .find(|(code, _, _)| message.contains(code))
        .map(|(_, code, message)| Error(code, message))
        .unwrap_or_else(|| projects::project_error(message))
}

async fn rpc(app: &App, name: &str, data: Value) -> ApiResult<Value> {
    postgrest::rpc(app, name, data)
        .await
        .map_err(|failure| error(&failure.message))
}

pub(crate) fn project_id(value: &str) -> ApiResult<&str> {
    if vd::uuid_text(value) {
        Ok(value)
    } else {
        Err(Error(StatusCode::BAD_REQUEST, "Некорректный проект"))
    }
}

pub(crate) fn file_id(value: &str) -> ApiResult<&str> {
    if vd::uuid_text(value) {
        Ok(value)
    } else {
        Err(Error(StatusCode::BAD_REQUEST, "Некорректный файл"))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Row {
    pub(crate) folder_id: Option<String>,
    pub(crate) id: String,
    encrypted_data: Encrypted,
    pub(crate) path: String,
    pub(crate) revision: i64,
    created_at: String,
    updated_at: String,
    created_by: Option<String>,
    last_changed_by: Option<String>,
    pub(crate) permission: String,
    can_manage: bool,
    default_permission: Option<String>,
    members: Option<Vec<Value>>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Metadata {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) tags: Vec<String>,
    pub(crate) size: usize,
    #[serde(rename = "type")]
    pub(crate) media_type: String,
}

pub(crate) fn context(project: &str, id: &str) -> String {
    format!("project-document:{project}:{id}")
}

impl Row {
    pub(crate) fn metadata(&self, app: &App, project: &str) -> ApiResult<Metadata> {
        app.open(self.encrypted_data.clone(), &context(project, &self.id), 1)
    }
    pub(crate) fn serialize(&self, app: &App, project: &str) -> ApiResult<Value> {
        let metadata = self.metadata(app, project)?;
        Ok(json!({
            "name": metadata.name, "description": metadata.description, "tags": metadata.tags,
            "size": metadata.size, "type": metadata.media_type, "folderId": self.folder_id,
            "id": self.id, "revision": self.revision, "createdAt": self.created_at, "updatedAt": self.updated_at,
            "createdBy": self.created_by, "lastChangedBy": self.last_changed_by, "permission": self.permission,
            "canManage": self.can_manage, "defaultPermission": self.default_permission, "members": self.members,
        }))
    }
}

pub(crate) async fn rows(
    app: &App,
    actor: Uuid,
    project: &str,
    id: Option<&str>,
) -> ApiResult<Vec<Row>> {
    let data = rpc(
        app,
        "project_documents_read",
        json!({"p_actor": actor, "p_project": project, "p_file": id}),
    )
    .await?;
    if data.is_null() {
        return Ok(vec![]);
    }
    serde_json::from_value(data)
        .map_err(|_| Error::unavailable("Не удалось загрузить документы проекта"))
}
pub(crate) async fn one(app: &App, actor: Uuid, project: &str, id: &str) -> ApiResult<Row> {
    rows(app, actor, project, Some(id))
        .await?
        .into_iter()
        .next()
        .ok_or(Error(
            StatusCode::NOT_FOUND,
            "Файл не найден или недоступен",
        ))
}

#[derive(Deserialize)]
struct Cleanup {
    path: String,
}

fn storage_path(path: &str) -> ApiResult<String> {
    let mut url = reqwest::Url::parse("http://storage.invalid").unwrap();
    {
        let mut segments = url.path_segments_mut().unwrap();
        segments.extend(BUCKET.trim_start_matches('/').split('/'));
        for segment in path.split('/') {
            if segment.is_empty() || matches!(segment, "." | "..") {
                return Err(Error(StatusCode::NOT_FOUND, "Файл недоступен"));
            }
            segments.push(segment);
        }
    }
    Ok(url.path().into())
}

pub(crate) async fn cleanup(app: &App) {
    let Ok(data) = read::<Vec<Cleanup>>(app.request(Method::GET, CLEANUP).query(&[
        ("select", "path"),
        ("order", "created_at.asc"),
        ("limit", "20"),
    ]))
    .await
    else {
        return;
    };
    if data.is_empty() {
        return;
    }
    let paths: Vec<_> = data.iter().map(|row| row.path.as_str()).collect();
    if !delete_storage(app, &paths).await {
        return;
    }
    let quoted = paths
        .iter()
        .map(|path| format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\"")))
        .collect::<Vec<_>>()
        .join(",");
    let _ = app
        .request(Method::DELETE, CLEANUP)
        .query(&[("path", format!("in.({quoted})"))])
        .send()
        .await;
}

async fn delete_storage(app: &App, paths: &[&str]) -> bool {
    app.request(Method::DELETE, BUCKET)
        .json(&json!({"prefixes": paths}))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

pub(crate) async fn discard(app: &App, paths: &[&str]) {
    if paths.is_empty() || delete_storage(app, paths).await {
        return;
    }
    let records: Vec<_> = paths.iter().map(|path| json!({"path": path})).collect();
    let _ = app
        .request(Method::POST, CLEANUP)
        .header("Prefer", "resolution=ignore-duplicates")
        .json(&records)
        .send()
        .await;
}

pub(crate) async fn fetch_file(app: &App, path: &str) -> ApiResult<reqwest::Response> {
    app.request(Method::GET, &storage_path(path)?)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error(StatusCode::NOT_FOUND, "Файл недоступен"))
}

pub(crate) async fn put_file(app: &App, path: &str, data: Bytes) -> ApiResult<()> {
    app.request(Method::POST, &storage_path(path)?)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header("x-upsert", "false")
        .body(data)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::unavailable("Не удалось загрузить файл в хранилище"))?;
    Ok(())
}

pub(crate) fn attachment(file: &str, response: reqwest::Response) -> ApiResult<Response> {
    let disposition = format!(
        "attachment; filename*=UTF-8''{}",
        percent_encoding::utf8_percent_encode(file, percent_encoding::NON_ALPHANUMERIC)
    );
    let body = stream::try_unfold(response, |mut response| async move {
        response
            .chunk()
            .await
            .map(|chunk| chunk.map(|bytes| (bytes, response)))
    });
    let disposition = HeaderValue::from_str(&disposition).map_err(|_| Error::invalid())?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (header::CONTENT_DISPOSITION, disposition),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        StreamBody::from_stream(body),
    )
        .into_response())
}

async fn list(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
) -> ApiResult<Json<Vec<Value>>> {
    let project = project_id(&project)?;
    let records = rows(&app, user.id, project, None)
        .await?
        .iter()
        .map(|row| row.serialize(&app, project))
        .collect::<ApiResult<Vec<_>>>()?;
    cleanup(&app).await;
    Ok(Json(records))
}

#[derive(Deserialize)]
struct RevisionQuery {
    revision: Option<i64>,
}

async fn download(
    State(app): State<App>,
    user: Account,
    Path((project, id)): Path<(String, String)>,
    query: Result<Query<RevisionQuery>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<Response> {
    let (project, id) = (project_id(&project)?, file_id(&id)?);
    let row = one(&app, user.id, project, id).await?;
    let Query(query) =
        query.map_err(|_| Error(StatusCode::BAD_REQUEST, "Некорректная версия файла"))?;
    if let Some(revision) = query.revision {
        if revision <= 0 {
            return Err(Error(StatusCode::BAD_REQUEST, "Некорректная версия файла"));
        }
        if revision != row.revision {
            return Err(Error(
                StatusCode::CONFLICT,
                "Файл изменился. Обновите список и откройте его заново.",
            ));
        }
    }
    let metadata = row.metadata(&app, project)?;
    attachment(&metadata.name, fetch_file(&app, &row.path).await?)
}

async fn history(
    State(app): State<App>,
    user: Account,
    Path((project, id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let (project, id) = (project_id(&project)?, file_id(&id)?);
    let data = rpc(
        &app,
        "project_document_history_read",
        json!({"p_actor": user.id,"p_project": project,"p_file": id}),
    )
    .await?;
    Ok(Json(if data.is_null() { json!([]) } else { data }))
}

async fn mutate(
    app: &App,
    user: Uuid,
    project: &str,
    id: &str,
    revision: i64,
    action: &str,
    data: Value,
) -> Result<Value, postgrest::Failure> {
    postgrest::rpc(app, "project_document_mutate", json!({
        "p_actor": user, "p_project": project, "p_file": id, "p_revision": revision, "p_action": action, "p_data": data
    })).await
}

pub(crate) fn file_name(value: &mut Value) -> bool {
    vd::trimmed(value, 1, 240)
        && value.as_str().is_some_and(|s| {
            s != "."
                && s != ".."
                && !s
                    .chars()
                    .any(|ch| ch <= '\u{001f}' || matches!(ch, '/' | '\\'))
        })
}
pub(crate) fn tags(value: &mut Value) -> bool {
    vd::array(value, 0, 20, |v| vd::trimmed(v, 1, 50))
}

async fn metadata(
    State(app): State<App>,
    user: Account,
    Path((project, id)): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (project, id) = (project_id(&project)?, file_id(&id)?);
    let row = one(&app, user.id, project, id).await?;
    let input = vd::request(
        payload(body)?,
        &[
            ("name", file_name),
            ("description", |v| vd::text(v, 0, 4000)),
            ("tags", tags),
            ("revision", vd::revision),
        ],
        &[],
    )?;
    let mut data = row.metadata(&app, project)?;
    data.name = input["name"].as_str().unwrap().into();
    data.description = input["description"].as_str().unwrap().into();
    data.tags = serde_json::from_value(input["tags"].clone()).unwrap();
    let sealed = app.seal(&data, &context(project, id), 1)?;
    mutate(
        &app,
        user.id,
        project,
        id,
        rev(&input["revision"]),
        "metadata",
        json!({"encryptedData": sealed}),
    )
    .await
    .map_err(|failure| error(&failure.message))?;
    Ok(Json(json!({"ok": true})))
}

async fn access(
    State(app): State<App>,
    user: Account,
    Path((project, id)): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (project, id) = (project_id(&project)?, file_id(&id)?);
    one(&app, user.id, project, id).await?;
    let input = vd::request(
        payload(body)?,
        &[
            ("revision", vd::revision),
            ("defaultPermission", |v| {
                vd::one_of(v, &["inherit", "hidden", "viewer", "editor"])
            }),
            ("members", |v| {
                vd::array(v, 0, 500, |v| {
                    vd::object(
                        v,
                        &[
                            ("userId", vd::uuid),
                            ("permission", |v| {
                                vd::one_of(v, &["hidden", "viewer", "editor"])
                            }),
                        ],
                        &[],
                    )
                })
            }),
        ],
        &[],
    )?;
    if !unique(&input["members"], "userId") {
        return Err(Error::invalid());
    }
    mutate(
        &app,
        user.id,
        project,
        id,
        rev(&input["revision"]),
        "access",
        json!({
            "defaultPermission": input["defaultPermission"], "members": input["members"]
        }),
    )
    .await
    .map_err(|failure| error(&failure.message))?;
    Ok(Json(json!({"ok": true})))
}

async fn remove(
    State(app): State<App>,
    user: Account,
    Path((project, id)): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (project, id) = (project_id(&project)?, file_id(&id)?);
    one(&app, user.id, project, id).await?;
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
    .map_err(|failure| error(&failure.message))?;
    cleanup(&app).await;
    Ok(Json(json!({"ok": true})))
}

pub(crate) fn unique(value: &Value, field: &str) -> bool {
    let mut seen = HashSet::new();
    value.as_array().is_none_or(|rows| {
        rows.iter()
            .all(|row| seen.insert(row[field].as_str().unwrap()))
    })
}

async fn remove_selection(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let project = project_id(&project)?;
    rows(&app, user.id, project, None).await?;
    let input = vd::request(
        payload(body)?,
        &[],
        &[
            ("files", |v| {
                vd::array(v, 0, 500, |v| {
                    vd::object(v, &[("id", vd::uuid), ("revision", vd::revision)], &[])
                })
            }),
            ("folders", |v| {
                vd::array(v, 0, 500, |v| {
                    vd::object(
                        v,
                        &[
                            ("id", vd::uuid),
                            ("revision", vd::revision),
                            ("token", |v| {
                                v.as_str().is_some_and(|token| {
                                    token.len() == 32
                                        && token
                                            .bytes()
                                            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                                })
                            }),
                        ],
                        &[],
                    )
                })
            }),
        ],
    )?;
    let files = vd::values(&input, "files");
    let folders = vd::values(&input, "folders");
    if (files.is_empty() && folders.is_empty())
        || !unique(&input["files"], "id")
        || !unique(&input["folders"], "id")
    {
        return Err(Error::invalid());
    }
    let result = postgrest::rpc(&app, "project_document_selection_delete", json!({
        "p_actor": user.id, "p_project": project, "p_files": files, "p_folders": folders
    })).await.map_err(|failure| if failure.message.contains("REVISION_CONFLICT") {
        Error(StatusCode::CONFLICT, "Выбранные файлы или содержимое папок изменились. Проверьте список и подтвердите удаление заново.")
    } else { error(&failure.message) })?;
    cleanup(&app).await;
    Ok(Json(result))
}

pub(crate) async fn permission(
    app: &App,
    actor: Uuid,
    project: &str,
    failure: &'static str,
) -> ApiResult<()> {
    let value = rpc(
        app,
        "project_section_permission",
        json!({"p_actor": actor, "p_id": project, "p_section": "documents"}),
    )
    .await?;
    if vd::one_of(&value, &["owner", "editor"]) {
        Ok(())
    } else {
        Err(Error(StatusCode::FORBIDDEN, failure))
    }
}

async fn transfer(
    State(app): State<App>,
    user: Account,
    Path((project, id)): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (project, id) = (project_id(&project)?, file_id(&id)?);
    let row = one(&app, user.id, project, id).await?;
    let input = vd::request(
        payload(body)?,
        &[
            ("action", |v| vd::one_of(v, &["move", "copy"])),
            ("folderId", |v| v.is_null() || vd::uuid(v)),
            ("revision", vd::revision),
        ],
        &[],
    )?;
    if rev(&input["revision"]) != row.revision {
        return Err(Error(
            StatusCode::CONFLICT,
            "Файл изменился. Обновите список.",
        ));
    }
    if input["action"] == "move" {
        mutate(
            &app,
            user.id,
            project,
            id,
            row.revision,
            "move",
            json!({"folderId": input["folderId"]}),
        )
        .await
        .map_err(|failure| error(&failure.message))?;
        return Ok(Json(json!({"id": id})));
    }
    permission(&app, user.id, project, "Нет прав на создание копии").await?;
    let response = fetch_file(&app, &row.path).await?;
    let bytes = collected(response).await?;
    let new_id = Uuid::new_v4().to_string();
    store(
        &app,
        user.id,
        project,
        &new_id,
        (row.metadata(&app, project)?, bytes),
        0,
        json!({
            "folderId": input["folderId"], "sourceId": id, "sourceRevision": row.revision
        }),
    )
    .await
}

pub(crate) async fn collected(mut response: reqwest::Response) -> ApiResult<Bytes> {
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Error(StatusCode::NOT_FOUND, "Файл недоступен"))?
    {
        if data.len().saturating_add(chunk.len()) > MAX_BYTES {
            return Err(Error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Размер файла превышает 20 МБ",
            ));
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data.into())
}

pub(crate) struct Upload {
    pub(crate) file_name: String,
    pub(crate) media_type: String,
    pub(crate) bytes: Bytes,
    pub(crate) fields: std::collections::HashMap<String, String>,
}

pub(crate) fn truncated(value: &str, max: usize) -> String {
    let mut size = 0;
    value
        .chars()
        .take_while(|ch| {
            size += ch.len_utf16();
            size <= max
        })
        .collect()
}

pub(crate) async fn form(body: Result<Multipart, MultipartRejection>) -> ApiResult<Upload> {
    let mut body = body.map_err(|_| Error(StatusCode::BAD_REQUEST, "Выберите непустой файл"))?;
    let mut file = None;
    let mut fields = std::collections::HashMap::new();
    while let Some(field) = body
        .next_field()
        .await
        .map_err(|err| Error(err.status(), "Некорректное вложение"))?
    {
        let key = field.name().unwrap_or("").to_owned();
        if key == "file" && file.is_none() {
            let raw = field
                .file_name()
                .filter(|name| !name.is_empty())
                .ok_or(Error(StatusCode::BAD_REQUEST, "Выберите непустой файл"))?;
            let name = truncated(
                &raw.replace(|ch: char| ch <= '\u{001f}' || matches!(ch, '/' | '\\'), "_"),
                240,
            );
            let name = name.trim().to_owned();
            let media = truncated(
                field.content_type().unwrap_or("application/octet-stream"),
                255,
            );
            let bytes = field
                .bytes()
                .await
                .map_err(|err| Error(err.status(), "Некорректное вложение"))?;
            if bytes.is_empty() {
                return Err(Error(StatusCode::BAD_REQUEST, "Выберите непустой файл"));
            }
            if bytes.len() > MAX_BYTES {
                return Err(Error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Файл должен быть не больше 20 МБ",
                ));
            }
            if !file_name(&mut json!(name)) {
                return Err(Error(StatusCode::BAD_REQUEST, "Некорректное имя файла"));
            }
            file = Some((name, media, bytes));
        } else if matches!(
            key.as_str(),
            "revision"
                | "folderId"
                | "saveToDocuments"
                | "blockId"
                | "cardId"
                | "fileId"
                | "kind"
                | "source"
                | "token"
                | "targetId"
                | "projectId"
                | "vaultId"
        ) && !fields.contains_key(&key)
        {
            let value = field
                .text()
                .await
                .map_err(|err| Error(err.status(), "Некорректное вложение"))?;
            fields.insert(key, value);
        }
    }
    let (file_name, media_type, bytes) =
        file.ok_or(Error(StatusCode::BAD_REQUEST, "Выберите непустой файл"))?;
    Ok(Upload {
        file_name,
        media_type,
        bytes,
        fields,
    })
}

pub(crate) fn folder_id(value: Option<&String>) -> ApiResult<Option<&str>> {
    match value.map(String::as_str).filter(|s| !s.is_empty()) {
        Some(id) if vd::uuid_text(id) => Ok(Some(id)),
        Some(_) => Err(Error(StatusCode::BAD_REQUEST, "Некорректная папка")),
        None => Ok(None),
    }
}

async fn upload(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Json<Value>> {
    let project = project_id(&project)?;
    rows(&app, user.id, project, None).await?;
    permission(&app, user.id, project, "Нет прав на загрузку файлов").await?;
    let form = form(body).await?;
    let folder = folder_id(form.fields.get("folderId"))?;
    let metadata = Metadata {
        name: form.file_name,
        media_type: form.media_type,
        description: String::new(),
        tags: Vec::new(),
        size: form.bytes.len(),
    };
    store(
        &app,
        user.id,
        project,
        &Uuid::new_v4().to_string(),
        (metadata, form.bytes),
        0,
        json!({"folderId": folder}),
    )
    .await
}

async fn replace(
    State(app): State<App>,
    user: Account,
    Path((project, id)): Path<(String, String)>,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Json<Value>> {
    let (project, id) = (project_id(&project)?, file_id(&id)?);
    let row = one(&app, user.id, project, id).await?;
    if !matches!(row.permission.as_str(), "owner" | "editor") {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Нет прав на редактирование файла",
        ));
    }
    let form = form(body).await?;
    let revision = form
        .fields
        .get("revision")
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|revision| *revision > 0)
        .ok_or(Error(StatusCode::BAD_REQUEST, "Укажите версию файла"))?;
    if row.revision != revision {
        return Err(Error(
            StatusCode::CONFLICT,
            "Файл изменён другим участником. Скачайте вашу копию и откройте актуальную версию.",
        ));
    }
    let folder = folder_id(form.fields.get("folderId"))?;
    let mut metadata = row.metadata(&app, project)?;
    metadata.name = form.file_name;
    metadata.size = form.bytes.len();
    metadata.media_type = form.media_type;
    store(
        &app,
        user.id,
        project,
        id,
        (metadata, form.bytes),
        revision,
        json!({"folderId": folder}),
    )
    .await
}

pub(crate) async fn store(
    app: &App,
    actor: Uuid,
    project: &str,
    id: &str,
    file: (Metadata, Bytes),
    revision: i64,
    mut extra: Value,
) -> ApiResult<Json<Value>> {
    let (metadata, bytes) = file;
    let encrypted = app.seal(&metadata, &context(project, id), 1)?;
    let path = format!("{project}/{id}/{}", Uuid::new_v4());
    put_file(app, &path, bytes).await?;
    extra["encryptedData"] = json!(encrypted);
    extra["id"] = json!(id);
    extra["path"] = json!(path);
    let action = if revision > 0 { "replace" } else { "create" };
    if let Err(failure) = mutate(app, actor, project, id, revision, action, extra).await {
        // A transport failure can come after the transaction commits. Keep its file
        // intact unless PostgREST confirms rejection.
        if failure.rejected {
            discard(app, &[&path]).await;
        }
        return Err(error(&failure.message));
    }
    cleanup(app).await;
    Ok(Json(json!({"id": id})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Folder {
    id: String,
    parent_id: Option<String>,
    revision: i64,
    encrypted_data: Encrypted,
}

async fn folders(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
) -> ApiResult<Json<Vec<Value>>> {
    let project = project_id(&project)?;
    rows(&app, user.id, project, None).await?;
    Ok(Json(folder_rows(&app, user.id, project).await?))
}

pub(crate) async fn folder_rows(app: &App, actor: Uuid, project: &str) -> ApiResult<Vec<Value>> {
    let result = rpc(
        app,
        "project_document_folders_read",
        json!({"p_actor":actor,"p_project":project}),
    )
    .await?;
    let entries: Vec<Folder> = serde_json::from_value::<Option<_>>(result)
        .map_err(|_| error(""))?
        .unwrap_or_default();
    entries.into_iter().map(|row|{
        let data:Value=app.open(row.encrypted_data,&format!("project-folder:{project}:{}",row.id),1)?;
        Ok(json!({"id":row.id,"parentId":row.parent_id,"revision":row.revision,"name":data["name"]}))
    }).collect()
}

pub(crate) fn normalized_name(name: &str) -> String {
    icu_normalizer::ComposingNormalizer::new_nfc()
        .normalize(name)
        .to_lowercase()
}

pub(crate) fn folder_data(
    app: &App,
    project: &str,
    id: &str,
    name: &str,
    parent: Option<&str>,
) -> ApiResult<Value> {
    let normalized = normalized_name(name);
    let name_key = app.vault_hash(&format!("folder:{project}:{normalized}"))?;
    let encrypted = app.seal(
        &json!({"name":name}),
        &format!("project-folder:{project}:{id}"),
        1,
    )?;
    Ok(json!({"id":id,"parentId":parent,"encryptedData":encrypted,"nameKey":name_key}))
}

async fn folder_action(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let project = project_id(&project)?;
    rows(&app, user.id, project, None).await?;
    let input = vd::request(
        payload(body)?,
        &[("action", |v| vd::one_of(v, &["create", "rename", "delete"]))],
        &[
            ("id", vd::uuid),
            ("revision", vd::revision),
            ("parentId", |v| v.is_null() || vd::uuid(v)),
            ("name", file_name),
        ],
    )?;
    let action = input["action"].as_str().unwrap();
    let (id, revision) = if action == "create" {
        (Uuid::new_v4().to_string(), 0)
    } else {
        let id = input["id"]
            .as_str()
            .filter(|_| input.get("revision").is_some())
            .ok_or(Error(StatusCode::BAD_REQUEST, "Укажите папку и версию"))?;
        (id.to_owned(), rev(&input["revision"]))
    };
    let data = if action == "delete" {
        json!({})
    } else {
        let name = input["name"]
            .as_str()
            .ok_or(Error(StatusCode::BAD_REQUEST, "Укажите название папки"))?;
        folder_data(&app, project, &id, name, input["parentId"].as_str())?
    };
    rpc(
        &app,
        "project_document_folder_mutate",
        json!({"p_actor":user.id,"p_project":project,"p_folder":id,
        "p_revision":revision,"p_action":action,"p_data":data}),
    )
    .await?;
    Ok(Json(json!({"id":id})))
}

fn validate_folder(folder: &str) -> ApiResult<&str> {
    if vd::uuid_text(folder) {
        Ok(folder)
    } else {
        Err(Error(StatusCode::BAD_REQUEST, "Некорректная папка"))
    }
}

async fn folder_plan(
    State(app): State<App>,
    user: Account,
    Path((project, folder)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let project = project_id(&project)?;
    rows(&app, user.id, project, None).await?;
    let folder = validate_folder(&folder)?;
    rpc(
        &app,
        "project_document_folder_delete_plan",
        json!({"p_actor":user.id,"p_project":project,"p_folder":folder}),
    )
    .await
    .map(Json)
}

async fn folder_delete(
    State(app): State<App>,
    user: Account,
    Path((project, folder)): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let project = project_id(&project)?;
    rows(&app, user.id, project, None).await?;
    let folder = validate_folder(&folder)?;
    let input = vd::request(
        payload(body)?,
        &[
            ("revision", vd::revision),
            ("token", |v| {
                v.as_str().is_some_and(|s| {
                    s.len() == 32 && s.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
                })
            }),
        ],
        &[],
    )?;
    let result = postgrest::rpc(
        &app,
        "project_document_folder_mutate",
        json!({"p_actor":user.id,"p_project":project,"p_folder":folder,
        "p_revision":input["revision"],"p_action":"delete-tree","p_data":{"token":input["token"]}}),
    )
    .await
    .map_err(|failure| {
        if failure.message.contains("REVISION_CONFLICT") {
            Error(
                StatusCode::CONFLICT,
                "Содержимое папки изменилось. Обновите информацию и подтвердите удаление заново.",
            )
        } else {
            error(&failure.message)
        }
    })?;
    cleanup(&app).await;
    Ok(Json(result))
}
