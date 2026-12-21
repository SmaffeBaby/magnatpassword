use std::collections::{HashMap, HashSet};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State, multipart::MultipartRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use chrono::{DateTime, TimeDelta, Utc};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    ApiResult, App, Error,
    auth::Account,
    crypto::Encrypted,
    postgrest, project_documents as docs, projects, read, team, vault_data as vd,
    vaults::{self, Body, in_list, payload},
};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .merge(crate::chat_messages::routes())
        .route("/api/chats", get(directory))
        .route("/api/chats/forward", post(crate::chat_forward::send))
        .route("/api/chats/direct", post(direct))
        .route("/api/chats/people", get(team::chat_directory))
        .route("/api/chats/task-sources", get(task_sources))
        .route("/api/projects/{id}/chats", get(project_list).post(create))
        .route("/api/projects/{id}/chats/{chat}", put(manage))
        .route(
            "/api/projects/{id}/chats/{chat}/preferences",
            put(preferences),
        )
        .route("/api/projects/{id}/chats/{chat}/read", put(mark_read))
        .route(
            "/api/projects/{id}/chats/{chat}/typing",
            get(typing).post(set_typing),
        )
        .route(
            "/api/projects/{id}/chats/{chat}/participants",
            get(participants),
        )
        .route(
            "/api/projects/{id}/chats/{chat}/files/from-project",
            post(from_project),
        )
        .route(
            "/api/projects/{id}/chats/{chat}/header",
            get(header).put(set_header),
        )
        .route(
            "/api/projects/{id}/chats/{chat}/messages/selectable",
            get(selectable),
        )
        .route(
            "/api/projects/{id}/chats/{chat}/messages/delete",
            post(remove_messages),
        )
        .route(
            "/api/projects/{id}/chats/{chat}/messages/{message}",
            axum::routing::delete(remove_message).put(crate::chat_messages::edit),
        )
        .route(
            "/api/projects/{id}/chats/{chat}/messages/{message}/interact",
            post(interact),
        )
        .route(
            "/api/projects/{id}/chats/{chat}/files/{file}",
            get(file).delete(remove_file),
        )
        .merge(
            Router::new()
                .route("/api/projects/{id}/chats/{chat}/files", post(upload))
                .route("/api/projects/{id}/chats/{chat}/files/{file}", put(replace))
                .layer(DefaultBodyLimit::max(21_135_360)),
        )
}

pub(crate) fn error(message: &str) -> Error {
    let known = [
        (
            "REVISION_CONFLICT",
            StatusCode::CONFLICT,
            "Данные беседы изменились. Обновите их и повторите действие.",
        ),
        (
            "MESSAGE_NOT_FOUND",
            StatusCode::NOT_FOUND,
            "Сообщение удалено или недоступно",
        ),
        (
            "POLL_CLOSED",
            StatusCode::CONFLICT,
            "Голосование уже завершено",
        ),
        (
            "CHAT_NOT_FOUND",
            StatusCode::NOT_FOUND,
            "Беседа не найдена или вы больше не её участник",
        ),
        (
            "INVALID_CHAT",
            StatusCode::BAD_REQUEST,
            "Проверьте название, участников и содержимое сообщения",
        ),
        (
            "CHAT_LIMIT",
            StatusCode::BAD_REQUEST,
            "В проекте можно создать до 100 бесед",
        ),
        (
            "PASSWORD_NOT_FOUND",
            StatusCode::NOT_FOUND,
            "Выбранный пароль удалён из проекта",
        ),
        (
            "FILE_LIMIT",
            StatusCode::BAD_REQUEST,
            "Слишком много неотправленных вложений. Отправьте или уберите их.",
        ),
    ];
    known
        .into_iter()
        .find(|(code, _, _)| message.contains(code))
        .map(|(_, code, text)| Error(code, text))
        .unwrap_or_else(|| docs::error(message))
}

async fn rpc(app: &App, user: Uuid, name: &str, mut data: Value) -> ApiResult<Value> {
    data["p_actor"] = json!(user);
    postgrest::rpc(app, name, data)
        .await
        .map_err(|failure| error(&failure.message))
}

pub(crate) struct Scope {
    pub(crate) project: String,
    pub(crate) chat: String,
}

