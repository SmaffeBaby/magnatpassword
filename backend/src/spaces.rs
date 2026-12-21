use crate::{
    ApiResult, App, Error,
    auth::Account,
    postgrest, project_documents as docs, projects, read, vault_data as vd,
    vaults::{Body, in_list, payload},
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State, multipart::MultipartRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::DateTime;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const SPACES: &str = "/rest/v1/project_spaces";
const OBJECTS: &str = "/rest/v1/project_space_objects";
const ASSETS: &str = "/rest/v1/project_space_assets";

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/spaces", get(directory))
        .route("/api/projects/{id}/spaces", get(list).post(mutate))
        .route("/api/projects/{id}/spaces/thumbnail", get(thumbnail))
        .route("/api/projects/{id}/spaces/erase", post(erase))
        .route("/api/projects/{id}/spaces/group", post(group_action))
        .route("/api/projects/{id}/spaces/export", get(export))
        .route(
            "/api/projects/{id}/spaces/import",
            post(import).layer(DefaultBodyLimit::max(104_988_672)),
        )
        .route("/api/projects/{id}/spaces/layers", post(layers))
        .route("/api/projects/{id}/spaces/resources", get(resources))
        .route(
            "/api/projects/{id}/spaces/subscriptions",
            get(subscriptions),
        )
        .route("/api/projects/{id}/spaces/{space}/files", get(files))
        .route("/api/projects/{id}/spaces/{space}/files/{file}", get(file))
        .route(
            "/api/projects/{id}/spaces/{space}/files",
            post(upload).layer(DefaultBodyLimit::max(21_135_360)),
        )
}

