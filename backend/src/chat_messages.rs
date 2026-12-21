use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::get,
};
use futures_util::{StreamExt, TryStreamExt, stream};
use regex::Regex;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    ApiResult, App, Error,
    auth::Account,
    chats::{Scope, message_id},
    kaban, postgrest, project_documents as docs, read, team, vault_data as vd,
    vaults::{Body, in_list, payload},
};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route(
            "/api/projects/{id}/chats/{chat}/messages",
            get(feed).post(send),
        )
        .route("/api/projects/{id}/chats/{chat}/materials", get(materials))
}

fn options(value: &mut Value, min: usize, max: usize, label_max: usize) -> bool {
    let Some(rows) = value.as_array_mut() else {
        return false;
    };
    if !(min..=max).contains(&rows.len()) {
        return false;
    }
    for row in rows.iter_mut() {
        let Some(fields) = row.as_object_mut() else {
            return false;
        };
        if fields.len() != 2
            || !fields.get_mut("id").is_some_and(vd::uuid)
            || !fields
                .get_mut("label")
                .is_some_and(|label| vd::trimmed(label, 1, label_max))
        {
            return false;
        }
    }
    docs::unique(value, "id")
}
fn poll(value: &mut Value) -> bool {
    vd::object(
        value,
        &[
            ("question", |v| vd::trimmed(v, 1, 300)),
            ("options", |v| options(v, 2, 20, 160)),
        ],
        &[],
    )
}
fn todo(value: &mut Value) -> bool {
    vd::object(
        value,
        &[
            ("title", |v| vd::trimmed(v, 1, 200)),
            ("items", |v| options(v, 1, 100, 300)),
        ],
        &[],
    )
}
fn ids(value: &mut Value) -> bool {
    vd::array(value, 0, 10, vd::uuid)
}
fn task_ref(value: &mut Value) -> bool {
    vd::object(value, &[("taskId", vd::uuid), ("boardId", vd::uuid)], &[])
}
fn shared_task(value: &mut Value) -> bool {
    vd::object(
        value,
        &[
            ("taskId", vd::uuid),
            ("boardId", vd::uuid),
            ("title", |v| vd::text(v, 0, 200)),
        ],
        &[
            ("projectId", |v| v.is_null() || vd::uuid(v)),
            ("vaultId", |v| v.is_null() || vd::uuid(v)),
        ],
    )
}
fn booking(value: &mut Value) -> bool {
    vd::object(
        value,
        &[
            ("id", vd::uuid),
            ("title", |v| vd::text(v, 0, 120)),
            ("date", |v| {
                v.as_str().is_some_and(|value| {
                    chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
                        .is_ok_and(|d| d.to_string() == value)
                })
            }),
            ("start", |v| vd::text(v, 5, 5)),
            ("end", |v| vd::text(v, 5, 5)),
        ],
        &[],
    )
}
fn forward(value: &mut Value) -> bool {
    vd::object(
        value,
        &[
            ("authorId", |v| v.is_null() || vd::uuid(v)),
            ("authorName", |v| vd::text(v, 0, 120)),
        ],
        &[],
    )
}
pub(crate) fn context(scope: &Scope, id: &str) -> String {
    format!("project-chat:{}:{}:{id}", scope.project, scope.chat)
}

pub(crate) fn decode(app: &App, scope: &Scope, row: &Value) -> ApiResult<Value> {
    let failure = || Error::unavailable("Не удалось расшифровать сообщение");
    let id = row["id"].as_str().ok_or_else(failure)?;
    let sealed = serde_json::from_value(row["encryptedData"].clone()).map_err(|_| failure())?;
    let mut value = app
        .open(sealed, &context(scope, id), 1)
        .map_err(|_| failure())?;
    if !vd::object(
        &mut value,
        &[("text", |v| vd::text(v, 0, 10000)), ("passwordIds", ids)],
        &[
            ("poll", poll),
            ("todo", todo),
            ("tasks", |v| vd::array(v, 0, 10, shared_task)),
            ("bookings", |v| vd::array(v, 0, 10, booking)),
            ("passwordCopies", |v| vd::array(v, 0, 10, vd::entry)),
            ("forwardedFrom", forward),
        ],
    ) {
        return Err(failure());
    }
    defaults(&mut value);
    Ok(value)
}
fn defaults(value: &mut Value) {
    for key in ["tasks", "bookings", "passwordCopies"] {
        value
            .as_object_mut()
            .unwrap()
            .entry(key)
            .or_insert_with(|| json!([]));
    }
}
fn distinct(value: &Value) -> Vec<&str> {
    let mut seen = HashSet::new();
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| seen.insert(*id))
        .collect()
}

