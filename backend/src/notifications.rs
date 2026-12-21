use axum::{
    Json, Router,
    extract::{State, rejection::JsonRejection},
    routing::{get, post, put},
};
use chrono::{NaiveDate, Utc};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{ApiResult, App, Error, auth::Account};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/notifications", get(list).delete(dismiss))
        .route("/api/notifications/read", post(read))
        .route("/api/notifications/settings", put(settings))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ids {
    ids: Vec<Uuid>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct All {
    all: bool,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Dismiss {
    Ids(Ids),
    All(All),
}

async fn patch(
    app: &App,
    user: Account,
    ids: Option<&[Uuid]>,
    values: Value,
    failure: &'static str,
) -> ApiResult<Json<Value>> {
    let mut request = app
        .request(Method::PATCH, "/rest/v1/app_notifications")
        .query(&[
            ("user_id", format!("eq.{}", user.id)),
            ("dismissed_at", "is.null".into()),
        ]);
    if let Some(ids) = ids {
        let ids = ids
            .iter()
            .map(Uuid::to_string)
            .collect::<Vec<_>>()
            .join(",");
        request = request.query(&[("id", format!("in.({ids})"))]);
    }
    request
        .json(&values)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::unavailable(failure))?;
    Ok(Json(json!({"ok": true})))
}

async fn dismiss(
    State(app): State<App>,
    user: Account,
    body: Result<Json<Dismiss>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(body) = body.map_err(|_| Error::invalid())?;
    let ids = match &body {
        Dismiss::Ids(body) if (1..=100).contains(&body.ids.len()) => Some(body.ids.as_slice()),
        Dismiss::All(body) if body.all => None,
        _ => return Err(Error::invalid()),
    };
    patch(
        &app,
        user,
        ids,
        json!({
            "dismissed_at": Utc::now().to_rfc3339(), "title": "", "message": "",
            "vault_id": null, "entry_id": null, "field_id": null
        }),
        "Не удалось очистить уведомления",
    )
    .await
}

async fn read(
    State(app): State<App>,
    user: Account,
    body: Result<Json<Ids>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(body) = body.map_err(|_| Error::invalid())?;
    if body.ids.len() > 100 {
        return Err(Error::invalid());
    }
    if body.ids.is_empty() {
        return Ok(Json(json!({"ok": true})));
    }
    patch(
        &app,
        user,
        Some(&body.ids),
        json!({"read_at": Utc::now().to_rfc3339()}),
        "Notifications unavailable",
    )
    .await
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Settings {
    lead_days: Vec<u16>,
    repeat_every_days: u16,
    custom_dates: Vec<String>,
    shared_changes: bool,
    #[serde(default = "yes")]
    meeting_room: bool,
    subscriptions: bool,
    #[serde(default = "yes")]
    push_enabled: bool,
}
fn yes() -> bool {
    true
}

async fn settings(
    State(app): State<App>,
    user: Account,
    body: Result<Json<Settings>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(mut settings) = body.map_err(|_| Error::invalid())?;
    if settings.lead_days.len() > 12
        || settings.lead_days.iter().any(|days| *days > 3650)
        || settings.repeat_every_days > 365
        || settings.custom_dates.len() > 12
        || settings.custom_dates.iter().any(|value| {
            value.len() != 10
                || value.starts_with("0000")
                || !NaiveDate::parse_from_str(value, "%Y-%m-%d")
                    .is_ok_and(|date| date.to_string() == *value)
        })
    {
        return Err(Error::invalid());
    }
    settings.lead_days.sort_unstable_by(|a, b| b.cmp(a));
    settings.lead_days.dedup();
    app.request(Method::POST, "/rest/v1/notification_preferences").header("Prefer", "resolution=merge-duplicates")
        .json(&json!({"user_id": user.id, "settings": settings, "updated_at": Utc::now().to_rfc3339()}))
        .send().await.and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::unavailable("Notifications unavailable"))?;
    Ok(Json(json!({"settings": settings})))
}

use crate::{
    chat_messages, chats, kaban, postgrest,
    project_closing::{s, today},
    read as db_read, vault_data as vd, vaults,
};
use std::collections::HashSet;

fn unavailable() -> Error {
    Error::unavailable("Notifications unavailable")
}
fn date(value: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()
}
fn label(value: &str) -> String {
    use chrono::Datelike;
    date(value)
        .map(|d| {
            format!(
                "{} {} {} г.",
                d.day(),
                [
                    "янв.",
                    "февр.",
                    "мар.",
                    "апр.",
                    "мая",
                    "июн.",
                    "июл.",
                    "авг.",
                    "сент.",
                    "окт.",
                    "нояб.",
                    "дек."
                ][d.month0() as usize],
                d.year()
            )
        })
        .unwrap_or_else(|| "—".into())
}
fn due(sub: &Value, rules: &Value, today: NaiveDate) -> Option<NaiveDate> {
    let paid = date(s(sub, "paidUntil"))?;
    let mut dates: Vec<_> = vd::values(rules, "leadDays")
        .iter()
        .filter_map(|d| {
            d.as_i64()
                .and_then(|d| paid.checked_sub_signed(chrono::Duration::days(d)))
        })
        .chain(
            vd::values(rules, "customDates")
                .iter()
                .filter_map(|d| d.as_str().and_then(date)),
        )
        .collect();
    let first = *dates.iter().min()?;
    if today < first {
        return None;
    }
    let repeat = rules["repeatEveryDays"].as_i64().unwrap_or_default();
    if repeat > 0 {
        dates.push(first + chrono::Duration::days((today - first).num_days() / repeat * repeat));
    }
    dates.into_iter().filter(|d| *d <= today).max()
}
async fn reminders(
    app: &App,
    user: Uuid,
    sources: &[crate::vault_sources::Source],
    settings: &Value,
) -> ApiResult<HashSet<String>> {
    let today = date(&today()).unwrap();
    let mut active = HashSet::new();
    let mut seen = HashSet::new();
    let mut inserts = Vec::new();
    for source in sources {
        for entry in &source.entries {
            let card = s(entry, "sharedCardId");
            if !card.is_empty() && !seen.insert(card) {
                continue;
            }
            let fields: Vec<_> = if entry["kind"] == "subscription" {
                entry.get("financeSubscription").into_iter().collect()
            } else {
                vd::values(entry, "customFields").iter().collect()
            };
            for field in fields {
                let sub = &field["subscription"];
                if field["type"] != "subscription" || sub.is_null() {
                    continue;
                }
                let Some(paid) = date(s(sub, "paidUntil")) else {
                    continue;
                };
                if date(s(sub, "endsOn")).is_some_and(|end| today >= end || paid >= end) {
                    continue;
                }
                let key = format!(
                    "{}/{}/{}/{}",
                    source.id,
                    s(entry, "id"),
                    s(field, "id"),
                    paid
                );
                active.insert(key.clone());
                if let Some(scheduled) = due(
                    sub,
                    sub.get("reminders")
                        .filter(|v| !v.is_null())
                        .unwrap_or(settings),
                    today,
                ) {
                    let title = if paid < today {
                        "Подписка закончилась"
                    } else if paid == today {
                        "Подписка заканчивается сегодня"
                    } else {
                        "Скоро заканчивается подписка"
                    };
                    inserts.push(json!({"user_id":user,"kind":"subscription","dedupe_key":format!("subscription/{key}/{scheduled}"),"source_vault":if source.id=="personal"{Value::Null}else{json!(source.id)},"vault_id":source.id,"entry_id":entry["id"],"field_id":field["id"],"title":title,"message":format!("{} · {}. Оплачено до {}. Хранилище: {}.",s(entry,"title"),s(field,"label"),label(s(sub,"paidUntil")),source.name)}));
                }
            }
        }
    }
    for batch in inserts.chunks(100) {
        app.request(Method::POST, "/rest/v1/app_notifications")
            .query(&[("on_conflict", "user_id,dedupe_key")])
            .header("Prefer", "resolution=ignore-duplicates")
            .json(batch)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| unavailable())?;
    }
    Ok(active)
}
fn base(row: &Value) -> Value {
    json!({"id":row["id"],"kind":row["kind"],"title":row["title"],"message":row["message"],"createdAt":row["created_at"],"readAt":row["read_at"],"vaultId":row["vault_id"],"entryId":row["entry_id"],"fieldId":row["field_id"]})
}
async fn list(State(app): State<App>, user: Account) -> ApiResult<Json<Value>> {
    let stored: Vec<Value> = db_read(
        app.request(Method::GET, "/rest/v1/notification_preferences")
            .query(&[
                ("select", "settings".into()),
                ("user_id", format!("eq.{}", user.id)),
            ]),
    )
    .await
    .map_err(|_| unavailable())?;
    let mut settings = json!({"sharedChanges":true,"meetingRoom":true,"subscriptions":true,"pushEnabled":true,"leadDays":[7,3,1,0],"repeatEveryDays":0,"customDates":[]});
    if let Some(row) = stored.first() {
        let parsed: Settings =
            serde_json::from_value(row["settings"].clone()).map_err(|_| unavailable())?;
        settings = json!(parsed);
    }
    let (sources, ids) = crate::vault_sources::load(&app, user.id, None).await?;
    let active = if settings["subscriptions"] == true {
        reminders(&app, user.id, &sources, &settings).await?
    } else {
        HashSet::new()
    };
    let records: Vec<Value> = db_read(
        app.request(Method::GET, "/rest/v1/app_notifications")
            .query(&[
                ("user_id", format!("eq.{}", user.id)),
                ("dismissed_at", "is.null".into()),
                ("order", "created_at.desc".into()),
                ("limit", "500".into()),
            ]),
    )
    .await
    .map_err(|_| unavailable())?;
    let mut items: Vec<_> = records
        .iter()
        .filter(|row| {
            let kind = s(row, "kind");
            !matches!(kind, "project-chat" | "kaban" | "meeting-room")
                && (row["source_vault"].is_null()
                    || ids.iter().any(|id| row["source_vault"] == *id))
                && if kind == "shared" {
                    settings["sharedChanges"] == true
                } else {
                    settings["subscriptions"] == true
                        && active.iter().any(|key| {
                            s(row, "dedupe_key").starts_with(&format!("subscription/{key}/"))
                        })
                }
        })
        .take(100)
        .map(base)
        .collect();
    if settings["sharedChanges"] == true {
        items.extend(task_items(&app, user.id, &records).await?);
    }
    items.extend(chat_items(&app, user.id, &records).await?);
    if settings["meetingRoom"] == true {
        let rows: Vec<_> = records
            .iter()
            .filter(|r| r["kind"] == "meeting-room")
            .take(100)
            .collect();
        let ids: Vec<_> = rows
            .iter()
            .filter_map(|r| r["meeting_booking_id"].as_str())
            .collect();
        let live = if ids.is_empty() {
            vec![]
        } else {
            db_read::<Vec<Value>>(
                app.request(Method::GET, "/rest/v1/meeting_room_bookings")
                    .query(&[("select", "id".into()), ("id", vaults::in_list(ids))]),
            )
            .await
            .map_err(|_| unavailable())?
        };
        for row in rows {
            let mut item = base(row);
            item["vaultId"] = Value::Null;
            item["entryId"] = Value::Null;
            item["fieldId"] = Value::Null;
            if !row["meeting_booking_id"].is_null() {
                item["bookingId"] = row["meeting_booking_id"].clone();
            }
            item["available"] = json!(live.iter().any(|r| r["id"] == row["meeting_booking_id"]));
            items.push(item);
        }
    }
    items.sort_by(|a, b| s(b, "createdAt").cmp(s(a, "createdAt")));
    items.truncate(100);
    Ok(Json(json!({"settings":settings,"notifications":items})))
}
async fn chat_items(app: &App, user: Uuid, records: &[Value]) -> ApiResult<Vec<Value>> {
    let ids: Vec<_> = records
        .iter()
        .filter(|r| r["kind"] == "project-chat")
        .map(|r| &r["id"])
        .collect();
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let rows = postgrest::rpc(
        app,
        "project_chat_notification_messages",
        json!({"p_actor":user,"p_ids":ids}),
    )
    .await
    .map_err(|e| chats::error(&e.message))?;
    let mut items = Vec::new();
    for row in rows.as_array().ok_or_else(unavailable)? {
        let Some(record) = records.iter().find(|r| r["id"] == row["notificationId"]) else {
            continue;
        };
        let scope = chats::Scope {
            project: row["projectId"].as_str().unwrap_or("personal").to_owned(),
            chat: s(row, "chatId").to_owned(),
        };
        let message = &row["message"];
        let content = chat_messages::decode(app, &scope, message)?;
        let preview = if !s(&content, "text").is_empty() {
            s(&content, "text").to_owned()
        } else if !content["poll"].is_null() {
            format!("Голосование: {}", s(&content["poll"], "question"))
        } else if !content["todo"].is_null() {
            format!("Список дел: {}", s(&content["todo"], "title"))
        } else if let Some(task) = vd::values(&content, "tasks").first() {
            format!("Задача: {}", s(task, "title"))
        } else if let Some(booking) = vd::values(&content, "bookings").first() {
            format!("Бронь: {}", s(booking, "title"))
        } else if !vd::values(&content, "passwordIds").is_empty()
            || !vd::values(&content, "passwordCopies").is_empty()
        {
            "Пароль".into()
        } else {
            "Вложение".into()
        };
        let mention = vd::values(message, "mentionIds").contains(&json!(user));
        items.push(json!({"id":record["id"],"kind":"project-chat","title":format!("{} · {}",if mention{"Вас упомянули"}else{"Новое сообщение"},s(row,"chatName")),"message":format!("{} · {}",s(row,"projectName"),crate::project_documents::truncated(&preview,180)),"createdAt":record["created_at"],"readAt":record["read_at"],"projectId":row["projectId"],"chatId":row["chatId"],"messageSeq":message["seq"],"vaultId":null,"entryId":null,"fieldId":null}));
    }
    Ok(items)
}
async fn task_items(app: &App, user: Uuid, records: &[Value]) -> ApiResult<Vec<Value>> {
    let keys: Vec<_> = records
        .iter()
        .filter(|r| r["kind"] == "kaban")
        .filter_map(|r| r["kaban_key"].as_str())
        .collect();
    if keys.is_empty() {
        return Ok(vec![]);
    }
    let rows = kaban::rpc(
        app,
        user,
        "kaban_notification_events",
        json!({"p_keys":keys}),
    )
    .await?;
    let rows = rows.as_array().ok_or_else(unavailable)?;
    let mut ids = HashSet::new();
    for row in rows {
        if let Some(id) = row["actor_id"].as_str() {
            ids.insert(id);
        }
        for key in ["task_snapshot", "before_data", "after_data"] {
            let data = &row[key];
            if let Some(id) = data["creator_id"].as_str() {
                ids.insert(id);
            }
            for key in ["participant_ids", "closer_ids"] {
                ids.extend(vd::values(data, key).iter().filter_map(Value::as_str));
            }
        }
    }
    let profiles = if ids.is_empty() {
        vec![]
    } else {
        db_read::<Vec<Value>>(app.request(Method::GET, "/rest/v1/team_profiles").query(&[
            ("select", "user_id,full_name".into()),
            ("user_id", vaults::in_list(ids)),
        ]))
        .await
        .map_err(|_| unavailable())?
    };
    let name = |id: &Value| {
        profiles
            .iter()
            .find(|p| p["user_id"] == *id)
            .map(|p| s(p, "full_name"))
            .filter(|n| !n.is_empty())
            .unwrap_or("Участник")
    };
    let mut items = Vec::new();
    for record in records.iter().filter(|r| r["kind"] == "kaban") {
        let Some(row) = rows
            .iter()
            .find(|r| r["activity_key"] == record["kaban_key"])
        else {
            continue;
        };
        let a = &row["before_data"];
        let b = &row["after_data"];
        let snapshot = &row["task_snapshot"];
        let previous = if row["entity"] == "task" && !a.is_null() {
            Some(kaban::task_data(app, a)?)
        } else {
            None
        };
        let next = if row["entity"] == "task" && !b.is_null() {
            Some(kaban::task_data(app, b)?)
        } else if !snapshot.is_null() {
            Some(kaban::task_data(app, snapshot)?)
        } else {
            None
        };
        let mut details = Vec::<String>::new();
        let mut action = "Изменена задача";
        match s(row, "entity") {
            "file" => {
                action = if row["action"] == "INSERT" {
                    "Добавлен файл"
                } else {
                    "Удалён файл"
                };
                let data = if b.is_null() { a } else { b };
                let file: Value = app.open(
                    serde_json::from_value(data["encrypted_data"].clone())
                        .map_err(|_| unavailable())?,
                    &format!("kaban-file:{}:{}", s(row, "task_id"), s(row, "entity_id")),
                    1,
                )?;
                details.push(
                    file["name"]
                        .as_str()
                        .filter(|n| !n.is_empty())
                        .unwrap_or("Вложение задачи")
                        .into(),
                );
            }
            "location" => {
                action = if row["action"] == "MOVE" {
                    "Задача перемещена в другое хранилище"
                } else {
                    "Задача добавлена в другое хранилище"
                }
            }
            _ if row["action"] == "INSERT" => action = "Создана задача",
            _ if row["action"] == "DELETE" => action = "Удалена задача",
            _ if !a.is_null() && !b.is_null() => {
                if a["archived"] != b["archived"] {
                    action = if b["archived"] == true {
                        "Задача закрыта"
                    } else {
                        "Задача восстановлена"
                    };
                }
                let stage = |key: &str, data: &Value| {
                    row["notification_meta"][key]
                        .as_str()
                        .or_else(|| {
                            vd::values(row, "stages")
                                .iter()
                                .find(|s| s["id"] == data["stage_id"])
                                .map(|s| crate::project_closing::s(s, "name"))
                        })
                        .unwrap_or("")
                };
                let (before, after) = (stage("stageBefore", a), stage("stageAfter", b));
                if !before.is_empty() && !after.is_empty() && before != after {
                    action = "Изменена стадия";
                    details.push(format!("Стадия: {before} → {after}"));
                }
                if a["category_ids"] != b["category_ids"] {
                    details.push("Изменена категория задачи".into());
                }
                for (key, title, empty) in [
                    ("participant_ids", "Ответственные", "не назначены"),
                    ("closer_ids", "Могут завершать", "только создатель"),
                ] {
                    if a[key] != b[key] {
                        let names = |v: &Value| {
                            let n = vd::values(v, key)
                                .iter()
                                .map(name)
                                .collect::<Vec<_>>()
                                .join(", ");
                            if n.is_empty() { empty.to_owned() } else { n }
                        };
                        details.push(format!("{title}: {} → {}", names(a), names(b)));
                    }
                }
                if let (Some(p), Some(n)) = (&previous, &next) {
                    if p["title"] != n["title"] {
                        details.push(format!(
                            "Название: «{}» → «{}»",
                            s(p, "title"),
                            s(n, "title")
                        ));
                    }
                    if p["dueOn"] != n["dueOn"] {
                        let due = |v: &Value| {
                            if s(v, "dueOn").is_empty() {
                                "без срока".into()
                            } else {
                                label(s(v, "dueOn"))
                            }
                        };
                        details.push(format!("Срок: {} → {}", due(p), due(n)));
                    }
                    let changes = kaban::activity(Some(p), n, s(row, "task_id"));
                    if changes["content"] == true && p["title"] == n["title"] {
                        details.push("Изменены поля и материалы задачи".into());
                    }
                    if changes["checklist"] == true {
                        details.push("Изменён to-do список".into());
                    }
                    if details.is_empty() && a["archived"] == b["archived"] {
                        continue;
                    }
                }
            }
            _ => {}
        }
        let task = next
            .as_ref()
            .or(previous.as_ref())
            .map(|v| s(v, "title"))
            .filter(|v| !v.is_empty())
            .unwrap_or("Задача");
        let actor = name(&row["actor_id"]);
        let creator = name(
            snapshot
                .get("creator_id")
                .or(b.get("creator_id"))
                .or(a.get("creator_id"))
                .unwrap_or(&Value::Null),
        );
        let available = row["task_available"] == true;
        let vault = if available {
            &row["target_vault_id"]
        } else {
            &row["vault_id"]
        };
        items.push(json!({"id":record["id"],"kind":"kaban","title":format!("{action}: {task}"),"message":format!("{actor} · {}",row["vault_name"].as_str().filter(|s|!s.is_empty()).unwrap_or("Личное хранилище")),"details":details,"actorName":actor,"creatorName":creator,"taskTitle":task,"taskId":row["task_id"],"available":available,"createdAt":record["created_at"],"readAt":record["read_at"],"vaultId":vault.as_str().unwrap_or("personal"),"entryId":null,"fieldId":null}));
    }
    Ok(items)
}
