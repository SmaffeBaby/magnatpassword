use std::collections::{HashMap, HashSet};

use axum::{
    Json, Router,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::StatusCode,
    routing::get,
};
use chrono::{Datelike, FixedOffset, Utc};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    ApiResult, App, Error,
    auth::Account,
    kaban, team,
    vault_data::values,
    vaults::{Body, payload},
};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/kaban/boards/{id}/history", get(list).delete(clear))
        .route("/api/team/{id}/activity", get(activity))
}

#[derive(Deserialize)]
struct Cursor {
    before: Option<String>,
}

fn positive(value: &str) -> Option<i64> {
    (!value.starts_with('0') && value.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| value.parse::<i64>().ok())
        .flatten()
        .filter(|value| *value > 0)
}

async fn clear(
    State(app): State<App>,
    user: Account,
    Path(board): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let board = kaban::id(&board)?;
    let input = payload(body)?;
    let revision = input["revision"]
        .as_i64()
        .filter(|revision| (0..=i32::MAX.into()).contains(revision));
    let through = input["throughId"].as_str().and_then(positive);
    if input.as_object().is_none_or(|body| body.len() != 2)
        || revision.is_none()
        || through.is_none()
    {
        return Err(Error::invalid());
    }
    let removed = kaban::rpc(
        &app,
        user.id,
        "kaban_history_clear",
        json!({"p_board":board,"p_revision":revision,"p_through":through}),
    )
    .await?;
    Ok(Json(json!({"removed":removed})))
}

async fn list(
    State(app): State<App>,
    user: Account,
    Path(board): Path<String>,
    query: Result<Query<Cursor>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    let board = kaban::id(&board)?;
    let invalid = || Error(StatusCode::BAD_REQUEST, "Некорректная страница истории.");
    let Query(query) = query.map_err(|_| invalid())?;
    let before = query
        .before
        .as_deref()
        .map(|value| positive(value).ok_or_else(invalid))
        .transpose()?;
    let value = kaban::rpc(
        &app,
        user.id,
        "kaban_history",
        json!({"p_board":board,"p_before":before}),
    )
    .await?;
    let rows = value.as_array().ok_or_else(|| kaban::error(""))?;
    let ids: Vec<_> = rows
        .iter()
        .take(50)
        .filter_map(|row| row["actor_id"].as_str().map(str::to_owned))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let people = team::by_ids(&app, user.id, &ids).await?;
    let people: HashMap<_, _> = people
        .iter()
        .filter_map(|person| person["id"].as_str().map(|id| (id, person)))
        .collect();
    let events = rows
        .iter()
        .take(50)
        .map(|row| event(&app, row, people.get(text(&row["actor_id"], "")).copied()))
        .collect::<ApiResult<Vec<_>>>()?;
    let next = if rows.len() > 50 {
        events.last().and_then(|event| event["id"].as_str())
    } else {
        None
    };
    Ok(Json(json!({"events":events,"nextBefore":next})))
}

fn text<'a>(value: &'a Value, fallback: &'a str) -> &'a str {
    value
        .as_str()
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback)
}

fn state_label<'a>(action: &str, a: &Value, b: &Value, labels: [&'a str; 5]) -> &'a str {
    match action {
        "INSERT" => labels[0],
        "DELETE" => labels[1],
        _ if a["archived"] != b["archived"] && b["archived"] == true => labels[2],
        _ if a["archived"] != b["archived"] => labels[3],
        _ => labels[4],
    }
}