async fn rpc(app: &App, name: &str, body: Value) -> ApiResult<Value> {
    postgrest::rpc(app, name, body)
        .await
        .map_err(|failure| projects::project_error(&failure.message))
}
async fn catalog(app: &App, user: Uuid, project: &str) -> ApiResult<Value> {
    rpc(
        app,
        "space_catalog",
        json!({"p_actor":user,"p_project":project}),
    )
    .await
}
async fn directory(State(app): State<App>, user: Account) -> ApiResult<Json<Vec<Value>>> {
    let projects = rpc(&app, "list_projects", json!({"p_actor":user.id})).await?;
    let mut result = Vec::new();
    for row in projects.as_array().into_iter().flatten() {
        let id = row["id"].as_str().ok_or_else(Error::invalid)?;
        result.push(json!({"id":id,"name":row["name"],"spaces":catalog(&app,user.id,id).await?}));
    }
    Ok(Json(result))
}
#[derive(Deserialize)]
struct SpaceQuery {
    space: Option<String>,
}
async fn access(app: &App, actor: Uuid, project: &str, space: &str, write: bool) -> ApiResult<()> {
    docs::project_id(project)?;
    if !vd::uuid_text(space) {
        return Err(Error(StatusCode::BAD_REQUEST, "Выберите пространство"));
    }
    let missing = || Error(StatusCode::NOT_FOUND, "Пространство недоступно");
    let rows: Vec<Value> = read(app.request(Method::GET, SPACES).query(&[
        ("select", "project_id".into()),
        ("id", format!("eq.{space}")),
    ]))
    .await
    .map_err(|_| missing())?;
    if rows.first().is_none_or(|row| row["project_id"] != project) {
        return Err(missing());
    }
    let forbidden = || Error(StatusCode::FORBIDDEN, "Нет доступа к пространству");
    let rights = postgrest::rpc(
        app,
        "space_permission",
        json!({"p_actor":actor,"p_space":space}),
    )
    .await
    .map_err(|_| forbidden())?;
    if rights.is_null() || write && !vd::one_of(&rights, &["owner", "editor"]) {
        return Err(forbidden());
    }
    Ok(())
}
fn query_space(query: &SpaceQuery) -> ApiResult<&str> {
    query
        .space
        .as_deref()
        .filter(|value| vd::uuid_text(value))
        .ok_or(Error(StatusCode::BAD_REQUEST, "Выберите пространство"))
}
async fn list(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    Query(query): Query<SpaceQuery>,
) -> ApiResult<Json<Value>> {
    let project = docs::project_id(&project)?;
    let permission = postgrest::rpc(
        &app,
        "project_permission",
        json!({"p_actor":user.id,"p_id":project}),
    )
    .await
    .map_err(|_| Error(StatusCode::NOT_FOUND, "Проект недоступен"))?;
    if permission.is_null() {
        return Err(Error(StatusCode::NOT_FOUND, "Проект недоступен"));
    }
    let spaces = catalog(&app, user.id, project).await?;
    let mut objects = Vec::new();
    if let Some(space) = query.space.filter(|value| !value.is_empty()) {
        if !vd::uuid_text(&space) {
            return Err(Error::invalid());
        }
        if !spaces
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["id"] == space))
        {
            return Err(Error(StatusCode::NOT_FOUND, "Пространство недоступно"));
        }
        loop {
            let page: Vec<Value> = read(app.request(Method::GET, OBJECTS).query(&[
                ("space_id", format!("eq.{space}")),
                ("order", "id.asc".into()),
                ("offset", objects.len().to_string()),
                ("limit", "500".into()),
            ]))
            .await
            .map_err(|_| Error::unavailable("Не удалось загрузить пространство"))?;
            let done = page.len() < 500;
            objects.extend(page);
            if done {
                break;
            }
        }
    }
    Ok(Json(
        json!({"spaces":spaces,"objects":objects,"cursors":[]}),
    ))
}
fn range(value: &Value, min: f64, max: f64) -> bool {
    value
        .as_f64()
        .is_some_and(|value| value.is_finite() && (min..=max).contains(&value))
}
fn integer(value: &Value, min: f64, max: f64) -> bool {
    range(value, min, max) && value.as_f64().unwrap().fract() == 0.0
}
fn coordinate(value: &mut Value) -> bool {
    range(value, -1e7, 1e7)
}
fn rank(value: &mut Value) -> bool {
    integer(value, 1.0, 1e9)
}
fn color(value: &mut Value) -> bool {
    value.as_str().is_some_and(|v| {
        v.len() == 7 && v.starts_with('#') && v[1..].bytes().all(|b| b.is_ascii_hexdigit())
    })
}
fn bool_value(value: &mut Value) -> bool {
    value.is_boolean()
}
fn nullable_uuid(value: &mut Value) -> bool {
    value.is_null() || vd::uuid(value)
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
fn preview(value: &mut Value) -> bool {
    vd::object(
        value,
        &[],
        &[
            ("sheet", |v| vd::text(v, 1, 255)),
            ("rows", |v| integer(v, 1.0, 50.0)),
            ("columns", |v| integer(v, 1.0, 20.0)),
        ],
    )
}
fn event(value: &mut Value) -> bool {
    vd::object(
        value,
        &[
            ("id", vd::uuid),
            ("title", |v| vd::text(v, 1, 200)),
            ("start", |v| {
                v.as_str()
                    .is_some_and(|s| DateTime::parse_from_rfc3339(s).is_ok())
            }),
            ("end", |v| {
                v.as_str()
                    .is_some_and(|s| DateTime::parse_from_rfc3339(s).is_ok())
            }),
            ("color", color),
            ("type", |v| vd::one_of(v, &["event", "range"])),
        ],
        &[],
    ) && DateTime::parse_from_rfc3339(value["start"].as_str().unwrap()).unwrap()
        <= DateTime::parse_from_rfc3339(value["end"].as_str().unwrap()).unwrap()
}
fn web_url(value: &mut Value) -> bool {
    vd::trimmed(value, 1, 2000)
        && value.as_str().is_some_and(|s| {
            let lower = s.to_ascii_lowercase();
            (lower.starts_with("http://") || lower.starts_with("https://"))
                && reqwest::Url::parse(s).is_ok_and(|url| {
                    url.host().is_some() && url.as_str().encode_utf16().count() <= 2000
                })
        })
}
fn width(value: &mut Value) -> bool {
    range(value, 160.0, f64::MAX)
}
fn height(value: &mut Value) -> bool {
    range(value, 100.0, f64::MAX)
}
fn object_data(value: &mut Value) -> bool {
    vd::object(
        value,
        &[],
        &[
            ("layerHidden", bool_value),
            ("layerGroup", |v| *v == true),
            ("parentId", vd::uuid),
            ("layerOrder", rank),
            ("fontSize", |v| integer(v, 8.0, 72.0)),
            ("fontFamily", |v| {
                vd::one_of(v, &["system", "serif", "mono"])
            }),
            ("fontWeight", |v| vd::one_of(v, &["normal", "bold"])),
            ("titlePosition", |v| {
                vd::one_of(
                    v,
                    &[
                        "top-left",
                        "top-center",
                        "top-right",
                        "bottom-left",
                        "bottom-center",
                        "bottom-right",
                    ],
                )
            }),
            ("titleColor", color),
            ("showContent", bool_value),
            ("imageOnly", bool_value),
            ("contentOnly", bool_value),
            ("spreadsheetPreview", preview),
            ("subscriptionSource", source),
            ("calendarEvents", |v| vd::array(v, 0, 200, event)),
            ("contours", |v| integer(v, 1.0, 5.0)),
            ("shape", |v| {
                vd::one_of(
                    v,
                    &[
                        "rectangle",
                        "ellipse",
                        "diamond",
                        "triangle",
                        "hexagon",
                        "pill",
                    ],
                )
            }),
            ("taskId", vd::uuid),
            ("boardId", vd::uuid),
            ("bookingId", vd::uuid),
            ("passwordId", vd::uuid),
            ("chatId", vd::uuid),
            ("personId", vd::uuid),
            ("role", |v| vd::text(v, 0, 200)),
            ("duty", |v| vd::text(v, 0, 2000)),
            ("assetId", vd::uuid),
            ("points", |v| {
                vd::array(v, 1, 3000, |v| vd::array(v, 2, 2, coordinate))
            }),
            ("strokeWidth", |v| range(v, 1.0, 40.0)),
            ("opacity", |v| range(v, 0.1, 1.0)),
            ("description", |v| vd::text(v, 0, 2000)),
            ("userId", vd::uuid),
            ("permission", |v| vd::one_of(v, &["viewer", "editor"])),
            ("targetSpace", vd::uuid),
            ("borderColor", color),
            ("borderWidth", |v| integer(v, 1.0, 16.0)),
            ("width", width),
            ("height", height),
            ("rows", |v| {
                vd::array(v, 1, 50, |v| vd::array(v, 1, 20, |v| vd::text(v, 0, 2000)))
            }),
            ("resolved", bool_value),
            ("kind", |v| {
                vd::one_of(
                    v,
                    &[
                        "note",
                        "todo",
                        "shape",
                        "image",
                        "document",
                        "link",
                        "web-link",
                        "frame",
                        "space",
                        "table",
                        "spec",
                        "comment",
                        "text",
                        "task",
                        "password",
                        "chat",
                        "person",
                        "stroke",
                        "subscription",
                        "calendar",
                        "task-calendar",
                        "task-gantt",
                        "booking",
                        "booking-calendar",
                        "booking-gantt",
                    ],
                )
            }),
            ("url", web_url),
            ("text", |v| vd::text(v, 0, 50000)),
            ("x", coordinate),
            ("y", coordinate),
            ("name", |v| vd::trimmed(v, 1, 120)),
            ("fileId", vd::uuid),
            ("from", vd::uuid),
            ("to", vd::uuid),
            ("color", color),
            ("textColor", color),
            ("lineStyle", |v| {
                vd::one_of(v, &["straight", "dashed", "wavy"])
            }),
            ("arrow", |v| {
                vd::one_of(v, &["none", "forward", "backward", "both"])
            }),
        ],
    ) && (value["kind"] == "frame"
        || value["layerGroup"] != true
            && value["width"].as_f64().unwrap_or_default() <= 2000.0
            && value["height"].as_f64().unwrap_or_default() <= 2000.0)
        && (value["kind"] != "web-link" || value["url"].is_string())
}

async fn mutate(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let project = docs::project_id(&project)?;
    let input = vd::request(
        payload(body)?,
        &[
            ("space", vd::uuid),
            ("id", vd::uuid),
            ("action", |v| {
                vd::one_of(
                    v,
                    &[
                        "create",
                        "rename",
                        "delete-space",
                        "put",
                        "delete",
                        "cursor",
                        "leave",
                        "access",
                        "reply",
                    ],
                )
            }),
        ],
        &[
            ("revision", |v| integer(v, 0.0, i32::MAX as f64)),
            ("data", object_data),
        ],
    )?;
    let data = input.get("data").cloned().unwrap_or_else(|| json!({}));
    match input["action"].as_str().unwrap_or("") {
        "create" | "rename" if !data["name"].is_string() => {
            return Err(Error(StatusCode::BAD_REQUEST, "Укажите название"));
        }
        "put" if !data["kind"].is_string() || !data["x"].is_number() || !data["y"].is_number() => {
            return Err(Error(StatusCode::BAD_REQUEST, "Некорректный объект"));
        }
        "access" if !data["userId"].is_string() || !data["permission"].is_string() => {
            return Err(Error(StatusCode::BAD_REQUEST, "Укажите участника и права"));
        }
        "reply" if data["text"].as_str().is_none_or(|s| s.trim().is_empty()) => {
            return Err(Error(StatusCode::BAD_REQUEST, "Введите комментарий"));
        }
        "put" if data["kind"] == "space" => {
            let target = data["targetSpace"]
                .as_str()
                .filter(|target| input["space"] != *target)
                .ok_or(Error(
                    StatusCode::BAD_REQUEST,
                    "Выберите другое пространство проекта",
                ))?;
            let rows: Vec<Value> = read(app.request(Method::GET, SPACES).query(&[
                ("select", "id".into()),
                ("id", format!("eq.{target}")),
                ("project_id", format!("eq.{project}")),
            ]))
            .await
            .map_err(|_| Error::unavailable("Не удалось загрузить пространство"))?;
            if rows.is_empty() {
                return Err(Error(
                    StatusCode::BAD_REQUEST,
                    "Выберите другое пространство проекта",
                ));
            }
        }
        _ => {}
    }
    rpc(&app,"space_mutate",json!({"p_actor":user.id,"p_project":project,"p_space":input["space"],"p_id":input["id"],"p_action":input["action"],"p_revision":input["revision"].as_f64().unwrap_or_default() as i64,"p_data":data})).await?;
    Ok(Json(json!({"ok":true})))
}
async fn erase(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    Query(query): Query<SpaceQuery>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let space = query_space(&query)?;
    access(&app, user.id, &project, space, true).await?;
    let input = vd::request(
        payload(body)?,
        &[("ids", |v| vd::array(v, 0, 100, vd::uuid))],
        &[],
    )?;
    let ids = vd::values(&input, "ids");
    if !ids.is_empty() {
        app.request(Method::DELETE, OBJECTS)
            .query(&[
                ("space_id", format!("eq.{space}")),
                ("data->>kind", "eq.stroke".into()),
                ("id", in_list(ids.iter().filter_map(Value::as_str))),
            ])
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| Error::unavailable("Не удалось стереть рисунок"))?;
    }
    Ok(Json(json!({"ok":true})))
}
fn version(value: &mut Value) -> bool {
    vd::object(value, &[("id", vd::uuid), ("revision", vd::revision)], &[])
}
fn change(value: &mut Value) -> bool {
    vd::object(
        value,
        &[("id", vd::uuid), ("revision", vd::revision)],
        &[
            ("parentId", nullable_uuid),
            ("layerOrder", rank),
            ("layerHidden", bool_value),
            ("x", coordinate),
            ("y", coordinate),
        ],
    ) && value.as_object().unwrap().len() > 2
}
fn group(value: &mut Value) -> bool {
    vd::object(
        value,
        &[
            ("id", vd::uuid),
            ("parentId", nullable_uuid),
            ("layerOrder", rank),
            ("x", coordinate),
            ("y", coordinate),
            ("width", width),
            ("height", height),
        ],
        &[],
    )
}
async fn layers(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    Query(query): Query<SpaceQuery>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let input = vd::request(
        payload(body)?,
        &[("changes", |v| vd::array(v, 0, 2000, change))],
        &[
            ("group", group),
            ("remove", |v| vd::array(v, 1, 2000, version)),
        ],
    )?;
    if input.get("group").is_some() && input.get("remove").is_some()
        || vd::values(&input, "changes").is_empty() && input.get("remove").is_none()
    {
        return Err(Error::invalid());
    }
    let mut ids = HashSet::new();
    if vd::values(&input, "changes")
        .iter()
        .chain(vd::values(&input, "remove"))
        .chain(input.get("group"))
        .any(|row| !ids.insert(row["id"].as_str().unwrap_or("")))
    {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Один слой указан несколько раз",
        ));
    }
    let space = query_space(&query)?;
    access(&app, user.id, &project, space, true).await?;
    let mut args =
        json!({"p_actor":user.id,"p_project":project,"p_space":space,"p_changes":input["changes"]});
    let function = if input.get("group").is_some() || input.get("remove").is_some() {
        args["p_group"] = input["group"].clone();
        args["p_remove"] = json!(vd::values(&input, "remove"));
        "space_layer_groups_write"
    } else {
        "space_layers_write"
    };
    postgrest::rpc(&app,function,args).await.map_err(|failure|{
        if failure.message.contains("INVALID_SPACE_LAYER"){Error(StatusCode::BAD_REQUEST,"Контур должен быть в этом пространстве. Вложение в себя или свой дочерний контур недоступно.")}
        else{projects::project_error(&failure.message)}
    })?;
    Ok(Json(json!({"ok":true})))
}
async fn resources(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    Query(query): Query<SpaceQuery>,
) -> ApiResult<Json<Value>> {
    let space = query_space(&query)?;
    access(&app, user.id, &project, space, false).await?;
    let rows: Vec<Value> = read(app.request(Method::GET, OBJECTS).query(&[
        ("select", "id,data".into()),
        ("space_id", format!("eq.{space}")),
        ("data->>kind", "eq.task".into()),
        ("limit", "300".into()),
    ]))
    .await
    .map_err(|_| Error::unavailable("Не удалось прочитать карточки"))?;
    let mut output = json!({});
    for row in rows {
        if !vd::uuid_text(row["data"]["taskId"].as_str().unwrap_or(""))
            || !vd::uuid_text(row["data"]["boardId"].as_str().unwrap_or(""))
        {
            continue;
        }
        let task = crate::chat_messages::task(&app, user.id, &row["data"], false).await?;
        if task["available"] == true {
            output[row["id"].as_str().ok_or_else(Error::invalid)?] = json!({"title":task["title"],"completed":task["completed"],"projectId":task["projectId"],"vaultId":task["vaultId"]});
        }
    }
    Ok(Json(output))
}
async fn subscriptions(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    Query(query): Query<SpaceQuery>,
) -> ApiResult<Json<Vec<Value>>> {
    let space = query_space(&query)?;
    access(&app, user.id, &project, space, false).await?;
    Ok(Json(crate::project_passwords::candidates(&app,user.id,true).await?.into_iter().filter(|record|record.entry["kind"]=="subscription").map(|record|json!({"source":record.source,"title":record.entry["title"],"sourceName":record.name,"subscription":record.entry["financeSubscription"]["subscription"]})).collect()))
}
async fn asset_rows(app: &App, space: &str, file: Option<&str>) -> ApiResult<Vec<Value>> {
    let mut request = app
        .request(Method::GET, ASSETS)
        .query(&[("space_id", format!("eq.{space}"))]);
    if let Some(file) = file {
        request = request.query(&[("id", format!("eq.{file}"))]);
    }
    read(request)
        .await
        .map_err(|_| Error::unavailable("Не удалось прочитать файлы"))
}
fn asset_metadata(app: &App, space: &str, row: &Value) -> ApiResult<Value> {
    let id = row["id"].as_str().ok_or_else(Error::invalid)?;
    app.open(
        serde_json::from_value(row["encrypted_data"].clone()).map_err(|_| Error::invalid())?,
        &format!("space-asset:{space}:{id}"),
        1,
    )
}
async fn files(
    State(app): State<App>,
    user: Account,
    Path((project, space)): Path<(String, String)>,
) -> ApiResult<Json<Vec<Value>>> {
    access(&app, user.id, &project, &space, false).await?;
    let rows = asset_rows(&app, &space, None).await?;
    let items = rows
        .iter()
        .map(|row| {
            let mut metadata = asset_metadata(&app, &space, row)?;
            for (key, value) in [
                ("id", row["id"].clone()),
                ("revision", json!(1)),
                ("permission", json!("viewer")),
                ("folderId", Value::Null),
                ("canManage", json!(false)),
                ("createdBy", row["created_by"].clone()),
                ("createdAt", row["created_at"].clone()),
                ("updatedAt", row["created_at"].clone()),
            ] {
                metadata[key] = value;
            }
            Ok(metadata)
        })
        .collect::<ApiResult<Vec<_>>>()?;
    Ok(Json(items))
}
async fn file(
    State(app): State<App>,
    user: Account,
    Path((project, space, id)): Path<(String, String, String)>,
) -> ApiResult<Response> {
    access(&app, user.id, &project, &space, false).await?;
    let id = docs::file_id(&id)?;
    let missing = || Error(StatusCode::NOT_FOUND, "Файл недоступен");
    let rows = asset_rows(&app, &space, Some(id))
        .await
        .map_err(|_| missing())?;
    let path = rows
        .first()
        .and_then(|row| row["path"].as_str())
        .ok_or_else(missing)?;
    let bytes = docs::collected(docs::fetch_file(&app, path).await?).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}
