use axum::{Json, extract::State, http::StatusCode};
use futures_util::{StreamExt, TryStreamExt, stream};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    ApiResult, App, Error,
    auth::Account,
    chat_messages,
    chats::{self, Scope},
    postgrest, project_documents, project_passwords, read, team, vault_data as vd,
    vaults::Body,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Forward {
    operation_id: Uuid,
    source: Source,
    target: Target,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Source {
    #[serde(deserialize_with = "Option::deserialize")]
    project_id: Option<Uuid>,
    chat_id: Uuid,
    message_ids: Vec<Uuid>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Target {
    #[serde(deserialize_with = "Option::deserialize")]
    project_id: Option<Uuid>,
    chat_id: Uuid,
}

fn path(project: Option<Uuid>, chat: Uuid) -> (String, String) {
    (
        project.map_or_else(|| "personal".into(), |id| id.to_string()),
        chat.to_string(),
    )
}

fn message_id(actor: Uuid, operation: Uuid, message: &str) -> Uuid {
    let hash = Sha256::digest(format!("chat-forward:{actor}:{operation}:{message}").as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash[..16]);
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    Uuid::from_bytes(bytes)
}

async fn existing(app: &App, actor: Uuid, target: &Scope, id: Uuid) -> ApiResult<bool> {
    let rows: Vec<Value> = read(
        app.request(Method::GET, "/rest/v1/project_chat_messages")
            .query(&[
                ("select", "chat_id,author_id".into()),
                ("id", format!("eq.{id}")),
            ]),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось проверить пересылку"))?;
    if let Some(row) = rows.first() {
        if row["chat_id"] != target.chat || row["author_id"] != actor.to_string() {
            return Err(Error(
                StatusCode::CONFLICT,
                "Операция пересылки уже использована",
            ));
        }
        Ok(true)
    } else {
        Ok(false)
    }
}

fn new_ids(content: &mut Value, group: &str, key: &str) -> Vec<Uuid> {
    content
        .get_mut(group)
        .and_then(|value| value[key].as_array_mut())
        .into_iter()
        .flatten()
        .map(|value| {
            let id = Uuid::new_v4();
            value["id"] = json!(id);
            id
        })
        .collect()
}

async fn cleanup(app: &App, actor: Uuid, target: &Scope, files: &[String]) {
    for file in files {
        let _ = target
            .call(
                app,
                actor,
                "project_chat_file_read",
                json!({"p_file":file,"p_delete":true}),
            )
            .await;
    }
    if !files.is_empty() {
        project_documents::cleanup(app).await;
    }
}

struct Forwarder<'a> {
    app: &'a App,
    actor: Uuid,
    source: Scope,
    target: Scope,
}

impl Forwarder<'_> {
    async fn forward(
        &self,
        id: Uuid,
        row: &Value,
        mut content: Value,
        passwords: &[project_passwords::Row],
    ) -> ApiResult<()> {
        let Self {
            app,
            actor,
            source,
            target,
        } = self;
        let actor = *actor;
        let mut copies = vd::values(&content, "passwordCopies").to_vec();
        for password in vd::values(&content, "passwordIds") {
            if let Some(row) = passwords.iter().find(|row| *password == row.id) {
                copies.push(project_passwords::decode(app, &source.project, row)?);
            }
        }
        if copies.len() > 10 {
            return Err(Error(
                StatusCode::BAD_REQUEST,
                "В одном сообщении можно переслать до 10 паролей",
            ));
        }
        let tasks: Vec<_> = stream::iter(vd::values(&content, "tasks").to_vec())
            .map(|task| async move {
                let mut reference = chat_messages::task(app, actor, &task, false).await?;
                if let Some(object) = reference.as_object_mut() {
                    object.remove("available");
                    object.remove("completed");
                }
                Ok(reference)
            })
            .buffered(8)
            .try_collect::<Vec<_>>()
            .await?;
        content["tasks"] = json!(tasks);
        content["passwordIds"] = json!([]);
        content["passwordCopies"] = json!(copies);
        if content["forwardedFrom"].is_null() {
            let ids: Vec<_> = row["authorId"]
                .as_str()
                .map(str::to_owned)
                .into_iter()
                .collect();
            let people = team::by_ids(app, actor, &ids).await?;
            let name = people
                .first()
                .and_then(|person| person["fullName"].as_str())
                .filter(|name| !name.is_empty())
                .unwrap_or("Участник");
            content["forwardedFrom"] = json!({"authorId":row["authorId"],"authorName":name});
        }
        let poll = new_ids(&mut content, "poll", "options");
        let todo = new_ids(&mut content, "todo", "items");
        let originals = vd::values(row, "files");
        if content["text"] == ""
            && poll.is_empty()
            && todo.is_empty()
            && tasks.is_empty()
            && vd::values(&content, "bookings").is_empty()
            && copies.is_empty()
            && originals.is_empty()
        {
            return Err(Error(
                StatusCode::BAD_REQUEST,
                "В сообщении не осталось доступных вложений",
            ));
        }
        let sealed = app.seal(
            &content,
            &chat_messages::context(target, &id.to_string()),
            1,
        )?;
        let mut files = Vec::new();
        for file in originals {
            let result = if let Some(file) = file["id"].as_str() {
                chats::copy_attachment(app, actor, source, target, file).await
            } else {
                Err(Error::unavailable("Не удалось открыть вложение"))
            };
            match result {
                Ok(file) => files.push(file.id),
                Err(error) => {
                    cleanup(app, actor, target, &files).await;
                    return Err(error);
                }
            }
        }
        let result = postgrest::rpc(app,"chat_forward_send",json!({
            "p_actor":actor,"p_source_project":chats::project_arg(&source.project),"p_source_chat":source.chat,
            "p_source_message":row["id"],"p_source_revision":row["revision"],
            "p_target_project":chats::project_arg(&target.project),"p_target_chat":target.chat,"p_message":id,
            "p_data":sealed,"p_files":files,"p_poll_options":poll,"p_todo_items":todo,
        })).await;
        if let Err(failure) = result {
            if failure.rejected {
                cleanup(app, actor, target, &files).await;
            }
            if !existing(app, actor, target, id).await? {
                return Err(chats::error(&failure.message));
            }
        } else if !files.is_empty() {
            // A concurrent retry can find the target message already inserted by
            // another request. The file RPC only removes unattached objects.
            cleanup(app, actor, target, &files).await;
        }
        for task in tasks {
            let _ = target
                .call(
                    app,
                    actor,
                    "chat_task_link",
                    json!({
                        "p_message":id,"p_task":task["taskId"],"p_board":task["boardId"],
                    }),
                )
                .await;
        }
        Ok(())
    }
}

pub(crate) async fn send(
    State(app): State<App>,
    user: Account,
    body: Body,
) -> ApiResult<Json<Value>> {
    let input: Forward =
        serde_json::from_value(crate::vaults::payload(body)?).map_err(|_| Error::invalid())?;
    if !(1..=100).contains(&input.source.message_ids.len()) {
        return Err(Error::invalid());
    }
    let (source, target) = tokio::try_join!(
        Scope::check(
            &app,
            user.id,
            path(input.source.project_id, input.source.chat_id)
        ),
        Scope::check(
            &app,
            user.id,
            path(input.target.project_id, input.target.chat_id)
        ),
    )?;
    let forwarder = Forwarder {
        app: &app,
        actor: user.id,
        source,
        target,
    };
    let mut rows: Vec<Value> = stream::iter(input.source.message_ids)
        .map(|id| {
            let source = &forwarder.source;
            let app = &app;
            async move {
                source
                    .call(
                        app,
                        user.id,
                        "project_chat_message_get",
                        json!({"p_message":id}),
                    )
                    .await
            }
        })
        .buffered(8)
        .try_collect()
        .await?;
    rows.sort_by_key(|row| row["seq"].as_i64().unwrap_or_default());
    let mut passwords = None;
    let mut ids = Vec::with_capacity(rows.len());
    for row in rows {
        if !row["deletedAt"].is_null() {
            return Err(Error(StatusCode::NOT_FOUND, "Сообщение удалено"));
        }
        let original = row["id"]
            .as_str()
            .ok_or_else(|| Error::unavailable("Не удалось загрузить сообщение"))?;
        let id = message_id(user.id, input.operation_id, original);
        if existing(&app, user.id, &forwarder.target, id).await? {
            ids.push(id);
            continue;
        }
        if !row["activity"].is_null() {
            return Err(Error(
                StatusCode::BAD_REQUEST,
                "В сообщении не осталось доступных вложений",
            ));
        }
        let content = chat_messages::decode(&app, &forwarder.source, &row)?;
        if forwarder.source.project != "personal"
            && passwords.is_none()
            && !vd::values(&content, "passwordIds").is_empty()
        {
            passwords =
                Some(project_passwords::rows(&app, user.id, &forwarder.source.project).await?);
        }
        forwarder
            .forward(id, &row, content, passwords.as_deref().unwrap_or_default())
            .await?;
        ids.push(id);
    }
    Ok(Json(json!({"ids":ids})))
}