fn task_details(previous: &Value, next: &Value, a: &Value, b: &Value) -> Vec<String> {
    let mut details = Vec::new();
    if text(&previous["startOn"], "") != text(&next["startOn"], "") {
        details.push(format!(
            "Дата начала: {} → {}",
            text(&previous["startOn"], "не задана"),
            text(&next["startOn"], "не задана")
        ));
    }
    if previous["blocks"] != next["blocks"] {
        details.push("Изменены поля задачи".into());
        for (from, to, label) in [
            (next, previous, "Добавлено поле"),
            (previous, next, "Удалено поле"),
        ] {
            for block in values(from, "blocks") {
                if !values(to, "blocks")
                    .iter()
                    .any(|item| item["id"] == block["id"])
                {
                    details.push(format!("{label}: {}", text(&block["title"], "")));
                }
            }
        }
    }
    for (key, title) in [
        ("title", "Название"),
        ("description", "Описание"),
        ("dueOn", "Срок"),
        ("todos", "To-do список"),
    ] {
        if previous.get(key) != next.get(key) {
            details.push(if key == "dueOn" {
                format!(
                    "Срок: {} → {}",
                    text(&previous[key], "не задан"),
                    text(&next[key], "не задан")
                )
            } else {
                format!("Изменено: {title}")
            });
        }
    }
    for (key, label) in [
        (
            "closer_ids",
            "Изменены пользователи, которые могут завершать задачу",
        ),
        ("stage_id", "Перемещение в другую стадию"),
        ("category_ids", "Перемещение в другую категорию"),
        ("participant_ids", "Изменены ответственные"),
    ] {
        if a.get(key) != b.get(key) {
            details.push(label.into());
        }
    }
    let old = values(previous, "todos");
    let new = values(next, "todos");
    for item in new {
        let title = text(&item["text"], "");
        if let Some(before) = old.iter().find(|todo| todo["id"] == item["id"]) {
            if item["text"] != before["text"] {
                details.push(format!("Пункт: {} → {title}", text(&before["text"], "")));
            }
            if item["done"] != before["done"] {
                let action = if item["done"] == true {
                    "Выполнен пункт"
                } else {
                    "Возвращён в работу пункт"
                };
                details.push(format!("{action}: {title}"));
            }
        } else {
            details.push(format!("Добавлен пункт: {title}"));
        }
    }
    for item in old {
        if !new.iter().any(|todo| todo["id"] == item["id"]) {
            details.push(format!("Удалён пункт: {}", text(&item["text"], "")));
        }
    }
    details
}

fn event(app: &App, row: &Value, actor: Option<&Value>) -> ApiResult<Value> {
    let a = &row["before_data"];
    let b = &row["after_data"];
    let action = text(&row["action"], "");
    let present = |value: &Value| !value.is_null();
    let mut details = Vec::new();
    let label = match text(&row["entity"], "") {
        "task" => {
            let previous = present(a)
                .then(|| kaban::task_data(app, a))
                .transpose()?
                .unwrap_or_default();
            let next = present(b)
                .then(|| kaban::task_data(app, b))
                .transpose()?
                .unwrap_or_default();
            let label = state_label(
                action,
                a,
                b,
                [
                    "Создана задача",
                    "Удалена задача",
                    "Задача закрыта",
                    "Задача восстановлена",
                    "Изменена задача",
                ],
            );
            if present(a) && present(b) {
                details = task_details(&previous, &next, a, b);
            }
            format!(
                "{label}: {}",
                text(&next["title"], text(&previous["title"], "Задача"))
            )
        }
        "location" if action == "MOVE" => "Задача перемещена в другое хранилище".into(),
        "location" => "Задача добавлена в другое хранилище".into(),
        "category" => {
            let label = state_label(
                action,
                a,
                b,
                [
                    "Создана категория",
                    "Изменена категория",
                    "Категория закрыта",
                    "Категория восстановлена",
                    "Изменена категория",
                ],
            );
            if present(a) && present(b) {
                if a["name"] != b["name"] {
                    details.push(format!(
                        "{} → {}",
                        text(&a["name"], ""),
                        text(&b["name"], "")
                    ));
                }
                if a["parent_id"] != b["parent_id"] {
                    details.push("Изменена родительская категория".into());
                }
                if a["color"] != b["color"] {
                    details.push("Изменён цвет".into());
                }
            }
            format!("{label}: {}", text(&b["name"], text(&a["name"], "")))
        }
        "file" => {
            let data = &(if b.is_null() { a } else { b })["encrypted_data"];
            let task = text(&row["task_id"], "");
            let entity = text(&row["entity_id"], "");
            let file: Value = app.open(
                serde_json::from_value(data.clone()).map_err(|_| kaban::error(""))?,
                &format!("kaban-file:{task}:{entity}"),
                1,
            )?;
            let label = if action == "INSERT" {
                "Добавлен файл"
            } else {
                "Удалён файл"
            };
            format!("{label}: {}", text(&file["name"], ""))
        }
        _ => "Изменены стадии доски".into(),
    };
    let id = row["id"].as_i64().ok_or_else(|| kaban::error(""))?;
    let mut input = String::new();
    history_json(
        &json!([
            row["created_at"],
            row["actor_id"],
            row["entity"],
            row["entity_id"],
            row["action"],
            a,
            b
        ]),
        &mut input,
    );
    let change = format!("{:x}", Sha256::digest(input.as_bytes()));
    Ok(
        json!({"id":id.to_string(),"changeId":change,"createdAt":row["created_at"],"actor":actor,"label":label,"details":details}),
    )
}