impl Scope {
    fn new(project: String, chat: String) -> ApiResult<Self> {
        project_id(&project)?;
        if !vd::uuid_text(&chat) {
            return Err(Error(StatusCode::BAD_REQUEST, "Некорректная беседа"));
        }
        Ok(Self { project, chat })
    }

    fn args(&self, mut extra: Value) -> Value {
        extra["p_project"] = json!(project_arg(&self.project));
        extra["p_chat"] = json!(self.chat);
        extra
    }

    pub(crate) async fn check(app: &App, user: Uuid, args: (String, String)) -> ApiResult<Self> {
        let scope = Self::new(args.0, args.1)?;
        scope
            .call(app, user, "project_chat_check", json!({}))
            .await?;
        Ok(scope)
    }

    pub(crate) async fn call(
        &self,
        app: &App,
        user: Uuid,
        name: &str,
        extra: Value,
    ) -> ApiResult<Value> {
        rpc(app, user, name, self.args(extra)).await
    }

    pub(crate) fn file_context(&self, file: &str) -> String {
        format!("project-chat-file:{}:{}:{file}", self.project, self.chat)
    }
}

fn project_id(project: &str) -> ApiResult<&str> {
    if project == "personal" {
        Ok(project)
    } else {
        docs::project_id(project)
    }
}
pub(crate) fn project_arg(project: &str) -> Option<&str> {
    (project != "personal").then_some(project)
}

fn file_id(id: &str) -> ApiResult<&str> {
    if vd::uuid_text(id) {
        Ok(id)
    } else {
        Err(Error(StatusCode::BAD_REQUEST, "Некорректное вложение"))
    }
}

pub(crate) fn message_id(id: &str) -> ApiResult<&str> {
    if vd::uuid_text(id) {
        Ok(id)
    } else {
        Err(Error(StatusCode::BAD_REQUEST, "Некорректное сообщение"))
    }
}

pub(crate) fn ok() -> Json<Value> {
    Json(json!({"ok": true}))
}

async fn direct(State(app): State<App>, user: Account, body: Body) -> ApiResult<Json<Value>> {
    let input = vd::request(payload(body)?, &[("userId", vd::uuid)], &[])?;
    rpc(
        &app,
        user.id,
        "chat_direct_create",
        json!({"p_peer": input["userId"]}),
    )
    .await
    .map(Json)
}

async fn project_list(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let project = project_arg(project_id(&project)?);
    rpc(
        &app,
        user.id,
        "project_chat_list",
        json!({"p_project": project}),
    )
    .await
    .map(Json)
}

fn management(value: Value, existing: bool) -> ApiResult<Value> {
    let rules = [
        (
            "name",
            (|v| vd::trimmed(v, 1, 120)) as fn(&mut Value) -> bool,
        ),
        ("members", |v| vd::array(v, 0, 100, vd::uuid)),
    ];
    if existing {
        vd::request(
            value,
            &[rules[0], rules[1], ("revision", vd::revision)],
            &[],
        )
    } else {
        vd::request(value, &rules, &[])
    }
}

fn members(input: &Value) -> Vec<&str> {
    let mut seen = HashSet::new();
    vd::values(input, "members")
        .iter()
        .filter_map(Value::as_str)
        .filter(|id| seen.insert(*id))
        .collect()
}

async fn create(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let scope = Scope::new(project, Uuid::new_v4().to_string())?;
    let input = management(payload(body)?, false)?;
    scope
        .call(
            &app,
            user.id,
            "project_chat_manage",
            json!({
                "p_revision": 0, "p_name": input["name"], "p_members": members(&input)
            }),
        )
        .await
        .map(Json)
}

async fn manage(
    State(app): State<App>,
    user: Account,
    Path(path): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, path).await?;
    let input = management(payload(body)?, true)?;
    scope.call(&app, user.id, "project_chat_manage", json!({
        "p_revision": input["revision"], "p_name": input["name"], "p_members": members(&input)
    })).await.map(Json)
}

async fn preferences(
    State(app): State<App>,
    user: Account,
    Path(path): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, path).await?;
    let input = vd::request(payload(body)?, &[("muted", |v| v.is_boolean())], &[])?;
    scope
        .call(
            &app,
            user.id,
            "project_chat_preferences",
            json!({"p_muted": input["muted"]}),
        )
        .await?;
    Ok(ok())
}