pub(crate) async fn task(
    app: &App,
    user: Uuid,
    reference: &Value,
    strict: bool,
) -> ApiResult<Value> {
    let resolution=postgrest::rpc(app,"kaban_task_access",json!({
        "p_actor":user,"p_task":reference["taskId"],"p_write":false,"p_board":reference["boardId"]
    })).await;
    let fallback = || {
        let mut value = reference.clone();
        if value["title"].as_str().is_none_or(str::is_empty) {
            value["title"] = json!("Задача Кабана");
        }
        value["available"] = json!(false);
        value
    };
    let row = match resolution {
        Ok(value) => value,
        Err(failure) if strict => return Err(kaban::error(&failure.message)),
        Err(_) => return Ok(fallback()),
    };
    let id = reference["boardId"].as_str().ok_or_else(Error::invalid)?;
    let boards: Option<Vec<Value>> =
        read(app.request(Method::GET, "/rest/v1/kaban_boards").query(&[
            ("select", "project_id,vault_id".into()),
            ("id", format!("eq.{id}")),
        ]))
        .await
        .ok();
    let Some(board) = boards.as_ref().and_then(|boards| boards.first()) else {
        return if strict {
            Err(Error::unavailable("Не удалось открыть задачу"))
        } else {
            Ok(fallback())
        };
    };
    let data = kaban::task_data(app, &row)?;
    let mut value = json!({"taskId":reference["taskId"],"boardId":id,"title":data["title"],"projectId":board["project_id"],"vaultId":board["vault_id"]});
    if !strict {
        value["available"] = json!(true);
        value["completed"] = json!(!row["closed_at"].is_null());
    }
    Ok(value)
}
async fn bookings(app: &App, ids: &[&str]) -> ApiResult<Vec<Value>> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    let ids: Vec<_> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
    for batch in ids.chunks(100) {
        let rows: Vec<Value> = read(
            app.request(Method::GET, "/rest/v1/meeting_room_bookings")
                .query(&[
                    ("select", "id,title,booking_date,starts_at,ends_at".into()),
                    ("id", in_list(batch)),
                ]),
        )
        .await
        .map_err(|_| Error::unavailable("Не удалось загрузить брони переговорной."))?;
        result.extend(rows.iter().map(|row|{
            let time=|key:&str|row[key].as_str().and_then(|value|value.get(..5)).unwrap_or("");
            json!({"id":row["id"],"title":row["title"],"date":row["booking_date"],"start":time("starts_at"),"end":time("ends_at")})
        }));
    }
    Ok(result)
}

