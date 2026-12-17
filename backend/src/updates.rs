use std::{collections::HashSet, time::Duration};

use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
};
use chrono::NaiveDate;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    ApiResult, App, Error,
    auth::{Account, Admin},
    read,
};

#[derive(Deserialize)]
struct Revision {
    revision: i32,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Updates {
    revision: i32,
    posts: Vec<Value>,
}

pub(crate) async fn list(State(app): State<App>, _user: Account) -> ApiResult<Json<Updates>> {
    let failure = || Error::unavailable("Не удалось загрузить историю обновлений.");
    let query = |select: &str| {
        app.request(Method::GET, "/rest/v1/assistant_updates")
            .query(&[("id", "eq.true"), ("select", select)])
            .header("Accept", "application/vnd.pgrst.object+json")
    };
    let row: Revision = read(query("revision")).await.map_err(|_| failure())?;
    let mut cache = app.redis.clone();
    let key = format!("magnat:v1:assistant-updates:{}", row.revision);
    let mut get = redis::cmd("GET");
    get.arg(key);
    let lookup = tokio::time::timeout(
        Duration::from_millis(500),
        get.query_async::<Option<Vec<u8>>>(&mut cache),
    )
    .await;
    if let Ok(Ok(Some(bytes))) = lookup
        && let Ok(saved) = serde_json::from_slice::<Updates>(&bytes)
        && saved.revision == row.revision
    {
        return Ok(Json(saved));
    }

    let data: Updates = read(query("revision,posts")).await.map_err(|_| failure())?;
    // The row may have changed between the two reads. Cache the revision actually returned.
    if let Ok(value) = serde_json::to_vec(&data) {
        let key = format!("magnat:v1:assistant-updates:{}", data.revision);
        let mut write = redis::cmd("SET");
        write.arg(key).arg(value).arg("EX").arg(60);
        let _ = tokio::time::timeout(
            Duration::from_millis(500),
            write.query_async::<()>(&mut cache),
        )
        .await;
    }
    Ok(Json(data))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    revision: i32,
    posts: Vec<Post>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Post {
    id: Uuid,
    title: String,
    body: String,
    date: String,
    kind: Kind,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Feature,
    Fix,
}

pub(crate) async fn save(
    State(app): State<App>,
    _admin: Admin,
    body: Result<Json<Change>, JsonRejection>,
) -> ApiResult<Json<Updates>> {
    let Json(mut change) = body.map_err(|_| Error::invalid())?;
    if change.revision <= 0 || change.posts.len() > 500 {
        return Err(Error::invalid());
    }
    let mut ids = HashSet::new();
    for post in &mut change.posts {
        post.title = post.title.trim().to_owned();
        post.body = post.body.trim().to_owned();
        if !(1..=200).contains(&post.title.encode_utf16().count())
            || !(1..=10_000).contains(&post.body.encode_utf16().count())
            || !NaiveDate::parse_from_str(&post.date, "%Y-%m-%d")
                .is_ok_and(|date| date.to_string() == post.date)
            || !ids.insert(post.id)
        {
            return Err(Error::invalid());
        }
    }
    let revision = change
        .revision
        .checked_add(1)
        .ok_or_else(|| Error::unavailable("Не удалось сохранить обновления."))?;
    let rows: Vec<Updates> = read(
        app.request(Method::PATCH, "/rest/v1/assistant_updates")
            .query(&[
                ("id", "eq.true".to_owned()),
                ("revision", format!("eq.{}", change.revision)),
                ("select", "revision,posts".into()),
            ])
            .header("Prefer", "return=representation")
            .json(&json!({ "posts": change.posts, "revision": revision })),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось сохранить обновления."))?;
    rows.into_iter().next().map(Json).ok_or(Error(
        StatusCode::CONFLICT,
        "История изменилась. Обновите список перед сохранением.",
    ))
}
