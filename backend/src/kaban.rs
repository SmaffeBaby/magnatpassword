use std::collections::HashSet;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post, put},
};
use chrono::NaiveDate;
use futures_util::{StreamExt, stream};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use uuid::Uuid;

use crate::{
    ApiResult, App, Error,
    auth::Account,
    crypto::Encrypted,
    personal_vault, postgrest, project_documents, projects, read, team, vault_data as vd,
    vaults::{Body, payload, rev},
};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/kaban", get(board))
        .route("/api/kaban/tasks", post(create))
        .route("/api/kaban/tasks/{id}", put(update).delete(remove))
        .route("/api/kaban/tasks/{id}/archive", post(archive))
        .route("/api/kaban/tasks/{id}/location", post(location))
        .route("/api/kaban/categories", post(add_category))
        .route("/api/kaban/categories/{id}", put(rename_category))
        .route("/api/kaban/categories/{id}/archive", post(archive_category))
        .route("/api/kaban/boards/{id}/stages", put(stages))
        .route(
            "/api/kaban/boards/{id}/history-settings",
            get(retention).put(set_retention),
        )
        .route("/api/kaban/markers", get(markers).post(marker))
}

pub(crate) fn error(message: &str) -> Error {
    let known = [
        (
            "INVALID_YEAR",
            StatusCode::BAD_REQUEST,
            "Выберите доступный год.",
        ),
        (
            "INVALID_RETENTION",
            StatusCode::BAD_REQUEST,
            "Укажите срок хранения от 1 до 1000 дней, месяцев или лет.",
        ),
        (
            "CREATOR_COMPLETION_ONLY",
            StatusCode::FORBIDDEN,
            "Завершать задачу может создатель или выбранные им пользователи.",
        ),
        (
            "CREATOR_ONLY",
            StatusCode::FORBIDDEN,
            "Это действие доступно только создателю задачи.",
        ),
        (
            "ACCESS_DENIED",
            StatusCode::FORBIDDEN,
            "Нет доступа к доске или прав на это действие.",
        ),
        (
            "REVISION_CONFLICT",
            StatusCode::CONFLICT,
            "Данные изменились. Обновите доску и повторите действие.",
        ),
        (
            "KABAN_NOT_FOUND",
            StatusCode::NOT_FOUND,
            "Задача или доска не найдена.",
        ),
        (
            "STAGE_IN_USE",
            StatusCode::BAD_REQUEST,
            "Сначала перенесите задачи из удаляемой стадии.",
        ),
        (
            "INVALID_PARTICIPANT",
            StatusCode::BAD_REQUEST,
            "Ответственные должны иметь доступ к доске и категориям задачи.",
        ),
        (
            "CATEGORY_STAGES_IN_USE",
            StatusCode::BAD_REQUEST,
            "У категории есть задачи с унаследованными стадиями. Сначала сохраните для неё собственный набор стадий, затем меняйте родительскую категорию.",
        ),
        (
            "INVALID_CATEGORY",
            StatusCode::BAD_REQUEST,
            "Выберите открытую категорию Кабана. Проверьте вложенность подкатегорий.",
        ),
        (
            "CATEGORY_ARCHIVED",
            StatusCode::BAD_REQUEST,
            "Сначала восстановите родительскую категорию.",
        ),
        (
            "INVALID_STAGE",
            StatusCode::BAD_REQUEST,
            "Эта стадия недоступна в выбранной категории. Обновите доску и выберите стадию категории.",
        ),
        (
            "FILE_LIMIT",
            StatusCode::BAD_REQUEST,
            "К задаче можно прикрепить до 20 файлов.",
        ),
        (
            "TASK_LIMIT",
            StatusCode::BAD_REQUEST,
            "Достигнут предел в 5000 задач на доске.",
        ),
    ];
    known
        .into_iter()
        .find(|(code, _, _)| message.contains(code))
        .map(|(_, code, text)| Error(code, text))
        .unwrap_or_else(|| Error::unavailable("Не удалось сохранить или загрузить доску."))
}