async fn mentions(app: &App, user: Uuid, scope: &Scope, text: &str) -> ApiResult<Vec<String>> {
    static HANDLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[p{L}p{N}_]+").unwrap());
    if !text.contains('@') {
        return Ok(vec![]);
    }
    let chats = scope
        .call(app, user, "project_chat_list", json!({}))
        .await?;
    let Some(chat) = chats
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == scope.chat))
    else {
        return Ok(vec![]);
    };
    let participants: Vec<_> = vd::values(chat, "members")
        .iter()
        .filter_map(|row| row["userId"].as_str())
        .collect();
    if participants.is_empty() {
        return Ok(vec![]);
    }
    let profiles: Vec<Value> = read(app.request(Method::GET, "/rest/v1/team_profiles").query(&[
        ("select", "user_id,full_name".into()),
        ("user_id", in_list(participants)),
    ]))
    .await
    .map_err(|_| Error::unavailable("Не удалось проверить упоминания"))?;
    let handles: HashSet<_> = text
        .match_indices('@')
        .filter_map(|(index, _)| {
            if text[..index]
                .chars()
                .next_back()
                .is_some_and(|ch| HANDLE.is_match(ch.encode_utf8(&mut [0; 4])))
            {
                return None;
            }
            HANDLE
                .find(&text[index + 1..])
                .filter(|value| value.start() == 0)
                .map(|value| value.as_str().to_lowercase())
        })
        .collect();
    let bases: Vec<_> = profiles
        .iter()
        .filter_map(|row| {
            let id = row["user_id"].as_str()?;
            let normalized = icu_normalizer::ComposingNormalizer::new_nfkc()
                .normalize(row["full_name"].as_str().unwrap_or(""));
            let base = HANDLE
                .find_iter(&normalized)
                .map(|m| m.as_str())
                .collect::<String>()
                .to_lowercase();
            Some((
                id,
                if base.is_empty() {
                    "участник".to_string()
                } else {
                    base
                },
            ))
        })
        .collect();
    Ok(bases
        .iter()
        .filter_map(|(id, base)| {
            let duplicate = bases
                .iter()
                .any(|(other, name)| other != id && name == base);
            let handle = if duplicate {
                format!("{base}_{}", id.get(..8).unwrap_or_default())
            } else {
                base.clone()
            };
            handles.contains(&handle).then(|| (*id).to_owned())
        })
        .collect())
}

async fn send(
    State(app): State<App>,
    user: Account,
    Path(path): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, path).await?;
    let input = vd::request(
        payload(body)?,
        &[
            ("id", vd::uuid),
            ("text", |v| vd::trimmed(v, 0, 10000)),
            ("fileIds", ids),
            ("passwordIds", ids),
        ],
        &[
            ("poll", poll),
            ("todo", todo),
            ("tasks", |v| vd::array(v, 0, 10, task_ref)),
            ("bookingIds", ids),
        ],
    )?;
    let required = |value: &Value, key: &str| !vd::values(value, key).is_empty();
    if input["text"] == ""
        && !required(&input, "fileIds")
        && !required(&input, "passwordIds")
        && !required(&input, "tasks")
        && !required(&input, "bookingIds")
        && input["poll"].is_null()
        && input["todo"].is_null()
    {
        return Err(Error::invalid());
    }
    let app_ref = &app;
    let actor = user.id;
    let tasks: Vec<_> = stream::iter(vd::values(&input, "tasks").to_vec())
        .map(|reference| async move { task(app_ref, actor, &reference, true).await })
        .buffered(8)
        .try_collect()
        .await?;
    let booking_ids = distinct(&input["bookingIds"]);
    let found = bookings(&app, &booking_ids).await?;
    if found.len() != booking_ids.len() {
        return Err(Error(StatusCode::NOT_FOUND, "Выбранная бронь недоступна."));
    }
    let mut content = json!({"text":input["text"],"passwordIds":distinct(&input["passwordIds"]),"tasks":tasks,"bookings":found});
    for field in ["poll", "todo"] {
        if let Some(value) = input.get(field) {
            content[field] = value.clone();
        }
    }
    let id = input["id"].as_str().unwrap();
    let mentions = mentions(&app, user.id, &scope, content["text"].as_str().unwrap()).await?;
    let sealed = app.seal(&content, &context(&scope, id), 1)?;
    scope.call(&app,user.id,"chat_send_message",json!({"p_message":id,"p_data":sealed,"p_files":distinct(&input["fileIds"]),
        "p_passwords":content["passwordIds"],"p_mentions":mentions,
        "p_poll_options":vd::values(&input["poll"],"options").iter().map(|row|&row["id"]).collect::<Vec<_>>(),
        "p_todo_items":vd::values(&input["todo"],"items").iter().map(|row|&row["id"]).collect::<Vec<_>>(),
        "p_tasks":vd::values(&input,"tasks")})).await.map(Json)
}