async fn mark_read(
    State(app): State<App>,
    user: Account,
    Path(path): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, path).await?;
    let input = vd::request(
        payload(body)?,
        &[("seq", |v| {
            v.as_u64().is_some_and(|seq| seq <= 9_007_199_254_740_991)
        })],
        &[],
    )?;
    scope
        .call(
            &app,
            user.id,
            "project_chat_mark_read",
            json!({"p_seq": input["seq"]}),
        )
        .await?;
    Ok(ok())
}

async fn typing(
    State(app): State<App>,
    user: Account,
    Path(path): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, path).await?;
    scope
        .call(&app, user.id, "chat_typing_get", json!({}))
        .await
        .map(Json)
}

async fn set_typing(
    State(app): State<App>,
    user: Account,
    Path(path): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, path).await?;
    let input = vd::request(payload(body)?, &[("active", |v| v.is_boolean())], &[])?;
    scope
        .call(
            &app,
            user.id,
            "chat_typing_set",
            json!({"p_active": input["active"]}),
        )
        .await?;
    Ok(ok())
}

async fn selectable(
    State(app): State<App>,
    user: Account,
    Path(path): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, path).await?;
    scope
        .call(&app, user.id, "chat_selectable", json!({}))
        .await
        .map(Json)
}

async fn header(
    State(app): State<App>,
    user: Account,
    Path((project, chat)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let scope = Scope::new(project, chat)?;
    let result = scope
        .call(&app, user.id, "project_chat_header", json!({}))
        .await?;
    let Some(peer) = result["peerId"].as_str() else {
        return Ok(Json(
            json!({"avatar": result["avatar"].as_str().unwrap_or(""), "peer": null}),
        ));
    };
    let people = team::by_ids(&app, user.id, &[peer.to_owned()])
        .await
        .map_err(|_| Error::unavailable("Не удалось загрузить профиль собеседника"))?;
    let person = people.first();
    Ok(Json(json!({"avatar":"","peer":{
        "name":person.and_then(|value|value["fullName"].as_str()).unwrap_or(""),
        "avatarUrl":person.and_then(|value|value["avatarUrl"].as_str()).unwrap_or(""),
        "lastSeenAt":result["lastSeenAt"],"online":result["online"]
    }})))
}

async fn set_header(
    State(app): State<App>,
    user: Account,
    Path((project, chat)): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let scope = Scope::new(project, chat)?;
    let input = vd::request(
        payload(body)?,
        &[("revision", vd::revision), ("avatar", projects::avatar)],
        &[],
    )?;
    scope
        .call(
            &app,
            user.id,
            "project_chat_set_avatar",
            json!({"p_revision": input["revision"],"p_avatar":input["avatar"]}),
        )
        .await?;
    Ok(Json(json!({"avatar":input["avatar"]})))
}

#[derive(Deserialize)]
struct Device {
    user_id: String,
    last_seen: String,
}

async fn participants(
    State(app): State<App>,
    user: Account,
    Path(path): Path<(String, String)>,
) -> ApiResult<Json<Vec<Value>>> {
    let scope = Scope::check(&app, user.id, path).await?;
    let chats = rpc(
        &app,
        user.id,
        "project_chat_list",
        json!({"p_project":project_arg(&scope.project)}),
    )
    .await?;
    let current = chats
        .as_array()
        .and_then(|list| list.iter().find(|chat| chat["id"] == scope.chat))
        .ok_or(Error(StatusCode::NOT_FOUND, "Беседа недоступна"))?;
    let ids: Vec<_> = vd::values(current, "members")
        .iter()
        .filter_map(|member| member["userId"].as_str())
        .map(str::to_owned)
        .collect();
    if ids.is_empty() {
        return Ok(Json(vec![]));
    }
    let devices = read::<Vec<Device>>(app.request(Method::GET, "/rest/v1/account_devices").query(
        &[
            ("select", "user_id,last_seen".into()),
            ("user_id", in_list(&ids)),
            ("order", "last_seen.desc".into()),
        ],
    ));
    let (people, devices) = tokio::join!(team::by_ids(&app, user.id, &ids), devices);
    let unavailable = || Error::unavailable("Не удалось загрузить участников беседы");
    let people = people.map_err(|_| unavailable())?;
    let mut seen = HashMap::new();
    for device in devices.map_err(|_| unavailable())? {
        seen.entry(device.user_id).or_insert(device.last_seen);
    }
    let recent = Utc::now() - TimeDelta::seconds(75);
    Ok(Json(ids.iter().map(|id| {
        let person=people.iter().find(|row| row["id"] == *id);
        let last=seen.get(id);
        json!({"userId":id,"name":person.and_then(|v| v["fullName"].as_str()).filter(|v|!v.is_empty()).unwrap_or("Участник"),
            "avatarUrl":person.and_then(|v|v["avatarUrl"].as_str()).unwrap_or(""),"lastSeenAt":last,
            "online":last.and_then(|date|DateTime::parse_from_rfc3339(date).ok()).is_some_and(|date|date>=recent)})
    }).collect()))
}

async fn interact(
    State(app): State<App>,
    user: Account,
    Path((project, chat, id)): Path<(String, String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, (project, chat)).await?;
    let message = message_id(&id)?;
    let input = payload(body)?;
    let boolean = (|v: &mut Value| v.is_boolean()) as fn(&mut Value) -> bool;
    let input = match input["action"].as_str() {
        Some("pin") => vd::request(
            input,
            &[("action", |v| *v == "pin"), ("value", boolean)],
            &[],
        ),
        Some("vote") => vd::request(
            input,
            &[
                ("action", |v| *v == "vote"),
                ("itemId", |v| v.is_null() || vd::uuid(v)),
            ],
            &[],
        ),
        Some("todo") => vd::request(
            input,
            &[
                ("action", |v| *v == "todo"),
                ("itemId", vd::uuid),
                ("value", boolean),
            ],
            &[],
        ),
        Some("close-poll") => vd::request(input, &[("action", |v| *v == "close-poll")], &[]),
        _ => return Err(Error::invalid()),
    }?;
    scope.call(&app,user.id,"project_chat_interact",json!({
        "p_message":message,"p_action":input["action"],"p_item":input["itemId"],"p_value":input["value"].as_bool().unwrap_or(false)
    })).await?;
    Ok(ok())
}

async fn remove_message(
    State(app): State<App>,
    user: Account,
    Path((project, chat, id)): Path<(String, String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, (project, chat)).await?;
    let message = message_id(&id)?;
    let input = vd::request(payload(body)?, &[("revision", vd::revision)], &[])?;
    scope
        .call(
            &app,
            user.id,
            "project_chat_message_change",
            json!({"p_message":message,"p_revision":input["revision"],"p_action":"delete"}),
        )
        .await?;
    docs::cleanup(&app).await;
    Ok(ok())
}

async fn remove_messages(
    State(app): State<App>,
    user: Account,
    Path(path): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, path).await?;
    let input = vd::request(
        payload(body)?,
        &[("messages", |v| {
            vd::array(v, 1, 5000, |v| {
                vd::object(v, &[("id", vd::uuid), ("revision", vd::revision)], &[])
            })
        })],
        &[],
    )?;
    if !docs::unique(&input["messages"], "id") {
        return Err(Error::invalid());
    }
    let output = scope
        .call(
            &app,
            user.id,
            "project_chat_delete_many",
            json!({"p_messages":input["messages"]}),
        )
        .await?;
    docs::cleanup(&app).await;
    Ok(Json(output))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    id: String,
    document_id: Option<String>,
    encrypted_data: Encrypted,
    path: String,
    revision: Option<i64>,
    created_by: Option<String>,
}

