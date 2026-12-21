use axum::{
    Json, Router,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{ApiResult, App, Error, auth::Account, read, vault_data as vd};
const TABLE: &str = "/rest/v1/finance_reports";

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/finance-reports", get(list))
        .route("/api/finance-reports/{id}", get(download).delete(remove))
}

fn id(value: &str) -> ApiResult<&str> {
    if vd::uuid_text(value) {
        Ok(value)
    } else {
        Err(Error(StatusCode::BAD_REQUEST, "Некорректный отчёт"))
    }
}
fn decrypt(app: &App, user: Uuid, row: &Value, part: &str) -> ApiResult<Value> {
    let id = row["id"].as_str().ok_or_else(Error::invalid)?;
    let failure = || Error::unavailable("Не удалось загрузить отчёт");
    let encrypted =
        serde_json::from_value(row[format!("encrypted_{part}")].clone()).map_err(|_| failure())?;
    app.open(encrypted, &format!("finance-report:{user}:{id}:{part}"), 1)
}
#[derive(Deserialize)]
struct Pagination {
    page: Option<usize>,
}
async fn list(
    State(app): State<App>,
    user: Account,
    query: Result<Query<Pagination>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    let invalid = || {
        Error(
            StatusCode::BAD_REQUEST,
            "Некорректная страница истории отчётов",
        )
    };
    let Query(query) = query.map_err(|_| invalid())?;
    let page = query.page.unwrap_or(1);
    if !(1..=100000).contains(&page) {
        return Err(invalid());
    }
    let failure = || Error::unavailable("Не удалось загрузить историю отчётов");
    let offset = (page - 1) * 20;
    let response = app
        .request(Method::GET, TABLE)
        .header("Prefer", "count=exact")
        .query(&[
            ("select", "id,encrypted_summary".into()),
            ("user_id", format!("eq.{}", user.id)),
            ("order", "created_at.desc,id.desc".into()),
            ("offset", offset.to_string()),
            ("limit", "20".into()),
        ])
        .send()
        .await
        .map_err(|_| failure())?;
    // PostgREST uses 416 for an out-of-range offset. Preserve the empty
    // history page only when the exact total proves the offset is beyond it.
    let total = response
        .headers()
        .get(header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.rsplit_once('/'))
        .and_then(|(_, total)| total.parse::<usize>().ok());
    if response.status() == StatusCode::RANGE_NOT_SATISFIABLE
        && total.is_some_and(|total| offset >= total)
    {
        return Ok(Json(json!({"items":[],"total":total})));
    }
    let rows: Vec<Value> = response
        .error_for_status()
        .map_err(|_| failure())?
        .json()
        .await
        .map_err(|_| failure())?;
    let items = rows
        .iter()
        .map(|row| decrypt(&app, user.id, row, "summary"))
        .collect::<ApiResult<Vec<_>>>()?;
    Ok(Json(
        json!({"items":items,"total":total.unwrap_or_default()}),
    ))
}
async fn download(
    State(app): State<App>,
    user: Account,
    Path(value): Path<String>,
) -> ApiResult<Response> {
    let id = id(&value)?;
    let failure = || Error::unavailable("Не удалось загрузить отчёт");
    let rows: Vec<Value> = read(app.request(Method::GET, TABLE).query(&[
        ("select", "id,encrypted_summary,encrypted_pdf".to_owned()),
        ("user_id", format!("eq.{}", user.id)),
        ("id", format!("eq.{id}")),
    ]))
    .await
    .map_err(|_| failure())?;
    let row = rows
        .first()
        .ok_or(Error(StatusCode::NOT_FOUND, "Отчёт не найден"))?;
    let summary = decrypt(&app, user.id, row, "summary")?;
    let data = decrypt(&app, user.id, row, "pdf")?;
    let pdf = STANDARD
        .decode(data["pdf"].as_str().ok_or_else(failure)?)
        .map_err(|_| failure())?;
    let name = summary["filename"].as_str().ok_or_else(failure)?;
    let disposition = format!(
        "attachment; filename*=UTF-8''{}",
        percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC)
    );
    let length = pdf.len().to_string();
    Ok((
        [
            (header::CONTENT_TYPE, "application/pdf"),
            (header::CONTENT_DISPOSITION, &disposition),
            (header::CONTENT_LENGTH, &length),
        ],
        pdf,
    )
        .into_response())
}
async fn remove(
    State(app): State<App>,
    user: Account,
    Path(value): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = id(&value)?;
    let rows: Vec<Value> = read(
        app.request(Method::DELETE, TABLE)
            .header("Prefer", "return=representation")
            .query(&[
                ("select", "id".to_owned()),
                ("user_id", format!("eq.{}", user.id)),
                ("id", format!("eq.{id}")),
            ]),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось удалить отчёт"))?;
    if rows.is_empty() {
        return Err(Error(StatusCode::NOT_FOUND, "Отчёт не найден"));
    }
    Ok(Json(json!({"ok":true})))
}