// Match JSON.stringify on the JSONB snapshots returned by PostgREST.
fn history_json(value: &Value, out: &mut String) {
    match value {
        Value::Array(values) => {
            out.push('[');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                history_json(value, out);
            }
            out.push(']');
        }
        Value::Object(object) => {
            let index = |key: &str| {
                key.parse::<u32>()
                    .ok()
                    .filter(|i| *i < u32::MAX && i.to_string() == key)
                    .unwrap_or(u32::MAX)
            };
            let mut keys: Vec<_> = object.keys().collect();
            keys.sort_unstable_by_key(|key| (index(key), key.len(), *key));
            out.push('{');
            for (position, key) in keys.into_iter().enumerate() {
                if position > 0 {
                    out.push(',');
                }
                out.push_str(&json!(key).to_string());
                out.push(':');
                history_json(&object[key], out);
            }
            out.push('}');
        }
        Value::Number(number)
            if number.is_f64()
                && number
                    .as_f64()
                    .is_some_and(|n| n.fract() == 0.0 && n.abs() < 1e21) =>
        {
            let n = number.as_f64().unwrap_or_default();
            out.push_str(&format!("{:.0}", if n == 0.0 { 0.0 } else { n }));
        }
        _ => out.push_str(&value.to_string()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Activity {
    year: Option<i32>,
    vault: Option<String>,
}

async fn activity(
    State(app): State<App>,
    user: Account,
    Path(target): Path<String>,
    query: Result<Query<Activity>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    if !crate::vault_data::uuid_text(&target) {
        return Err(Error(StatusCode::BAD_REQUEST, "Некорректный участник."));
    }
    let invalid = || Error(StatusCode::BAD_REQUEST, "Некорректный год или хранилище.");
    let Query(query) = query.map_err(|_| invalid())?;
    let current = Utc::now()
        .with_timezone(&FixedOffset::east_opt(3 * 3600).unwrap())
        .year();
    let year = query.year.unwrap_or(current);
    let vault = query.vault.as_deref().unwrap_or("all");
    if !(1970..=current).contains(&year)
        || (!matches!(vault, "all" | "personal") && !crate::vault_data::uuid_text(vault))
    {
        return Err(invalid());
    }
    let profile: Vec<Value> =
        crate::read(app.request(Method::GET, "/rest/v1/team_profiles").query(&[
            ("select", "user_id".to_owned()),
            ("user_id", format!("eq.{target}")),
        ]))
        .await
        .map_err(|_| kaban::error(""))?;
    if profile.is_empty() {
        return Err(Error(StatusCode::NOT_FOUND, "Участник не найден."));
    }
    let mut previous_first = None;
    loop {
        let batch = kaban::rpc(
            &app,
            user.id,
            "kaban_activity_backlog",
            json!({
                "p_target":target,"p_year":year
            }),
        )
        .await?;
        let rows = batch.as_array().ok_or_else(|| kaban::error(""))?;
        let Some(first) = rows.first() else {
            break;
        };
        let cursor = first["id"].as_i64().ok_or_else(|| kaban::error(""))?;
        if previous_first == Some(cursor) {
            return Err(kaban::error(""));
        }
        previous_first = Some(cursor);
        let entries = rows
            .iter()
            .map(|row| {
                let changes = if row["entity"] == "task"
                    && !row["before_data"].is_null()
                    && !row["after_data"].is_null()
                {
                    let previous = kaban::task_data(&app, &row["before_data"])?;
                    let next = kaban::task_data(&app, &row["after_data"])?;
                    kaban::activity(Some(&previous), &next, text(&row["entity_id"], ""))
                } else {
                    json!({})
                };
                let id = row["id"].as_i64().ok_or_else(|| kaban::error(""))?;
                Ok(json!({"id":id.to_string(),"changes":changes}))
            })
            .collect::<ApiResult<Vec<_>>>()?;
        kaban::rpc(
            &app,
            user.id,
            "kaban_activity_cache",
            json!({"p_rows":entries}),
        )
        .await?;
    }
    kaban::rpc(
        &app,
        user.id,
        "kaban_activity",
        json!({
            "p_target":target,"p_year":year,"p_vault":vault
        }),
    )
    .await
    .map(Json)
}