pub(crate) async fn edit(
    State(app): State<App>,
    user: Account,
    Path((project, chat, id)): Path<(String, String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, (project, chat)).await?;
    let id = message_id(&id)?;
    let input = vd::request(
        payload(body)?,
        &[
            ("revision", vd::revision),
            ("text", |v| vd::trimmed(v, 0, 10000)),
        ],
        &[],
    )?;
    let row = scope
        .call(
            &app,
            user.id,
            "project_chat_message_get",
            json!({"p_message":id}),
        )
        .await?;
    if !row["deletedAt"].is_null() {
        return Err(Error(StatusCode::NOT_FOUND, "Сообщение удалено"));
    }
    if row["authorId"] != user.id.to_string() {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Редактировать сообщение может только отправитель",
        ));
    }
    let mut content = decode(&app, &scope, &row)?;
    if content["text"] != input["text"] {
        content.as_object_mut().unwrap().remove("forwardedFrom");
    }
    content["text"] = input["text"].clone();
    if content["text"] == ""
        && vd::values(&row, "files").is_empty()
        && content["poll"].is_null()
        && content["todo"].is_null()
        && ["passwordIds", "tasks", "bookings", "passwordCopies"]
            .iter()
            .all(|key| vd::values(&content, key).is_empty())
    {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Сообщение не может быть пустым",
        ));
    }
    let mentions = mentions(&app, user.id, &scope, content["text"].as_str().unwrap()).await?;
    let sealed = app.seal(&content, &context(&scope, id), 1)?;
    scope
        .call(
            &app,
            user.id,
            "project_chat_message_change",
            json!({"p_message":id,"p_revision":input["revision"],
        "p_action":"edit","p_data":sealed,"p_mentions":mentions}),
        )
        .await?;
    Ok(crate::chats::ok())
}

#[derive(Deserialize)]
struct MessageQuery {
    before: Option<u64>,
    around: Option<u64>,
    #[serde(default)]
    search: String,
    pinned: Option<String>,
}
#[derive(Deserialize)]
struct Page {
    messages: Vec<Value>,
    #[serde(rename = "nextBefore")]
    next_before: Option<u64>,
}