async fn upload(
    State(app): State<App>,
    user: Account,
    Path((project, space)): Path<(String, String)>,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Json<Value>> {
    access(&app, user.id, &project, &space, true).await?;
    let form = docs::form(body).await?;
    let id = Uuid::new_v4().to_string();
    let path = format!("spaces/{project}/{space}/{id}");
    let metadata = json!({"name":form.file_name,"size":form.bytes.len(),"type":form.media_type,"description":"","tags":[]});
    let encrypted = app.seal(&metadata, &format!("space-asset:{space}:{id}"), 1)?;
    docs::put_file(&app, &path, form.bytes).await?;
    if let Err(error) = access(&app, user.id, &project, &space, true).await {
        docs::discard(&app, &[&path]).await;
        return Err(error);
    }
    let result=app.request(Method::POST,ASSETS).json(&json!({"id":id,"space_id":space,"path":path,"created_by":user.id,"encrypted_data":encrypted})).send().await;
    let failure = || Error::unavailable("Не удалось сохранить файл");
    let response = result.map_err(|_| failure())?;
    if !response.status().is_success() {
        if response.status().is_client_error() {
            docs::discard(&app, &[&path]).await;
        }
        return Err(failure());
    }
    Ok(Json(json!({"id":id})))
}

struct Staged {
    path: String,
    data: Value,
}
async fn stage_asset(
    app: &App,
    project: &str,
    space: &str,
    bytes: Bytes,
    mut metadata: Value,
) -> ApiResult<Staged> {
    let id = Uuid::new_v4().to_string();
    let path = format!("spaces/{project}/{space}/{id}");
    metadata["size"] = json!(bytes.len());
    let encrypted = app.seal(&metadata, &format!("space-asset:{space}:{id}"), 1)?;
    docs::put_file(app, &path, bytes).await?;
    Ok(Staged {
        path: path.clone(),
        data: json!({"id":id,"path":path,"encrypted_data":encrypted}),
    })
}
async fn discard_assets(app: &App, assets: &[Staged]) {
    docs::discard(
        app,
        &assets
            .iter()
            .map(|asset| asset.path.as_str())
            .collect::<Vec<_>>(),
    )
    .await;
}
async fn commit_assets(app: &App, name: &str, args: Value, staged: &[Staged]) -> ApiResult<()> {
    if let Err(failure) = postgrest::rpc(app, name, args).await {
        if failure.rejected {
            discard_assets(app, staged).await;
        }
        return Err(projects::project_error(&failure.message));
    }
    Ok(())
}
async fn all_objects(app: &App, space: &str) -> ApiResult<Vec<Value>> {
    let mut objects = Vec::new();
    loop {
        let page: Vec<Value> = read(app.request(Method::GET, OBJECTS).query(&[
            ("space_id", format!("eq.{space}")),
            ("order", "id.asc".into()),
            ("offset", objects.len().to_string()),
            ("limit", "500".into()),
        ]))
        .await
        .map_err(|_| Error::unavailable("Не удалось прочитать объекты"))?;
        let done = page.len() < 500;
        objects.extend(page);
        if done {
            return Ok(objects);
        }
    }
}
fn remap(data: &mut Value, key: &str, mapping: &HashMap<String, String>, keep_missing: bool) {
    if let Some(old) = data[key].as_str() {
        if let Some(new) = mapping.get(old) {
            data[key] = json!(new);
        } else if !keep_missing {
            data.as_object_mut().unwrap().remove(key);
        }
    }
}
async fn group_action(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    Query(query): Query<SpaceQuery>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let input = payload(body)?;
    let paste = input["mode"] == "paste";
    let input = if paste {
        vd::request(
            input,
            &[
                ("mode", |v| *v == "paste"),
                ("target", vd::uuid),
                ("ids", |v| vd::array(v, 1, 500, vd::uuid)),
            ],
            &[],
        )?
    } else {
        vd::request(
            input,
            &[
                ("mode", |v| vd::one_of(v, &["copy", "move", "delete"])),
                ("items", |v| vd::array(v, 1, 500, version)),
            ],
            &[("target", vd::uuid)],
        )?
    };
    let space = query_space(&query)?;
    let mode = input["mode"].as_str().unwrap();
    access(
        &app,
        user.id,
        &project,
        space,
        matches!(mode, "move" | "delete"),
    )
    .await?;
    let target = input["target"].as_str();
    let same_space_paste = paste && target == Some(space);
    let invalid_target = || {
        Error(
            StatusCode::FORBIDDEN,
            "Выберите доступное для редактирования пространство проекта",
        )
    };
    if mode != "delete" {
        let target = target.ok_or_else(invalid_target)?;
        if target == space && !same_space_paste {
            return Err(invalid_target());
        }
        access(&app, user.id, &project, target, true)
            .await
            .map_err(|_| invalid_target())?;
    }
    let rows = all_objects(&app, space).await?;
    let by_id: HashMap<_, _> = rows
        .iter()
        .filter_map(|row| row["id"].as_str().map(|id| (id, row)))
        .collect();
    let ids: HashSet<_> = if paste {
        vd::values(&input, "ids")
            .iter()
            .filter_map(Value::as_str)
            .collect()
    } else {
        vd::values(&input, "items")
            .iter()
            .filter_map(|row| row["id"].as_str())
            .collect()
    };
    if ids.iter().any(|id| !by_id.contains_key(id))
        || !paste
            && vd::values(&input, "items").iter().any(|row| {
                by_id
                    .get(row["id"].as_str().unwrap())
                    .is_none_or(|current| current["revision"].as_f64() != row["revision"].as_f64())
            })
    {
        return Err(Error(
            StatusCode::CONFLICT,
            "Объекты изменились. Обновите выбор",
        ));
    }
    let selected = |value: &Value| value.as_str().is_some_and(|id| ids.contains(id));
    let source: Vec<_> = rows
        .iter()
        .filter(|row| {
            selected(&row["id"])
                || row["data"]["kind"] == "link"
                    && selected(&row["data"]["from"])
                    && selected(&row["data"]["to"])
        })
        .collect();
    if mode != "delete"
        && !same_space_paste
        && source.iter().any(|row| {
            row["data"]["kind"] == "link"
                && (!selected(&row["data"]["from"]) || !selected(&row["data"]["to"]))
        })
    {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Выберите оба объекта, соединённых связью",
        ));
    }
    if paste && source.len() > 500 {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "За один раз можно вставить до 500 слоёв",
        ));
    }
    let mapping: HashMap<_, _> = source
        .iter()
        .map(|row| {
            (
                row["id"].as_str().unwrap().to_owned(),
                Uuid::new_v4().to_string(),
            )
        })
        .collect();
    let items: Vec<_> = source
        .iter()
        .map(|row| json!({"id":row["id"],"revision":row["revision"]}))
        .collect();
    let mut copies = Vec::new();
    let mut assets = Vec::new();
    let mut asset_mapping = HashMap::<String, String>::new();
    let preparation: ApiResult<()> = async {
        if mode != "delete" {
            let target = target.unwrap();
            for row in source {
                let mut data = row["data"].clone();
                remap(&mut data, "parentId", &mapping, false);
                remap(&mut data, "from", &mapping, true);
                remap(&mut data, "to", &mapping, true);
                if same_space_paste {
                    for key in ["x", "y"] {
                        if let Some(value) = data[key].as_f64() {
                            data[key] = json!((value + 30.0).min(1e7));
                        }
                    }
                }
                if !same_space_paste && let Some(old) = data["assetId"].as_str() {
                    let new = if let Some(new) = asset_mapping.get(old) {
                        new.clone()
                    } else {
                        let rows = asset_rows(&app, space, Some(old)).await?;
                        let missing = || Error(StatusCode::NOT_FOUND, "Вложение недоступно");
                        let row = rows.first().ok_or_else(missing)?;
                        let path = row["path"].as_str().ok_or_else(missing)?;
                        let bytes = docs::collected(docs::fetch_file(&app, path).await?).await?;
                        let asset = stage_asset(
                            &app,
                            &project,
                            target,
                            bytes,
                            asset_metadata(&app, space, row)?,
                        )
                        .await?;
                        let new = asset.data["id"].as_str().unwrap().to_owned();
                        asset_mapping.insert(old.to_owned(), new.clone());
                        assets.push(asset);
                        new
                    };
                    data["assetId"] = json!(new);
                }
                copies.push(json!({"id":mapping[row["id"].as_str().unwrap()],"data":data}));
            }
        }
        Ok(())
    }
    .await;
    if let Err(error) = preparation {
        discard_assets(&app, &assets).await;
        return Err(error);
    }
    let assets_data: Vec<_> = assets.iter().map(|asset| &asset.data).collect();
    if same_space_paste {
        commit_assets(&app,"space_append",json!({"p_actor":user.id,"p_project":project,"p_space":space,"p_objects":copies,"p_assets":assets_data}),&assets).await?;
    } else {
        commit_assets(&app,"space_group",json!({"p_actor":user.id,"p_source":space,"p_target":target,"p_mode":if paste{"copy"}else{mode},"p_items":items,"p_copies":copies,"p_assets":assets_data}),&assets).await?;
    }
    Ok(Json(
        json!({"ids":copies.iter().map(|row|&row["id"]).collect::<Vec<_>>()}),
    ))
}
async fn export(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    Query(query): Query<SpaceQuery>,
) -> ApiResult<Response> {
    use crate::project_document_archive::Entry;
    let space = query_space(&query)?;
    access(&app, user.id, &project, space, false).await?;
    let failure = || Error::unavailable("Экспорт недоступен");
    let board: Vec<Value> = read(app.request(Method::GET, SPACES).query(&[
        ("select", "name,description".into()),
        ("id", format!("eq.{space}")),
    ]))
    .await
    .map_err(|_| failure())?;
    let board = board.first().ok_or_else(failure)?;
    let objects = all_objects(&app, space)
        .await?
        .into_iter()
        .map(|row| json!({"id":row["id"],"data":row["data"]}))
        .collect::<Vec<_>>();
    let mut ids = HashSet::new();
    let mut entries = Vec::new();
    let mut files = Vec::new();
    let mut size = 0usize;
    for row in &objects {
        let data = &row["data"];
        if !matches!(data["kind"].as_str(), Some("image" | "document")) {
            continue;
        }
        let Some(key) = data["assetId"].as_str().or_else(|| data["fileId"].as_str()) else {
            continue;
        };
        if !vd::uuid_text(key) || !ids.insert(key) {
            continue;
        }
        let (path, metadata) = if data["assetId"].is_string() {
            let rows = asset_rows(&app, space, Some(key)).await?;
            let Some(asset) = rows.first() else { continue };
            (
                asset["path"].as_str().ok_or_else(failure)?.to_owned(),
                asset_metadata(&app, space, asset)?,
            )
        } else {
            let Ok(file) = docs::one(&app, user.id, &project, key).await else {
                continue;
            };
            let metadata = file.metadata(&app, &project)?;
            (file.path, json!(metadata))
        };
        let bytes =
            docs::collected(docs::fetch_file(&app, &path).await.map_err(|_| failure())?).await?;
        size += bytes.len();
        if size > 90 * 1024 * 1024 {
            return Err(Error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Вложения пространства превышают 90 МБ",
            ));
        }
        entries.push(Entry {
            path: format!("files/{key}"),
            bytes: Some(bytes),
        });
        files.push(json!({"id":key,"metadata":metadata}));
    }
    entries.push(Entry{path:"space.json".into(),bytes:Some(Bytes::from(json!({"format":"magnat-space-v1","projectId":project,"name":board["name"],"description":board["description"],"objects":objects,"files":files}).to_string()))});
    let bytes = tokio::task::spawn_blocking(move || {
        crate::project_document_archive::write_archive(entries)
    })
    .await
    .map_err(|_| failure())??;
    Ok((
        [
            (header::CONTENT_TYPE, "application/zip"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename*=UTF-8''space.zip",
            ),
        ],
        bytes,
    )
        .into_response())
}
fn imported_object(value: &mut Value) -> bool {
    let Some(data) = value.get_mut("data").and_then(Value::as_object_mut) else {
        return false;
    };
    let messages = data.remove("messages");
    if !value["id"].as_str().is_some_and(vd::uuid_text)
        || !object_data(&mut value["data"])
        || !value["data"]["kind"].is_string()
        || !value["data"]["x"].is_number()
        || !value["data"]["y"].is_number()
    {
        return false;
    }
    if let Some(mut messages) = messages {
        if !vd::array(&mut messages, 0, 200, |item| {
            vd::object(
                item,
                &[
                    ("id", vd::uuid),
                    ("author", vd::uuid),
                    ("text", |v| vd::text(v, 0, 50000)),
                    ("createdAt", |v| {
                        v.as_str()
                            .is_some_and(|s| DateTime::parse_from_rfc3339(s).is_ok())
                    }),
                ],
                &[],
            )
        }) {
            return false;
        }
        value["data"]["messages"] = messages;
    }
    true
}
fn imported_file(value: &mut Value) -> bool {
    value["id"].as_str().is_some_and(vd::uuid_text)
        && vd::object(
            &mut value["metadata"],
            &[
                ("name", docs::file_name),
                ("description", |v| vd::text(v, 0, 4000)),
                ("tags", docs::tags),
                ("size", |v| integer(v, 0.0, docs::MAX_BYTES as f64)),
                ("type", |v| vd::text(v, 0, 255)),
            ],
            &[],
        )
}
async fn import(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    Query(query): Query<SpaceQuery>,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Json<Value>> {
    let project = docs::project_id(&project)?;
    let target = query.space.as_deref();
    if let Some(target) = target {
        access(&app, user.id, project, target, true).await?;
    } else {
        let permission = rpc(
            &app,
            "project_permission",
            json!({"p_actor":user.id,"p_id":project}),
        )
        .await?;
        if !vd::one_of(&permission, &["owner", "editor"]) {
            return Err(Error(
                StatusCode::FORBIDDEN,
                "Нет прав на импорт пространства",
            ));
        }
    }
    let invalid = || Error(StatusCode::BAD_REQUEST, "Некорректный архив пространства");
    let mut body = body.map_err(|_| invalid())?;
    let mut bytes = None;
    while let Some(field) = body.next_field().await.map_err(|_| invalid())? {
        if field.name() == Some("file") && bytes.is_none() {
            bytes = Some(field.bytes().await.map_err(|_| invalid())?);
        }
    }
    let bytes = bytes.ok_or(Error(StatusCode::BAD_REQUEST, "Выберите ZIP-архив"))?;
    let entries =
        tokio::task::spawn_blocking(move || crate::project_document_archive::read_archive(bytes))
            .await
            .map_err(|_| invalid())?
            .map_err(|_| invalid())?;
    let entries: HashMap<_, _> = entries
        .into_iter()
        .filter_map(|entry| entry.bytes.map(|bytes| (entry.path, bytes)))
        .collect();
    let mut manifest: Value =
        serde_json::from_slice(entries.get("space.json").ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
    if !vd::object(
        &mut manifest,
        &[
            ("format", |v| *v == "magnat-space-v1"),
            ("projectId", vd::uuid),
            ("name", |v| vd::trimmed(v, 1, 120)),
            ("objects", |v| vd::array(v, 0, 2000, imported_object)),
            ("files", |v| vd::array(v, 0, 500, imported_file)),
        ],
        &[("description", |v| vd::text(v, 0, 2000))],
    ) {
        return Err(invalid());
    }
    let space = target
        .map(str::to_owned)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let mapping: HashMap<_, _> = vd::values(&manifest, "objects")
        .iter()
        .map(|row| {
            (
                row["id"].as_str().unwrap().to_owned(),
                Uuid::new_v4().to_string(),
            )
        })
        .collect();
    if mapping.len() != vd::values(&manifest, "objects").len() {
        return Err(Error(StatusCode::BAD_REQUEST, "Повторяющиеся объекты"));
    }
    let mut assets = Vec::new();
    let mut file_mapping = HashMap::new();
    let preparation: ApiResult<()> = async {
        for file in vd::values(&manifest, "files") {
            let original = file["id"].as_str().unwrap();
            let bytes = entries.get(&format!("files/{original}")).ok_or(Error(
                StatusCode::BAD_REQUEST,
                "В архиве отсутствует вложение",
            ))?;
            let staged = stage_asset(
                &app,
                project,
                &space,
                bytes.clone(),
                file["metadata"].clone(),
            )
            .await?;
            file_mapping.insert(
                original.to_owned(),
                staged.data["id"].as_str().unwrap().to_owned(),
            );
            assets.push(staged);
        }
        Ok(())
    }
    .await;
    if let Err(error) = preparation {
        discard_assets(&app, &assets).await;
        return Err(error);
    }
    let objects: Vec<_> = vd::values(&manifest, "objects")
        .iter()
        .map(|row| {
            let mut data = row["data"].clone();
            for key in ["parentId", "from", "to"] {
                remap(&mut data, key, &mapping, false);
            }
            let note = |data: &Value, text: &str| {
                let mut note = json!({"kind":"note","x":data["x"],"y":data["y"],"text":text});
                for key in ["parentId", "layerOrder"] {
                    if let Some(value) = data.get(key) {
                        note[key] = value.clone();
                    }
                }
                note
            };
            if let Some(file) = data["assetId"].as_str().or_else(|| data["fileId"].as_str()) {
                if let Some(asset) = file_mapping.get(file) {
                    data.as_object_mut().unwrap().remove("fileId");
                    data["assetId"] = json!(asset);
                } else {
                    data = note(&data, "Вложение недоступно в архиве");
                }
            }
            if manifest["projectId"] != project
                && matches!(
                    data["kind"].as_str(),
                    Some("task" | "password" | "chat" | "person" | "space")
                )
            {
                data = note(&data, "Ссылка на ресурс другого проекта");
            }
            json!({"id":mapping[row["id"].as_str().unwrap()],"data":data})
        })
        .collect();
    let mut args = json!({"p_actor":user.id,"p_project":project,"p_space":space,"p_objects":objects,"p_assets":assets.iter().map(|asset|&asset.data).collect::<Vec<_>>()});
    let function = if target.is_some() {
        "space_append"
    } else {
        args["p_name"] = manifest["name"].clone();
        args["p_description"] = json!(manifest["description"].as_str().unwrap_or(""));
        "space_import"
    };
    commit_assets(&app, function, args, &assets).await?;
    Ok(Json(json!({"id":space})))
}

#[derive(Deserialize)]
struct ThumbnailQuery {
    space: String,
    file: String,
    asset: Option<String>,
    detail: Option<String>,
    sheet: Option<String>,
    rows: Option<usize>,
    columns: Option<usize>,
}
async fn thumbnail(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    Query(q): Query<ThumbnailQuery>,
) -> ApiResult<Json<Value>> {
    access(&app, user.id, &project, &q.space, false).await?;
    let id = docs::file_id(&q.file)?;
    let rows = q.rows.unwrap_or(5);
    let cols = q.columns.unwrap_or(2);
    if !(1..=50).contains(&rows)
        || !(1..=20).contains(&cols)
        || q.sheet
            .as_ref()
            .is_some_and(|s| !vd::text(&json!(s), 1, 255))
    {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Некорректные параметры предпросмотра таблицы",
        ));
    }
    let missing = || Error(StatusCode::NOT_FOUND, "Файл недоступен");
    let (path, name) = if q.asset.as_deref() == Some("true") {
        let rows = asset_rows(&app, &q.space, Some(id))
            .await
            .map_err(|_| missing())?;
        let row = rows.first().ok_or_else(missing)?;
        let data = asset_metadata(&app, &q.space, row)?;
        (
            row["path"].as_str().ok_or_else(missing)?.to_owned(),
            data["name"].as_str().ok_or_else(missing)?.to_owned(),
        )
    } else {
        let row = docs::one(&app, user.id, &project, id).await?;
        let name = row.metadata(&app, &project)?.name;
        (row.path, name)
    };
    let bytes = docs::collected(docs::fetch_file(&app, &path).await?).await?;
    let extension = name.rsplit('.').next().unwrap_or("").to_lowercase();
    let detail = q.detail.as_deref() == Some("true");
    let value = if matches!(
        extension.as_str(),
        "xlsx" | "xls" | "xlsm" | "ods" | "csv" | "tsv"
    ) {
        let sheet = q.sheet;
        tokio::task::spawn_blocking(move || {
            spreadsheet_preview(bytes, &extension, sheet.as_deref(), rows, cols, detail)
        })
        .await
        .map_err(|_| Error::unavailable("Не удалось подготовить таблицу"))??
    } else if matches!(
        extension.as_str(),
        "docx"
            | "doc"
            | "docm"
            | "dotx"
            | "odt"
            | "rtf"
            | "txt"
            | "md"
            | "pdf"
            | "pptx"
            | "ppt"
            | "odp"
    ) {
        image_preview(bytes, &extension, detail).await?
    } else {
        json!({"kind":"unavailable"})
    };
    Ok(Json(value))
}
fn spreadsheet_preview(
    bytes: Bytes,
    extension: &str,
    requested: Option<&str>,
    rows: usize,
    cols: usize,
    detail: bool,
) -> ApiResult<Value> {
    use calamine::Reader;
    let failure = || Error::unavailable("Не удалось подготовить таблицу");
    let max_rows = if detail { 50 } else { rows };
    let max_cols = if detail { cols.max(12) } else { cols };
    if matches!(extension, "csv" | "tsv") {
        let text = String::from_utf8_lossy(&bytes);
        let delim = if extension == "tsv" {
            '\t'
        } else if text.lines().next().unwrap_or("").matches(';').count()
            > text.lines().next().unwrap_or("").matches(',').count()
        {
            ';'
        } else {
            ','
        };
        let mut cells = Vec::new();
        let mut row = Vec::new();
        let mut cell = String::new();
        let mut quoted = false;
        let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
        while let Some(c) = chars.next() {
            if c == '"' {
                if quoted && chars.peek() == Some(&'"') {
                    chars.next();
                    cell.push('"');
                } else {
                    quoted = !quoted;
                }
            } else if !quoted && (c == delim || c == '\n' || c == '\r') {
                row.push(docs::truncated(&cell, 200));
                cell.clear();
                if c != delim {
                    if c == '\r' && chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    cells.push(std::mem::take(&mut row));
                    if cells.len() >= max_rows {
                        break;
                    }
                }
            } else if cell.len() < 1000 {
                cell.push(c);
            }
        }
        if cells.len() < max_rows && (!cell.is_empty() || !row.is_empty()) {
            row.push(docs::truncated(&cell, 200));
            cells.push(row);
        }
        let row_count = if detail { cells.len().max(1) } else { max_rows };
        let col_count = if detail {
            cells
                .iter()
                .map(Vec::len)
                .max()
                .unwrap_or(1)
                .clamp(1, max_cols)
        } else {
            max_cols
        };
        let data: Vec<_> = (0..row_count)
            .map(|r| {
                (0..col_count)
                    .map(|c| {
                        cells
                            .get(r)
                            .and_then(|row| row.get(c))
                            .cloned()
                            .unwrap_or_default()
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        return Ok(json!({"kind":"cells","rows":data,"sheets":["Sheet1"],"sheet":"Sheet1"}));
    }
    if let Ok(mut zip) = zip::ZipArchive::new(std::io::Cursor::new(&bytes[..])) {
        let mut size = 0u64;
        for i in 0..zip.len() {
            let entry = zip.by_index(i).map_err(|_| failure())?;
            size = size.saturating_add(entry.size());
            if size > 128 * 1024 * 1024 {
                return Err(failure());
            }
        }
    }
    let mut workbook =
        calamine::open_workbook_auto_from_rs(std::io::Cursor::new(bytes)).map_err(|_| failure())?;
    let sheets = workbook.sheet_names();
    let Some(sheet) = requested
        .filter(|s| sheets.iter().any(|name| name == s))
        .or_else(|| sheets.first().map(String::as_str))
    else {
        return Ok(json!({"kind":"unavailable"}));
    };
    let range = workbook.worksheet_range(sheet).map_err(|_| failure())?;
    let (start_r, start_c) = if detail {
        range.start().unwrap_or_default()
    } else {
        (0, 0)
    };
    let row_count = if detail {
        range.height().clamp(1, max_rows)
    } else {
        max_rows
    };
    let cols_count = if detail {
        range.width().clamp(1, max_cols)
    } else {
        max_cols
    };
    let cells: Vec<_> = (0..row_count)
        .map(|r| {
            (0..cols_count)
                .map(|c| {
                    range
                        .get_value((start_r + r as u32, start_c + c as u32))
                        .map(|cell| docs::truncated(&cell.to_string(), 200))
                        .unwrap_or_default()
                })
                .collect::<Vec<_>>()
        })
        .collect();
    Ok(json!({"kind":"cells","rows":cells,"sheets":sheets,"sheet":sheet}))
}
static PREVIEW: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
struct PreviewDirectory(std::path::PathBuf);
impl Drop for PreviewDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
async fn image_preview(bytes: Bytes, extension: &str, detail: bool) -> ApiResult<Value> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::{process::Stdio, time::Duration};
    use tokio::process::Command;
    let failure = || Error::unavailable("Не удалось подготовить миниатюру");
    let _permit = PREVIEW
        .try_acquire()
        .map_err(|_| Error::unavailable("Миниатюра готовится, повторите позже"))?;
    let path = std::env::temp_dir().join(format!("space-thumb-{}", Uuid::new_v4()));
    tokio::fs::create_dir(&path).await.map_err(|_| failure())?;
    let dir = PreviewDirectory(path);
    let source = dir.0.join(format!("source.{extension}"));
    tokio::fs::write(&source, bytes)
        .await
        .map_err(|_| failure())?;
    let home = &dir.0;
    let run = |mut command: Command, seconds: u64| async move {
        command
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            )
            .env("LANG", "C.UTF-8")
            .env("HOME", home)
            .env("SAL_USE_VCLPLUGIN", "svp")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let status = tokio::time::timeout(Duration::from_secs(seconds), command.status())
            .await
            .map_err(|_| failure())?
            .map_err(|_| failure())?;
        if !status.success() {
            return Err(failure());
        }
        Ok::<_, Error>(())
    };
    if extension != "pdf" {
        let mut command = Command::new("libreoffice");
        command
            .arg("--headless")
            .arg(format!(
                "-env:UserInstallation=file://{}/profile",
                dir.0.display()
            ))
            .args(["--convert-to", "pdf", "--outdir"])
            .arg(&dir.0)
            .arg(&source);
        run(command, 40).await?;
    }
    let mut command = Command::new("pdftoppm");
    command
        .args([
            "-f",
            "1",
            "-singlefile",
            "-scale-to",
            if detail { "1600" } else { "650" },
            "-png",
        ])
        .arg(dir.0.join("source.pdf"))
        .arg(dir.0.join("preview"));
    run(command, 15).await?;
    let png = tokio::fs::read(dir.0.join("preview.png"))
        .await
        .map_err(|_| failure())?;
    if png.len() > 10 * 1024 * 1024 || !png.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(failure());
    }
    Ok(json!({"kind":"image","src":format!("data:image/png;base64,{}",STANDARD.encode(png))}))
}