pub(crate) async fn rpc(app: &App, user: Uuid, name: &str, mut values: Value) -> ApiResult<Value> {
    values["p_actor"] = json!(user);
    postgrest::rpc(app, name, values)
        .await
        .map_err(|failure| error(&failure.message))
}
pub(crate) fn id(value: &str) -> ApiResult<&str> {
    if vd::uuid_text(value) {
        Ok(value)
    } else {
        Err(Error(
            StatusCode::BAD_REQUEST,
            "Некорректный идентификатор.",
        ))
    }
}
fn ok() -> Json<Value> {
    Json(json!({"ok":true}))
}
fn color(value: &mut Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == 7 && s.starts_with('#') && s.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
    })
}
fn date(value: &mut Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == 10
            && !s.starts_with("0000")
            && NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok_and(|d| d.to_string() == s)
    })
}
fn optional_date(value: &mut Value) -> bool {
    *value == "" || date(value)
}
fn flag(value: &mut Value) -> bool {
    value.is_boolean()
}
fn category(value: &mut Value) -> bool {
    vd::text(value, 1, 128)
}
fn categories(value: &mut Value) -> bool {
    vd::array(value, 1, 50, category)
}
fn people(value: &mut Value) -> bool {
    vd::array(value, 0, 50, vd::uuid)
}

fn todo(value: &mut Value) -> bool {
    vd::array(value, 0, 100, |v| {
        vd::object(
            v,
            &[
                ("id", vd::uuid),
                ("text", |v| vd::trimmed(v, 1, 500)),
                ("done", flag),
            ],
            &[],
        )
    }) && project_documents::unique(value, "id")
}
fn link(value: &mut Value) -> bool {
    vd::text(value, 0, 2048)
        && (*value == ""
            || value.as_str().is_some_and(|s| {
                reqwest::Url::parse(s).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
            }))
}
fn blocks(value: &mut Value) -> bool {
    vd::array(value, 0, 40, |block| {
        let base = [
            ("id", vd::uuid as fn(&mut Value) -> bool),
            ("title", |v| vd::trimmed(v, 1, 120)),
            ("type", |v| v.is_string()),
        ];
        let extras: &[(&str, vd::Rule)] = match block["type"].as_str() {
            Some("description") => &[("value", |v| vd::text(v, 0, 20000))],
            Some("link") => &[("value", link)],
            Some("password") => &[
                ("vaultId", |v| *v == "personal" || vd::uuid(v)),
                ("entryId", |v| *v == "" || vd::uuid(v)),
            ],
            Some("todo") => &[("items", todo)],
            Some("files") => &[],
            _ => return false,
        };
        let mut rules = base.to_vec();
        rules.extend(extras);
        vd::object(block, &rules, &[])
    }) && project_documents::unique(value, "id")
        && {
            let (description, items) = summary(value.as_array().unwrap());
            items.len() <= 100
                && description.encode_utf16().count() <= 20000
                && project_documents::unique(&json!(items), "id")
        }
}
fn data(value: &mut Value) -> bool {
    vd::object(
        value,
        &[
            ("title", |v| vd::trimmed(v, 1, 200)),
            ("description", |v| vd::text(v, 0, 20000)),
            ("dueOn", optional_date),
            ("todos", todo),
        ],
        &[("blocks", blocks), ("startOn", optional_date)],
    )
}
fn list_blocks(data: &Value, id: &str) -> Vec<Value> {
    if let Some(value) = data["blocks"].as_array() {
        return value.clone();
    }
    let base = &id[..id.len() - 2];
    let mut list = Vec::new();
    if data["description"] != "" {
        list.push(json!({"id":format!("{base}01"),"type":"description","title":"Описание","value":data["description"]}));
    }
    if !vd::values(data, "todos").is_empty() {
        list.push(json!({"id":format!("{base}02"),"type":"todo","title":"To-do список","items":data["todos"]}));
    }
    list.push(json!({"id":format!("{base}03"),"type":"files","title":"Файлы и фотографии"}));
    list
}
fn summary(blocks: &[Value]) -> (String, Vec<Value>) {
    let description = blocks
        .iter()
        .filter(|v| v["type"] == "description")
        .filter_map(|v| v["value"].as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let items = blocks
        .iter()
        .filter(|v| v["type"] == "todo")
        .flat_map(|v| vd::values(v, "items"))
        .cloned()
        .collect();
    (description, items)
}
fn deadline(old: &Value, new: &Value) -> bool {
    old["dueOn"] != new["dueOn"]
        || old["startOn"].as_str().unwrap_or("") != new["startOn"].as_str().unwrap_or("")
}
pub(crate) fn activity(old: Option<&Value>, new: &Value, id: &str) -> Value {
    let Some(old) = old else {
        return json!({"content":false,"checklist":false,"checked":0,"deadline":false});
    };
    let before = list_blocks(old, id);
    let after = list_blocks(new, id);
    let structure = |list: &[Value]| {
        list.iter()
            .map(|block| {
                let mut block = block.clone();
                block.as_object_mut().unwrap().remove("items");
                block
            })
            .collect::<Vec<_>>()
    };
    let (_, a) = summary(&before);
    let (_, b) = summary(&after);
    let checked = b
        .iter()
        .filter(|item| {
            item["done"] == true
                && !a
                    .iter()
                    .find(|old| old["id"] == item["id"])
                    .is_some_and(|old| old["done"] == true)
        })
        .count();
    json!({"content":old["title"]!=new["title"] || structure(&before)!=structure(&after),
        "checklist":a!=b,"checked":checked,"deadline":deadline(old,new)})
}
fn distinct(value: &Value) -> Vec<&str> {
    let mut seen = HashSet::new();
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|v| seen.insert(*v))
        .collect()
}
fn set(value: &Value) -> HashSet<&str> {
    distinct(value).into_iter().collect()
}