async fn stored_file(app: &App, user: Uuid, scope: &Scope, id: &str) -> ApiResult<File> {
    let value = scope
        .call(app, user, "project_chat_file_read", json!({"p_file":id}))
        .await?;
    serde_json::from_value(value).map_err(|_| Error::unavailable("Не удалось открыть вложение"))
}

#[derive(Deserialize)]
struct FileQuery {
    revision: Option<String>,
    meta: Option<String>,
}

async fn file(
    State(app): State<App>,
    user: Account,
    Path((project, chat, id)): Path<(String, String, String)>,
    Query(query): Query<FileQuery>,
) -> ApiResult<Response> {
    let scope = Scope::check(&app, user.id, (project, chat)).await?;
    let file = stored_file(&app, user.id, &scope, file_id(&id)?).await?;
    if let Some(revision) = query.revision
        && revision.parse::<i64>().ok() != file.revision
    {
        return Err(Error(
            StatusCode::CONFLICT,
            "Файл изменился. Обновите беседу и откройте его заново.",
        ));
    }
    let metadata: docs::Metadata =
        app.open(file.encrypted_data, &scope.file_context(&file.id), 1)?;
    if query.meta.as_deref() == Some("1") {
        return Ok(Json(file_meta(
            metadata,
            &file.id,
            file.document_id,
            file.revision.unwrap_or(1),
            file.created_by.as_deref() == Some(&user.id.to_string()),
        ))
        .into_response());
    }
    let response = docs::fetch_file(&app, &file.path)
        .await
        .map_err(|_| Error(StatusCode::NOT_FOUND, "Вложение недоступно"))?;
    docs::attachment(&metadata.name, response)
}