async fn feed(
    State(app): State<App>,
    user: Account,
    Path(path): Path<(String, String)>,
    query: Result<Query<MessageQuery>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<Json<Value>> {
    let scope = Scope::check(&app, user.id, path).await?;
    let invalid = || {
        Error(
            StatusCode::BAD_REQUEST,
            "Некорректный поиск или страница сообщений",
        )
    };
    let Query(query) = query.map_err(|_| invalid())?;
    let search = query.search.trim();
    let pinned = match query.pinned.as_deref() {
        None | Some("false") => false,
        Some("true") => true,
        _ => return Err(invalid()),
    };
    let allowed = |value| value > 0 && value <= 9_007_199_254_740_991;
    if query.before.is_some_and(|seq| !allowed(seq))
        || query.around.is_some_and(|seq| !allowed(seq))
        || search.encode_utf16().count() > 200
        || query.around.is_some() && (query.before.is_some() || !search.is_empty() || pinned)
    {
        return Err(invalid());
    }
    let mut cursor = query.before;
    if let Some(around) = query.around {
        let rows: Vec<Value> = read(
            app.request(Method::GET, "/rest/v1/project_chat_messages")
                .query(&[
                    ("select", "seq".into()),
                    ("chat_id", format!("eq.{}", scope.chat)),
                    ("seq", format!("gt.{around}")),
                    ("order", "seq.asc".into()),
                    ("limit", "25".into()),
                ]),
        )
        .await
        .map_err(|_| Error::unavailable("Не удалось загрузить сообщения рядом с выбранным"))?;
        cursor = rows.get(24).and_then(|row| row["seq"].as_u64());
    }
    let search = icu_normalizer::ComposingNormalizer::new_nfkc()
        .normalize(search)
        .to_lowercase();
    let mut matches = Vec::new();
    for _ in 0..if search.is_empty() { 1 } else { 17 } {
        let value = scope
            .call(
                &app,
                user.id,
                "project_chat_feed",
                json!({"p_before":cursor,"p_pinned":pinned}),
            )
            .await?;
        let page: Page = serde_json::from_value(value)
            .map_err(|_| Error::unavailable("Не удалось загрузить сообщения"))?;
        if search.is_empty() {
            return page_response(&app, user.id, &scope, page.messages, page.next_before).await;
        }
        for row in page.messages.into_iter().rev() {
            if !row["deletedAt"].is_null() || !row["activity"].is_null() {
                continue;
            }
            if searchable(&decode(&app, &scope, &row)?).contains(&search) {
                let next = row["seq"].as_u64();
                matches.push(row);
                if matches.len() == 60 {
                    matches.reverse();
                    return page_response(&app, user.id, &scope, matches, next).await;
                }
            }
        }
        cursor = page.next_before;
        if cursor.is_none() {
            break;
        }
    }
    matches.reverse();
    page_response(&app, user.id, &scope, matches, cursor).await
}

fn searchable(content: &Value) -> String {
    let mut fields = vec![
        &content["text"],
        &content["poll"]["question"],
        &content["todo"]["title"],
    ];
    for (group, key) in [
        (&content["poll"]["options"], "label"),
        (&content["todo"]["items"], "label"),
        (&content["tasks"], "title"),
        (&content["bookings"], "title"),
        (&content["passwordCopies"], "title"),
    ] {
        fields.extend(group.as_array().into_iter().flatten().map(|row| &row[key]));
    }
    let text = fields
        .into_iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    icu_normalizer::ComposingNormalizer::new_nfkc()
        .normalize(&text)
        .to_lowercase()
}

fn activity(value: &Value) -> Option<Value> {
    let kind = value["kind"].as_str()?;
    match kind {
        "created" | "avatar-changed" | "avatar-removed" => Some(json!({"kind":kind})),
        "pinned" | "unpinned" => value["messageSeq"]
            .as_u64()
            .filter(|seq| *seq > 0)
            .map(|seq| json!({"kind":kind,"messageSeq":seq})),
        "members-added" | "members-removed" => value["memberIds"]
            .as_array()
            .filter(|ids| {
                (1..=100).contains(&ids.len())
                    && ids.iter().all(|id| id.as_str().is_some_and(vd::uuid_text))
            })
            .map(|ids| json!({"kind":kind,"memberIds":ids})),
        "renamed" => value["name"]
            .as_str()
            .filter(|name| (1..=120).contains(&name.encode_utf16().count()))
            .map(|name| json!({"kind":kind,"name":name})),
        _ => None,
    }
}

async fn page_response(
    app: &App,
    user: Uuid,
    scope: &Scope,
    rows: Vec<Value>,
    cursor: Option<u64>,
) -> ApiResult<Json<Value>> {
    let mut profiles = HashSet::new();
    let mut parsed = Vec::new();
    let mut authors = HashSet::new();
    for row in rows {
        if let Some(id) = row["authorId"].as_str() {
            authors.insert(id.to_owned());
            profiles.insert(id.to_owned());
        }
        let action = activity(&row["activity"]);
        if let Some(value) = &action {
            profiles.extend(
                vd::values(value, "memberIds")
                    .iter()
                    .take(3)
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            );
        }
        let content = if row["deletedAt"].is_null() && row["activity"].is_null() {
            decode(app, scope, &row)?
        } else {
            json!({"text":"","passwordIds":[],"tasks":[],"bookings":[],"passwordCopies":[]})
        };
        parsed.push((row, action, content));
    }
    let booking_ids: Vec<_> = parsed
        .iter()
        .flat_map(|(_, _, content)| vd::values(content, "bookings"))
        .filter_map(|row| row["id"].as_str())
        .collect();
    let ids: Vec<_> = authors.into_iter().collect();
    let (people, references) =
        tokio::try_join!(team::by_ids(app, user, &ids), bookings(app, &booking_ids))?;
    let profile_ids: Vec<_> = profiles.into_iter().collect();
    let mut names = HashMap::new();
    for batch in profile_ids.chunks(100) {
        let rows: Vec<Value> = read(app.request(Method::GET, "/rest/v1/team_profiles").query(&[
            ("select", "user_id,full_name".into()),
            ("user_id", in_list(batch)),
        ]))
        .await
        .map_err(|_| Error::unavailable("Не удалось загрузить участников беседы"))?;
        for row in rows {
            if let (Some(id), Some(name)) = (row["user_id"].as_str(), row["full_name"].as_str()) {
                names.insert(id.to_owned(), name.to_owned());
            }
        }
    }
    let task_refs: Vec<_> = parsed
        .iter()
        .enumerate()
        .flat_map(|(index, (_, _, content))| {
            vd::values(content, "tasks")
                .iter()
                .cloned()
                .map(move |reference| (index, reference))
        })
        .collect();
    let resolved: Vec<(usize, Value)> = stream::iter(task_refs)
        .map(|(index, reference)| async move {
            task(app, user, &reference, false)
                .await
                .map(|task| (index, task))
        })
        .buffered(8)
        .try_collect()
        .await?;
    let mut by_row: Vec<Vec<Value>> = vec![vec![]; parsed.len()];
    for (index, task) in resolved {
        by_row[index].push(task);
    }
    let mut output = Vec::new();
    for ((mut row, action, mut content), tasks) in parsed.into_iter().zip(by_row) {
        let author = people.iter().find(|person| person["id"] == row["authorId"]);
        let action = action.map(|action| {
            let ids = vd::values(&action, "memberIds");
            if ids.is_empty() {
                return action;
            }
            let names = ids
                .iter()
                .take(3)
                .filter_map(Value::as_str)
                .map(|id| {
                    names
                        .get(id)
                        .map(String::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Участник")
                })
                .collect::<Vec<_>>();
            json!({"kind":action["kind"],"memberCount":ids.len(),"memberNames":names})
        });

        let bookings: Vec<_> = vd::values(&content, "bookings")
            .iter()
            .map(|old| {
                let current = references.iter().find(|booking| booking["id"] == old["id"]);
                let mut value = current.unwrap_or(old).clone();
                value["available"] = json!(current.is_some());
                value
            })
            .collect();
        let mut files = Vec::new();
        if row["deletedAt"].is_null() && row["activity"].is_null() {
            for file in vd::values(&row, "files") {
                let id = file["id"]
                    .as_str()
                    .ok_or_else(|| Error::unavailable("Не удалось открыть вложение"))?;
                let data = serde_json::from_value(file["encryptedData"].clone())
                    .map_err(|_| Error::unavailable("Не удалось открыть вложение"))?;
                let metadata: docs::Metadata = app.open(data, &scope.file_context(id), 1)?;
                files.push(crate::chats::file_meta(
                    metadata,
                    id,
                    file["documentId"].as_str().map(str::to_owned),
                    file["revision"].as_i64().unwrap_or(1),
                    file["createdBy"] == user.to_string(),
                ));
            }
        }
        let message = row
            .as_object_mut()
            .ok_or_else(|| Error::unavailable("Не удалось открыть сообщение"))?;
        message.remove("activity");
        message.remove("encryptedData");
        content["tasks"] = json!(tasks);
        content["bookings"] = json!(bookings);
        message.extend(
            content
                .as_object_mut()
                .map(std::mem::take)
                .unwrap_or_default(),
        );
        if let Some(action) = action {
            message.insert("activity".into(), action);
        }
        row["files"] = json!(files);
        row["authorName"] = json!(
            author
                .and_then(|row| row["fullName"].as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("Участник")
        );
        row["authorAvatarUrl"] = json!(
            author
                .and_then(|row| row["avatarUrl"].as_str())
                .unwrap_or("")
        );
        output.push(row);
    }
    Ok(Json(json!({"messages":output,"nextBefore":cursor})))
}

#[derive(Deserialize)]
struct MaterialsQuery {
    tab: String,
    #[serde(default)]
    q: String,
    before: Option<u64>,
}

async fn materials(
    State(app): State<App>,
    user: Account,
    Path(path): Path<(String, String)>,
    query: Result<Query<MaterialsQuery>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<Json<Value>> {
    static LINKS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)https?://[^\s<>"']+"#).unwrap());
    let scope = Scope::check(&app, user.id, path).await?;
    let invalid = || Error(StatusCode::BAD_REQUEST, "Некорректный поиск материалов");
    let Query(query) = query.map_err(|_| invalid())?;
    if !matches!(query.tab.as_str(), "media" | "files" | "links" | "gifs")
        || query.q.trim().encode_utf16().count() > 200
        || query
            .before
            .is_some_and(|id| !(1..=9_007_199_254_740_991).contains(&id))
    {
        return Err(invalid());
    }
    let normalizer = icu_normalizer::ComposingNormalizer::new_nfkc();
    let normalized = normalizer.normalize(query.q.trim()).to_lowercase();
    let terms: Vec<_> = normalized.split_whitespace().collect();
    let matches = |value: &str| {
        let value = normalizer.normalize(value).to_lowercase();
        terms.iter().all(|term| value.contains(term))
    };
    let actor = user.id.to_string();
    let mut cursor = json!(query.before);
    for _ in 0..8 {
        let result = scope
            .call(
                &app,
                user.id,
                "project_chat_feed",
                json!({"p_before":cursor}),
            )
            .await?;
        let mut items = Vec::new();
        for row in vd::values(&result, "messages").iter().rev() {
            if !row["deletedAt"].is_null() || !row["activity"].is_null() {
                continue;
            }
            if query.tab == "links" {
                let content = decode(&app, &scope, row)?;
                let text = content["text"].as_str().unwrap_or("");
                let mut seen = HashSet::new();
                for url in LINKS.find_iter(text) {
                    let url = url
                        .as_str()
                        .trim_end_matches(['.', ',', '!', '?', ';', ':', ']', ')', '}']);
                    if seen.insert(url) && matches(url) {
                        items.push(json!({"seq":row["seq"],"url":url}));
                    }
                }
            } else if !vd::values(row, "files").is_empty() {
                let content = if terms.is_empty() {
                    Value::Null
                } else {
                    decode(&app, &scope, row)?
                };
                let caption = content["text"].as_str().unwrap_or("");
                for file in vd::values(row, "files") {
                    let failure = || Error::unavailable("Не удалось открыть вложение");
                    let id = file["id"].as_str().ok_or_else(failure)?;
                    let encrypted = serde_json::from_value(file["encryptedData"].clone())
                        .map_err(|_| failure())?;
                    let metadata: docs::Metadata =
                        app.open(encrypted, &scope.file_context(id), 1)?;
                    let tab = match metadata.media_type.as_str() {
                        "image/gif" => "gifs",
                        media if media.starts_with("image/") || media.starts_with("video/") => {
                            "media"
                        }
                        _ => "files",
                    };
                    if tab == query.tab && matches(&format!("{} {caption}", metadata.name)) {
                        let file = crate::chats::file_meta(
                            metadata,
                            id,
                            file["documentId"].as_str().map(str::to_owned),
                            file["revision"].as_i64().unwrap_or(1),
                            file["createdBy"] == actor,
                        );
                        items.push(json!({"seq":row["seq"],"file":file}));
                    }
                }
            }
        }
        cursor = result["nextBefore"].clone();
        if !items.is_empty() || cursor.is_null() || cursor == 0 {
            return Ok(Json(json!({"items":items,"nextBefore":cursor})));
        }
    }
    Ok(Json(json!({"items":[],"nextBefore":cursor})))
}