#[derive(Deserialize)]
struct Stored {
    encrypted_data: Encrypted,
    creator_id: String,
    revision: i64,
    participant_ids: Value,
    closer_ids: Value,
}

async fn write(
    app: &App,
    user: Uuid,
    id: &str,
    body: Body,
    create: bool,
) -> ApiResult<Json<Value>> {
    let mut input = vd::request(
        payload(body)?,
        &[
            ("boardId", vd::uuid),
            ("stageId", vd::uuid),
            ("participantIds", people),
            ("categoryIds", categories),
            (
                "revision",
                if create {
                    |v| v.as_f64() == Some(0.0)
                } else {
                    vd::revision
                },
            ),
            ("data", data),
        ],
        &[("scopeCategoryId", category), ("closerIds", people)],
    )?;
    rpc(
        app,
        user,
        "kaban_check",
        json!({"p_board":input["boardId"],"p_write":true}),
    )
    .await?;
    let context = format!("kaban-task:{id}");
    let mut previous = None;
    if !create {
        let current = rpc(
            app,
            user,
            "kaban_task_access",
            json!({"p_task":id,"p_write":true,"p_board":input["boardId"]}),
        )
        .await?;
        let row: Stored = serde_json::from_value(current).map_err(|_| error(""))?;
        let mut old: Value = app.open(row.encrypted_data, &context, 1)?;
        if !data(&mut old) {
            return Err(error(""));
        }
        if input["data"].get("startOn").is_none()
            && let Some(date) = old.get("startOn")
        {
            input["data"]["startOn"] = date.clone();
        }
        if old.get("blocks").is_some() && input["data"].get("blocks").is_none() {
            if old["description"] != input["data"]["description"]
                || old["todos"] != input["data"]["todos"]
            {
                return Err(Error(
                    StatusCode::CONFLICT,
                    "Задача использует новые поля. Обновите приложение перед редактированием.",
                ));
            }
            input["data"]["blocks"] = old["blocks"].clone();
        }
        if row.revision != rev(&input["revision"]) {
            return Err(error("REVISION_CONFLICT"));
        }
        let closers_changed = input.get("closerIds").is_some()
            && (vd::values(&input, "closerIds").len()
                != row.closer_ids.as_array().map_or(0, Vec::len)
                || !set(&input["closerIds"]).is_subset(&set(&row.closer_ids)));
        if row.creator_id != user.to_string()
            && (closers_changed
                || deadline(&old, &input["data"])
                || set(&row.participant_ids) != set(&input["participantIds"]))
        {
            return Err(Error(
                StatusCode::FORBIDDEN,
                "Только создатель задачи может менять даты и ответственных.",
            ));
        }
        previous = Some(old);
    }
    let mut data = input["data"].take();
    if let (Some(start), Some(end)) = (data["startOn"].as_str(), data["dueOn"].as_str())
        && !end.is_empty()
        && start > end
    {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Дата начала должна быть не позже срока задачи.",
        ));
    }
    if let Some(blocks) = data["blocks"].as_array() {
        let (description, todos) = summary(blocks);
        data["description"] = json!(description);
        data["todos"] = json!(todos);
    }
    let mut body = json!({"activity":activity(previous.as_ref(),&data,id),"stageId":input["stageId"],
        "participantIds":distinct(&input["participantIds"]),"categoryIds":distinct(&input["categoryIds"]),
        "encryptedData":app.seal(&data,&context,1)?});
    if let Some(scope) = input.get("scopeCategoryId") {
        body["scopeCategoryId"] = scope.clone();
    }
    if input.get("closerIds").is_some() {
        body["closerIds"] = json!(distinct(&input["closerIds"]));
    }
    rpc(app,user,"kaban_task_mutate",json!({"p_board":input["boardId"],"p_id":id,"p_revision":input["revision"],"p_payload":body})).await?;
    Ok(Json(json!({"id":id})))
}