pub(crate) fn file_meta(
    data: docs::Metadata,
    id: &str,
    document: Option<String>,
    revision: i64,
    can_edit: bool,
) -> Value {
    json!({"name":data.name,"description":data.description,"tags":data.tags,"size":data.size,"type":data.media_type,
        "id":id,"documentId":document,"revision":revision,"canEdit":can_edit})
}

async fn remove_file(
    State(app): State<App>,
    user: Account,
    Path((project, chat, id)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, (project, chat)).await?;
    scope
        .call(
            &app,
            user.id,
            "project_chat_file_read",
            json!({"p_file":file_id(&id)?,"p_delete":true}),
        )
        .await?;
    docs::cleanup(&app).await;
    Ok(ok())
}

async fn replace(
    State(app): State<App>,
    user: Account,
    Path((project, chat, id)): Path<(String, String, String)>,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, (project, chat)).await?;
    let current = stored_file(&app, user.id, &scope, file_id(&id)?).await?;
    if current.created_by.as_deref() != Some(&user.id.to_string()) {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Изменять вложение может только добавивший его пользователь",
        ));
    }
    let form = docs::form(body).await?;
    let revision = form
        .fields
        .get("revision")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| *v > 0)
        .ok_or(Error(StatusCode::BAD_REQUEST, "Укажите файл и его версию"))?;
    let mut metadata: docs::Metadata =
        app.open(current.encrypted_data, &scope.file_context(&current.id), 1)?;
    metadata.name = form.file_name;
    metadata.size = form.bytes.len();
    if form.media_type != "application/octet-stream" {
        metadata.media_type = form.media_type;
    }
    let encrypted = app.seal(&metadata, &scope.file_context(&id), 1)?;
    let path = format!(
        "chat/{}/{}/{id}/{}",
        scope.project,
        scope.chat,
        Uuid::new_v4()
    );
    docs::put_file(&app, &path, form.bytes).await?;
    let result = postgrest::rpc(
        &app,
        "chat_file_replace",
        scope.args(json!({
            "p_actor":user.id,"p_file":id,"p_revision":revision,"p_path":path,"p_data":encrypted
        })),
    )
    .await;
    if let Err(failure) = result {
        if failure.rejected {
            docs::discard(&app, &[&path]).await;
        }
        return Err(error(&failure.message));
    }
    docs::cleanup(&app).await;
    Ok(Json(file_meta(
        metadata,
        &id,
        current.document_id,
        revision + 1,
        true,
    )))
}

async fn upload(
    State(app): State<App>,
    user: Account,
    Path(path): Path<(String, String)>,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, path).await?;
    let form = docs::form(body).await?;
    let folder = docs::folder_id(form.fields.get("folderId"))?;
    let copy = form
        .fields
        .get("saveToDocuments")
        .is_some_and(|value| value == "true");
    let metadata = docs::Metadata {
        name: form.file_name,
        description: String::new(),
        tags: vec![],
        size: form.bytes.len(),
        media_type: form.media_type,
    };
    let result = store_file(
        &app,
        user.id,
        &scope,
        &metadata,
        form.bytes,
        if copy {
            FileOrigin::SaveToDocuments(folder)
        } else {
            FileOrigin::Upload
        },
    )
    .await?;
    docs::cleanup(&app).await;
    Ok(Json(file_meta(
        metadata,
        &result.id,
        result.document_id,
        1,
        true,
    )))
}

pub(crate) struct SavedFile {
    pub(crate) id: String,
    document_id: Option<String>,
}

