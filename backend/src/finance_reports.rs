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
        .route("/api/finance-reports", get(list).post(create))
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    title: String,
    from: String,
    to: String,
    vault_ids: Vec<String>,
    currency: String,
    search: String,
}
impl Request {
    fn validate(&mut self) -> ApiResult<()> {
        self.title = self.title.trim().into();
        self.search = self.search.trim().into();
        let date = |s: &str| {
            chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .ok()
                .filter(|d| d.to_string() == s && !s.starts_with("0000"))
        };
        if !vd::text(&json!(self.title), 1, 120)
            || !vd::text(&json!(self.search), 0, 300)
            || !(1..=100).contains(&self.vault_ids.len())
            || self
                .vault_ids
                .iter()
                .any(|id| id != "personal" && !vd::uuid_text(id))
            || !matches!(
                self.currency.as_str(),
                "all" | "RUB" | "USD" | "EUR" | "CNY"
            )
            || !date(&self.from)
                .zip(date(&self.to))
                .is_some_and(|(from, to)| (0..=3660).contains(&(to - from).num_days()))
        {
            return Err(Error::invalid());
        }
        Ok(())
    }
}
async fn create(
    State(app): State<App>,
    user: Account,
    body: Result<Json<Request>, axum::extract::rejection::JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(mut request) = body.map_err(|_| Error::invalid())?;
    request.validate()?;
    let mut redis = app.redis.clone();
    let key = format!("magnat:finance-report:lock:{}", user.id);
    let token = Uuid::new_v4().to_string();
    let locked: Option<String> = redis::cmd("SET")
        .arg(&key)
        .arg(&token)
        .arg("NX")
        .arg("EX")
        .arg(180)
        .query_async(&mut redis)
        .await
        .map_err(|_| Error::unavailable("Не удалось сформировать отчёт"))?;
    if locked.is_none() {
        return Err(Error(
            StatusCode::CONFLICT,
            "Отчёт уже формируется. Дождитесь завершения.",
        ));
    }
    let result = generate(&app, user.id, &request).await;
    let _:redis::RedisResult<i32>=redis::cmd("EVAL").arg("if redis.call('GET',KEYS[1]) == ARGV[1] then return redis.call('DEL',KEYS[1]) else return 0 end").arg(1).arg(&key).arg(token).query_async(&mut redis).await;
    result.map(Json)
}
async fn generate(app: &App, user: Uuid, request: &Request) -> ApiResult<Value> {
    use crate::project_closing::s;
    use std::collections::{HashMap, HashSet};
    let (sources, _) = crate::vault_sources::load(app, user, Some(&request.vault_ids)).await?;
    let mut payments: Vec<Value> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for source in &sources {
        for p in &source.payments {
            let card = s(p, "sharedCardId");
            let key = format!("{card}/{}", s(p, "id"));
            if !card.is_empty() {
                if let Some(&index) = seen.get(&key) {
                    payments[index]["vaultNames"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!(source.name));
                    continue;
                }
                seen.insert(key, payments.len());
            }
            let mut payment = p.clone();
            payment["vaultNames"] = json!([source.name]);
            payment["serviceKey"] = json!(if card.is_empty() {
                format!("{}/{}/{}", source.id, s(p, "entryId"), s(p, "fieldId"))
            } else {
                format!("shared:{card}")
            });
            payments.push(payment);
        }
    }
    let search = request.search.to_lowercase();
    let offset = chrono::FixedOffset::east_opt(3 * 3600).unwrap();
    payments.retain_mut(|p| {
        let paid = chrono::DateTime::parse_from_rfc3339(s(p, "paidAt"))
            .ok()
            .map(|d| d.with_timezone(&offset).format("%Y-%m-%d").to_string());
        let Some(paid) = paid else { return false };
        if (request.currency != "all" && p["currency"] != request.currency)
            || paid < request.from
            || paid > request.to
            || !format!(
                "{} {} {}",
                s(p, "service"),
                s(p, "label"),
                p["vaultNames"][0].as_str().unwrap_or("")
            )
            .to_lowercase()
            .contains(&search)
        {
            return false;
        }
        p["paidOn"] = json!(paid);
        p["amountCents"] = json!((p["amount"].as_f64().unwrap_or_default() * 100.0).round() as i64);
        true
    });
    if payments.len() > 20000 {
        return Err(Error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Слишком много оплат для одного PDF. Выберите меньший период или отдельное хранилище.",
        ));
    }
    payments.sort_by(|a, b| {
        s(a, "paidAt")
            .cmp(s(b, "paidAt"))
            .then_with(|| s(a, "service").cmp(s(b, "service")))
    });
    let totals:Vec<_>=["RUB","USD","EUR","CNY"].iter().filter_map(|&currency|{let found:Vec<_>=payments.iter().filter(|p|p["currency"]==currency).collect();if found.is_empty(){None}else{Some(json!({"currency":currency,"amount":found.iter().map(|p|p["amountCents"].as_i64().unwrap_or_default()).sum::<i64>() as f64/100.0}))}}).collect();
    let id = Uuid::new_v4().to_string();
    let created_at = crate::vaults::now();
    let services = payments
        .iter()
        .map(|p| s(p, "serviceKey"))
        .collect::<HashSet<_>>()
        .len();
    let summary = json!({"id":id,"title":request.title,"from":request.from,"to":request.to,"createdAt":created_at,"vaultNames":sources.iter().map(|s|&s.name).collect::<Vec<_>>(),"currency":request.currency,"search":request.search,"paymentCount":payments.len(),"serviceCount":services,"totals":totals,"filename":format!("finance-report_{}_{}_{}.pdf",request.from,request.to,&id[..8])});
    let payments: Vec<_> = payments
        .iter()
        .map(|p| {
            let mut row = json!({});
            for key in [
                "id",
                "serviceKey",
                "service",
                "label",
                "amount",
                "amountCents",
                "currency",
                "paidOn",
                "periodFrom",
                "periodUntil",
                "vaultNames",
            ] {
                row[key] = p[key].clone();
            }
            row
        })
        .collect();
    let pdf = crate::renderers::render(
        "finance-report.py",
        None,
        &json!({"summary":summary,"payments":payments}),
        20 * 1024 * 1024,
    )
    .await?;
    let encrypted_summary =
        app.seal(&summary, &format!("finance-report:{user}:{id}:summary"), 1)?;
    let encrypted_pdf = app.seal(
        &json!({"pdf":STANDARD.encode(pdf)}),
        &format!("finance-report:{user}:{id}:pdf"),
        1,
    )?;
    app.request(Method::POST,TABLE).json(&json!({"id":id,"user_id":user,"created_at":created_at,"encrypted_summary":encrypted_summary,"encrypted_pdf":encrypted_pdf})).send().await.and_then(reqwest::Response::error_for_status).map_err(|_|Error::unavailable("Не удалось сохранить отчёт. Повторите попытку."))?;
    Ok(summary)
}