async fn create(State(app): State<App>, user: Account, body: Body) -> ApiResult<Json<Value>> {
    write(&app, user.id, &Uuid::new_v4().to_string(), body, true).await
}
async fn update(
    State(app): State<App>,
    user: Account,
    Path(value): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    write(&app, user.id, id(&value)?, body, false).await
}
async fn remove(
    State(app): State<App>,
    user: Account,
    Path(value): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let id = id(&value)?;
    let input = vd::request(
        payload(body)?,
        &[("boardId", vd::uuid), ("revision", vd::revision)],
        &[],
    )?;
    let data=rpc(&app,user.id,"kaban_task_mutate",json!({
        "p_board":input["boardId"],"p_id":id,"p_revision":input["revision"],"p_payload":{},"p_delete":true
    })).await?;
    let paths: Vec<_> = vd::values(&data, "files")
        .iter()
        .filter_map(Value::as_str)
        .map(|file| format!("{id}/{file}"))
        .collect();
    if !paths.is_empty() {
        let _ = app
            .request(Method::DELETE, "/storage/v1/object/kaban-files")
            .json(&json!({"prefixes":paths}))
            .send()
            .await;
    }
    Ok(ok())
}
async fn archive(
    State(app): State<App>,
    user: Account,
    Path(value): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let id = id(&value)?;
    let input = vd::request(
        payload(body)?,
        &[
            ("boardId", vd::uuid),
            ("revision", vd::revision),
            ("closed", flag),
        ],
        &[],
    )?;
    rpc(&app,user.id,"kaban_task_mutate",json!({"p_board":input["boardId"],"p_id":id,"p_revision":input["revision"],"p_payload":{"archive":input["closed"]}})).await?;
    Ok(ok())
}
async fn location(
    State(app): State<App>,
    user: Account,
    Path(value): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let id = id(&value)?;
    let input = vd::request(
        payload(body)?,
        &[
            ("sourceBoardId", vd::uuid),
            ("targetBoardId", vd::uuid),
            ("revision", vd::revision),
            ("stageId", vd::uuid),
            ("categoryIds", categories),
            ("move", flag),
        ],
        &[],
    )?;
    rpc(&app,user.id,"kaban_task_place",json!({"p_task":id,"p_source":input["sourceBoardId"],"p_target":input["targetBoardId"],
        "p_revision":input["revision"],"p_stage":input["stageId"],"p_categories":input["categoryIds"],"p_move":input["move"]})).await?;
    Ok(ok())
}
async fn category_write(
    app: &App,
    user: Uuid,
    id: &str,
    body: Body,
    create: bool,
) -> ApiResult<Json<Value>> {
    if !(1..=128).contains(&id.encode_utf16().count()) {
        return Err(Error(StatusCode::BAD_REQUEST, "Некорректная категория."));
    }
    let input = vd::request(
        payload(body)?,
        &[
            ("boardId", vd::uuid),
            (
                "revision",
                if create {
                    |v| v.as_f64() == Some(0.0)
                } else {
                    vd::revision
                },
            ),
            ("data", |v| {
                vd::object(
                    v,
                    &[
                        ("name", |v| vd::trimmed(v, 1, 60)),
                        ("color", color),
                        ("parentId", |v| v.is_null() || category(v)),
                    ],
                    &[],
                )
            }),
        ],
        &[],
    )?;
    rpc(app,user,"kaban_category_mutate",json!({"p_board":input["boardId"],"p_id":id,"p_revision":input["revision"],"p_data":input["data"]})).await?;
    Ok(Json(json!({"id":id})))
}
async fn add_category(State(app): State<App>, user: Account, body: Body) -> ApiResult<Json<Value>> {
    category_write(&app, user.id, &Uuid::new_v4().to_string(), body, true).await
}
async fn rename_category(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    category_write(&app, user.id, &id, body, false).await
}
async fn archive_category(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    if !(1..=128).contains(&id.encode_utf16().count()) {
        return Err(Error::invalid());
    }
    let input = vd::request(
        payload(body)?,
        &[
            ("boardId", vd::uuid),
            ("revision", vd::revision),
            ("closed", flag),
        ],
        &[],
    )?;
    rpc(&app,user.id,"kaban_category_mutate",json!({"p_board":input["boardId"],"p_id":id,"p_revision":input["revision"],"p_data":{},"p_archive":input["closed"]})).await?;
    Ok(ok())
}
async fn stages(
    State(app): State<App>,
    user: Account,
    Path(board): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let board = id(&board)?;
    let input = vd::request(
        payload(body)?,
        &[
            ("revision", vd::revision),
            ("stages", |v| {
                vd::array(v, 1, 12, |v| {
                    vd::object(
                        v,
                        &[
                            ("id", vd::uuid),
                            ("name", |v| vd::trimmed(v, 1, 60)),
                            ("color", color),
                            ("done", flag),
                        ],
                        &[],
                    )
                })
            }),
        ],
        &[("categoryId", category), ("inherit", flag)],
    )?;
    if !project_documents::unique(&input["stages"], "id") {
        return Err(Error::invalid());
    }
    let mut data =
        json!({"p_board":board,"p_revision":input["revision"],"p_stages":input["stages"]});
    let action = if let Some(category) = input.get("categoryId") {
        data["p_category"] = category.clone();
        data["p_inherit"] = json!(input["inherit"].as_bool().unwrap_or(false));
        "kaban_category_stages_write"
    } else {
        "kaban_stages"
    };
    rpc(&app, user.id, action, data).await?;
    Ok(ok())
}
async fn retention(
    State(app): State<App>,
    user: Account,
    Path(board): Path<String>,
) -> ApiResult<Json<Value>> {
    rpc(
        &app,
        user.id,
        "kaban_history_settings",
        json!({"p_board":id(&board)?}),
    )
    .await
    .map(Json)
}
async fn set_retention(
    State(app): State<App>,
    user: Account,
    Path(board): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let board = id(&board)?;
    let input = vd::request(
        payload(body)?,
        &[
            ("revision", |v| {
                v.as_u64().is_some_and(|n| n <= i32::MAX as u64)
            }),
            ("count", |v| {
                v.is_null() || v.as_u64().is_some_and(|n| (1..=1000).contains(&n))
            }),
            ("unit", |v| vd::one_of(v, &["days", "months", "years"])),
        ],
        &[],
    )?;
    rpc(&app,user.id,"kaban_history_retention_set",json!({"p_board":board,"p_revision":input["revision"],"p_count":input["count"],"p_unit":input["unit"]})).await.map(Json)
}
async fn markers(State(app): State<App>, user: Account) -> ApiResult<Json<Value>> {
    postgrest::rpc(&app, "kaban_gantt_markers_list", json!({"p_actor":user.id}))
        .await
        .map(Json)
        .map_err(|_| Error::unavailable("Не удалось загрузить маркеры"))
}
async fn marker(State(app): State<App>, user: Account, body: Body) -> ApiResult<Json<Value>> {
    let input = payload(body)?;
    let action = input["action"]
        .as_str()
        .filter(|action| matches!(*action, "create" | "update" | "delete"))
        .ok_or_else(Error::invalid)?
        .to_owned();
    let mut rules: Vec<(&str, vd::Rule)> =
        vec![("projectId", vd::uuid), ("action", |v| v.is_string())];
    if action != "create" {
        rules.extend([
            ("id", vd::uuid as fn(&mut Value) -> bool),
            ("revision", vd::revision),
        ]);
    }
    if action != "delete" {
        rules.extend([
            (
                "title",
                (|v| vd::trimmed(v, 1, 120)) as fn(&mut Value) -> bool,
            ),
            ("day", date),
            ("color", color),
        ]);
    }
    let input = vd::request(input, &rules, &[])?;
    postgrest::rpc(&app,"kaban_gantt_marker_mutate",json!({"p_actor":user.id,"p_project":input["projectId"],"p_action":action,
        "p_marker":input["id"],"p_revision":input["revision"],"p_day":input["day"],"p_title":input["title"],"p_color":input["color"]
    })).await.map(Json).map_err(|failure|projects::project_error(&failure.message))
}