pub(crate) async fn copy_attachment(
    app: &App,
    actor: Uuid,
    source: &Scope,
    target: &Scope,
    id: &str,
) -> ApiResult<SavedFile> {
    let file = stored_file(app, actor, source, file_id(id)?).await?;
    let metadata = app.open(file.encrypted_data, &source.file_context(id), 1)?;
    let bytes = docs::collected(
        docs::fetch_file(app, &file.path)
            .await
            .map_err(|_| Error(StatusCode::NOT_FOUND, "Вложение недоступно"))?,
    )
    .await?;
    store_file(app, actor, target, &metadata, bytes, FileOrigin::Upload).await
}

enum FileOrigin<'a> {
    Upload,
    SaveToDocuments(Option<&'a str>),
    ProjectDocument(&'a str, i64),
}

async fn from_project(
    State(app): State<App>,
    user: Account,
    Path(path): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, path).await?;
    let input = vd::request(
        payload(body)?,
        &[("fileId", vd::uuid), ("revision", vd::revision)],
        &[],
    )?;
    let id = input["fileId"].as_str().ok_or_else(Error::invalid)?;
    let row = docs::one(&app, user.id, docs::project_id(&scope.project)?, id).await?;
    if row.revision != crate::vaults::rev(&input["revision"]) {
        return Err(Error(
            StatusCode::CONFLICT,
            "Документ изменился. Обновите список.",
        ));
    }
    let metadata = row.metadata(&app, &scope.project)?;
    let bytes = docs::collected(docs::fetch_file(&app, &row.path).await?).await?;
    if bytes.is_empty() {
        return Err(Error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Выберите непустой файл до 20 МБ",
        ));
    }
    let result = store_file(
        &app,
        user.id,
        &scope,
        &metadata,
        bytes,
        FileOrigin::ProjectDocument(id, row.revision),
    )
    .await?;
    docs::cleanup(&app).await;
    Ok(Json(file_meta(
        metadata,
        &result.id,
        result.document_id,
        1,
        true,
    )))
}

async fn store_file(
    app: &App,
    actor: Uuid,
    scope: &Scope,
    metadata: &docs::Metadata,
    bytes: Bytes,
    origin: FileOrigin<'_>,
) -> ApiResult<SavedFile> {
    let id = Uuid::new_v4().to_string();
    let encrypted = app.seal(metadata, &scope.file_context(&id), 1)?;
    let document = if let FileOrigin::SaveToDocuments(folder) = origin {
        let id = Uuid::new_v4().to_string();
        let path = format!("{}/{id}/{}", scope.project, Uuid::new_v4());
        let sealed = app.seal(
            metadata,
            &format!("project-document:{}:{id}", scope.project),
            1,
        )?;
        Some((
            path.clone(),
            json!({"id":id,"path":path,"folderId":folder,"encryptedData":sealed}),
        ))
    } else {
        None
    };
    let path = format!(
        "chat/{}/{}/{id}/{}",
        scope.project,
        scope.chat,
        Uuid::new_v4()
    );
    docs::put_file(app, &path, bytes.clone()).await?;
    if let Some((copy, _)) = &document
        && let Err(failure) = docs::put_file(app, copy, bytes).await
    {
        docs::discard(app, &[&path, copy]).await;
        return Err(failure);
    }
    let source = if let FileOrigin::ProjectDocument(file, revision) = origin {
        json!({"id":file,"revision":revision})
    } else {
        Value::Null
    };
    let result=postgrest::rpc(app,"project_chat_file_add",scope.args(json!({
        "p_actor":actor,"p_file":id,"p_data":encrypted,"p_path":path,"p_document":document.as_ref().map(|(_,value)|value),"p_source":source
    }))).await;
    match result {
        Ok(value) => Ok(SavedFile {
            id,
            document_id: value["documentId"].as_str().map(str::to_owned),
        }),
        Err(failure) => {
            if failure.rejected {
                let paths: Vec<_> = std::iter::once(path.as_str())
                    .chain(document.as_ref().map(|(path, _)| path.as_str()))
                    .collect();
                docs::discard(app, &paths).await;
            }
            Err(error(&failure.message))
        }
    }
}