#[derive(Deserialize)]
struct BoardQuery {
    projects: Option<String>,
    project: Option<String>,
    vault: Option<String>,
    summary: Option<String>,
}

fn scope_stages(board: &mut Value, categories: &[Value], tasks: &mut [Value]) {
    if !board["defaultStages"].is_array() {
        return;
    }
    let category_ids: HashSet<_> = categories
        .iter()
        .filter_map(|row| row["id"].as_str())
        .collect();
    let stages: HashSet<_> = vd::values(board, "defaultStages")
        .iter()
        .chain(categories.iter().flat_map(|category| {
            category["effectiveStages"]
                .as_array()
                .or_else(|| category["stages"].as_array())
                .into_iter()
                .flatten()
        }))
        .filter_map(|stage| stage["id"].as_str())
        .map(str::to_owned)
        .collect();
    if let Some(list) = board["stages"].as_array_mut() {
        list.retain(|stage| stage["id"].as_str().is_some_and(|id| stages.contains(id)));
    }
    for task in tasks {
        let mut placements = task["category_stage_ids"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        placements.retain(|category, _| category_ids.contains(category.as_str()));
        if let Some(stage) = vd::values(task, "category_ids")
            .iter()
            .filter_map(Value::as_str)
            .find_map(|category| placements.get(category).filter(|stage| stage.is_string()))
        {
            task["stage_id"] = stage.clone();
        }
        task["category_stage_ids"] = json!(placements);
    }
}

pub(crate) fn task_data(app: &App, row: &Value) -> ApiResult<Value> {
    let id = row["id"]
        .as_str()
        .filter(|id| vd::uuid_text(id))
        .ok_or_else(|| error(""))?;
    let encrypted = serde_json::from_value(row["encrypted_data"].clone()).map_err(|_| error(""))?;
    let mut value = app.open(encrypted, &format!("kaban-task:{id}"), 1)?;
    if !data(&mut value) {
        return Err(error(""));
    }
    value["blocks"] = json!(list_blocks(&value, id));
    Ok(value)
}

async fn legacy_categories(
    app: &App,
    user: Uuid,
    board: &Value,
    rows: &mut [Value],
) -> ApiResult<()> {
    if !rows
        .iter()
        .any(|row| row["legacyId"].as_str().is_some_and(|id| !id.is_empty()))
    {
        return Ok(());
    }
    let legacy = if let Some(vault) = board["vaultId"].as_str() {
        let result = read::<Vec<crate::vaults::Group>>(
            app.request(Method::GET, crate::vaults::GROUPS)
                .query(&[("id", format!("eq.{vault}"))]),
        )
        .await;
        result
            .ok()
            .and_then(|rows| rows.into_iter().next())
            .map(|row| row.decode(app))
            .transpose()?
    } else {
        personal_vault::row(app, user)
            .await?
            .map(|row| row.decode(app, user))
            .transpose()?
    };
    for row in rows.iter_mut() {
        let Some(old) = row["legacyId"].as_str().filter(|id| !id.is_empty()) else {
            continue;
        };
        let name = legacy
            .as_ref()
            .and_then(|vault| {
                vd::values(vault, "categories")
                    .iter()
                    .find(|cat| cat["id"] == old)
            })
            .and_then(|cat| cat["name"].as_str())
            .unwrap_or("Перенесённые задачи");
        let updated: Vec<Value> = read(
            app.request(Method::PATCH, "/rest/v1/kaban_categories")
                .query(&[
                    ("select", "name".into()),
                    (
                        "board_id",
                        format!("eq.{}", board["id"].as_str().unwrap_or_default()),
                    ),
                    (
                        "id",
                        format!("eq.{}", row["id"].as_str().unwrap_or_default()),
                    ),
                    ("legacy_id", format!("eq.{old}")),
                ])
                .header("Prefer", "return=representation")
                .json(&json!({"name":name,"legacy_id":null})),
        )
        .await
        .map_err(|_| error(""))?;
        if !updated.is_empty() {
            row["name"] = json!(name);
        }
        row["legacyId"] = Value::Null;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Member {
    user_id: String,
}
#[derive(Deserialize)]
struct Assignment {
    user_id: String,
    role_id: String,
}

async fn board(
    State(app): State<App>,
    user: Account,
    Query(query): Query<BoardQuery>,
) -> ApiResult<Json<Value>> {
    if query.project.as_ref().is_some_and(|id| !vd::uuid_text(id)) {
        return Err(Error(StatusCode::BAD_REQUEST, "Некорректный проект"));
    }
    let vault = query.vault.as_deref().unwrap_or("personal");
    if vault != "personal" && !vd::uuid_text(vault) {
        return Err(Error(StatusCode::BAD_REQUEST, "Выберите хранилище."));
    }
    let directory = OnceCell::new();
    if let Some(ids) = query.projects.as_deref() {
        let summary = query.summary.as_deref();
        if query.project.is_some()
            || query.vault.is_some()
            || !matches!(summary, Some("deadlines" | "directory" | "planning"))
        {
            return Err(Error::invalid());
        }
        let projects = batch_projects(ids)?;
        // Each project still passes through the same actor-scoped RPC as a single board.
        let (app, directory) = (&app, &directory);
        let results = stream::iter(projects)
            .map(|project| async move {
                let result =
                    load_board(app, user.id, Some(&project), vault, summary, directory).await;
                (project, result)
            })
            .buffer_unordered(4);
        tokio::pin!(results);
        let mut data = serde_json::Map::new();
        let mut failed = 0;
        while let Some((project, result)) = results.next().await {
            match result {
                Ok(value) => {
                    data.insert(project, value);
                }
                Err(_) => failed += 1,
            }
        }
        return Ok(Json(json!({"byProject": data, "failed": failed})));
    }
    load_board(
        &app,
        user.id,
        query.project.as_deref(),
        vault,
        query.summary.as_deref(),
        &directory,
    )
    .await
    .map(Json)
}

fn batch_projects(ids: &str) -> ApiResult<Vec<String>> {
    let projects: Vec<_> = ids.split(',').collect();
    let mut seen = HashSet::new();
    if projects.len() > 40
        || projects
            .iter()
            .any(|id| !vd::uuid_text(id) || !seen.insert(*id))
    {
        return Err(Error::invalid());
    }
    Ok(projects.into_iter().map(str::to_owned).collect())
}

async fn load_board(
    app: &App,
    actor: Uuid,
    project: Option<&str>,
    vault: &str,
    summary: Option<&str>,
    directory: &OnceCell<Value>,
) -> ApiResult<Value> {
    let mut content = if let Some(project) = project {
        rpc(
            app,
            actor,
            "kaban_project_load",
            json!({"p_project":project}),
        )
        .await?
    } else {
        rpc(
            app,
            actor,
            "kaban_load",
            json!({"p_vault":(vault!="personal").then_some(vault)}),
        )
        .await?
    };
    let mut board = content["board"].take();
    let mut categories = content["categories"]
        .take()
        .as_array_mut()
        .map(std::mem::take)
        .unwrap_or_default();
    let mut tasks = content["tasks"]
        .take()
        .as_array_mut()
        .map(std::mem::take)
        .unwrap_or_default();
    scope_stages(&mut board, &categories, &mut tasks);

    if project.is_some() && summary == Some("deadlines") {
        let today = (chrono::Utc::now() + chrono::TimeDelta::hours(3))
            .date_naive()
            .to_string();
        let done: HashSet<_> = vd::values(&board, "stages")
            .iter()
            .filter(|stage| stage["done"] == true)
            .filter_map(|stage| stage["id"].as_str())
            .collect();
        let mut deadlines = Vec::new();
        for row in tasks.iter().filter(|row| {
            row["archived"] != true && !done.contains(row["stage_id"].as_str().unwrap_or(""))
        }) {
            let data = task_data(app, row)?;
            if data["dueOn"]
                .as_str()
                .is_some_and(|date| date >= today.as_str())
            {
                let mut summary = json!({"id":row["id"],"title":data["title"],"dueOn":data["dueOn"],"createdAt":row["created_at"]});
                if let Some(start) = data.get("startOn") {
                    summary["startOn"] = start.clone();
                }
                deadlines.push(summary);
            }
        }
        deadlines.sort_by(|first, last| {
            first["dueOn"]
                .as_str()
                .cmp(&last["dueOn"].as_str())
                .then_with(|| first["id"].as_str().cmp(&last["id"].as_str()))
        });
        deadlines.truncate(3);
        return Ok(json!(deadlines));
    }

    if project.is_some() && summary == Some("directory") {
        let mut rows = Vec::new();
        for row in tasks.iter().filter(|row| row["archived"] != true) {
            let data = task_data(app, row)?;
            rows.push(json!({
                "id":row["id"], "stageId":row["stage_id"], "creatorId":row["creator_id"],
                "participantIds":row["participant_ids"], "updatedAt":row["updated_at"],
                "createdAt":row["created_at"], "archived":false, "title":data["title"],
                "description":data["description"], "startOn":data["startOn"], "dueOn":data["dueOn"]
            }));
        }
        return Ok(json!({"board":{"stages":board["stages"]},"tasks":rows}));
    }

    legacy_categories(app, actor, &board, &mut categories).await?;
    let owner = actor.to_string();
    let eligible: Vec<String> = if let Some(project) = board["projectId"].as_str() {
        let result = directory.get_or_try_init(|| async {
            postgrest::rpc(app, "list_projects", json!({"p_actor":actor}))
            .await
            .map_err(|failure| projects::project_error(&failure.message))
        }).await?;
        result
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["id"] == project)
            .map(|p| {
                vd::values(p, "members")
                    .iter()
                    .filter(|m| {
                        m["permission"] != "hidden"
                            && m["sections"]["tasks"] != "hidden"
                            && m["hasAccess"] == true
                    })
                    .filter_map(|m| m["userId"].as_str())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    } else if let Some(vault) = board["vaultId"].as_str() {
        let members: Vec<Member> = read(
            app.request(Method::GET, "/rest/v1/shared_vault_members")
                .query(&[
                    ("select", "user_id".into()),
                    ("vault_id", format!("eq.{vault}")),
                ]),
        )
        .await
        .map_err(|_| error(""))?;
        members.into_iter().map(|member| member.user_id).collect()
    } else {
        vec![owner]
    };
    let mut seen = HashSet::new();
    let ids: Vec<_> = eligible
        .iter()
        .map(String::as_str)
        .chain(tasks.iter().filter_map(|row| row["creator_id"].as_str()))
        .chain(tasks.iter().flat_map(|row| {
            vd::values(row, "participant_ids")
                .iter()
                .chain(vd::values(row, "closer_ids"))
                .filter_map(Value::as_str)
        }))
        .filter(|id| seen.insert(*id))
        .map(str::to_owned)
        .collect();
    let assignment = async {
        let mut entries: Vec<Assignment> = Vec::new();
        for batch in ids.chunks(100) {
            let rows: Vec<Assignment> = read(
                app.request(Method::GET, "/rest/v1/team_role_assignments")
                    .query(&[
                        ("select", "user_id,role_id".into()),
                        ("user_id", crate::vaults::in_list(batch)),
                    ]),
            )
            .await
            .map_err(|_| Error::unavailable("Не удалось загрузить участников."))?;
            entries.extend(rows);
        }
        Ok(entries)
    };
    let (mut people, assignment, units) = tokio::try_join!(
        team::by_ids(app, actor, &ids),
        assignment,
        team::units(app)
    )?;
    for person in &mut people {
        person["roleIds"] = json!(
            assignment
                .iter()
                .filter(|row| person["id"] == row.user_id)
                .map(|row| &row.role_id)
                .collect::<Vec<_>>()
        );
    }
    let tasks=tasks.iter().map(|row|{
        let mut value=task_data(app,row)?;
        let properties=json!({"id":row["id"],"boardId":row["board_id"],"stageId":row["stage_id"],
            "categoryStageIds":row["category_stage_ids"].as_object().cloned().unwrap_or_default(),"creatorId":row["creator_id"],
            "participantIds":row["participant_ids"],"closerIds":row["closer_ids"],"locations":row["locations"],"canEdit":content["canEdit"],
            "categoryIds":row["category_ids"],"revision":row["revision"],"createdAt":row["created_at"],"closedAt":row["closed_at"],
            "updatedAt":row["updated_at"],"fileCount":row["file_count"].as_u64().or_else(||row["file_count"].as_str()?.parse().ok()),
            "archived":row["archived"]});
        value.as_object_mut().unwrap().extend(properties.as_object().unwrap().clone());
        Ok(value)
    }).collect::<ApiResult<Vec<_>>>()?;
    content["board"] = board;
    content["categories"] = json!(categories);
    content["eligibleIds"] = json!(eligible);
    content["people"] = json!(people);
    content["units"] = json!(units);
    content["tasks"] = json!(tasks);
    Ok(content)
}