async fn task_sources(State(app): State<App>, user: Account) -> ApiResult<Json<Vec<Value>>> {
    let (projects, members) = tokio::join!(
        postgrest::rpc(&app, "list_projects", json!({"p_actor":user.id})),
        vaults::grants(&app, user.id)
    );
    let failure = || Error::unavailable("Не удалось загрузить доски Кабана");
    let projects = projects.map_err(|_| failure())?;
    let members = members.map_err(|_| failure())?;
    let groups = vaults::groups(&app, &members, false)
        .await
        .map_err(|_| Error::unavailable("Не удалось загрузить доски хранилищ"))?;
    let mut result = vec![json!({"label":"Личный Кабан","value":"personal"})];
    result.extend(projects.as_array().into_iter().flatten().filter(|row| {
        row["permission"]=="owner" || row["sectionPermissions"]["tasks"].as_str().or(row["permission"].as_str())!=Some("hidden")
    }).filter_map(|row|Some(json!({"label":format!("Проект · {}",row["name"].as_str()?),"value":format!("project:{}",row["id"].as_str()?)}))));
    result.extend(groups.iter().map(|row|json!({"label":format!("Хранилище · {}",row.name),"value":format!("vault:{}",row.id)})));
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preview {
    chat_id: String,
    id: String,
    author_id: Option<String>,
    encrypted_data: Encrypted,
}

async fn directory(State(app): State<App>, user: Account) -> ApiResult<Json<Vec<Value>>> {
    let mut rows: Vec<Value> =
        serde_json::from_value(rpc(&app, user.id, "chat_directory", json!({})).await?)
            .map_err(|_| Error::unavailable("Не удалось загрузить беседы"))?;
    let ids: Vec<_> = rows
        .iter()
        .flat_map(|row| vd::values(row, "members"))
        .filter_map(|row| row["userId"].as_str())
        .collect::<HashSet<_>>()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let (people, previews) = tokio::try_join!(
        team::by_ids(&app, user.id, &ids),
        rpc(&app, user.id, "chat_directory_previews", json!({}))
    )?;
    let previews: Vec<Preview> = serde_json::from_value(previews)
        .map_err(|_| Error::unavailable("Не удалось загрузить беседы"))?;
    let mut latest = HashMap::new();
    let actor = user.id.to_string();
    for item in previews {
        let content: Value = app
            .open(
                item.encrypted_data,
                &format!("project-chat:personal:{}:{}", item.chat_id, item.id),
                1,
            )
            .map_err(|_| Error::unavailable("Не удалось расшифровать сообщение"))?;
        let preview = if let Some(text) = content["text"].as_str().filter(|text| !text.is_empty()) {
            text.to_owned()
        } else if let Some(question) = content["poll"]["question"].as_str() {
            format!("Голосование: {question}")
        } else if let Some(title) = content["todo"]["title"].as_str() {
            format!("Список дел: {title}")
        } else if let Some(title) = content["tasks"][0]["title"].as_str() {
            format!("Задача: {title}")
        } else if let Some(title) = content["bookings"][0]["title"].as_str() {
            format!("Бронь: {title}")
        } else if !vd::values(&content, "passwordIds").is_empty()
            || !vd::values(&content, "passwordCopies").is_empty()
        {
            "Пароль".into()
        } else {
            "Вложение".into()
        };
        let prefix = if item.author_id.as_deref() == Some(&actor) {
            "Вы: "
        } else {
            ""
        };
        let sanitized = preview.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut size = 0;
        let text: String = sanitized
            .chars()
            .take_while(|ch| {
                size += ch.len_utf16();
                size <= 180
            })
            .collect();
        latest.insert(item.chat_id, format!("{prefix}{text}"));
    }
    for row in &mut rows {
        let members:Vec<_>=vd::values(row,"members").iter().map(|member| {
            let user=&member["userId"];
            let person=people.iter().find(|person|person["id"]==*user);
            json!({"userId":user,"fullName":person.and_then(|p|p["fullName"].as_str()).filter(|v|!v.is_empty()).unwrap_or("Участник"),
                "avatarUrl":person.and_then(|p|p["avatarUrl"].as_str()).unwrap_or("")})
        }).collect();
        let preview = latest
            .get(row["id"].as_str().unwrap_or_default())
            .cloned()
            .unwrap_or_default();
        row["people"] = json!(members);
        row["lastMessagePreview"] = json!(preview);
    }
    rows.sort_by(|first, last| last["updatedAt"].as_str().cmp(&first["updatedAt"].as_str()));
    Ok(Json(rows))
}
