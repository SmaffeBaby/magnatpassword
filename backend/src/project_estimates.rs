use crate::{
    ApiResult, App, Error,
    auth::Account,
    postgrest, project_companies as companies, project_contracts as contracts,
    project_documents as docs, projects, read,
    registry_contracts::{date, numeric},
    vault_data as vd,
    vaults::{Body, in_list, payload, rev},
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::StatusCode,
    routing::get,
};
use icu_collator::Collator;
use icu_locale_core::locale;
use reqwest::Method;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route(
            "/api/projects/{id}/estimate",
            get(detail)
                .put(update)
                .layer(DefaultBodyLimit::max(12_582_912)),
        )
        .route(
            "/api/projects/{id}/companies",
            axum::routing::put(link).delete(unlink),
        )
        .route("/api/projects/summaries", get(summaries))
}
fn invalid() -> Error {
    Error(StatusCode::BAD_REQUEST, "Проверьте данные сметы")
}
fn failure() -> Error {
    Error::unavailable("Не удалось загрузить показатели проектов")
}
pub(crate) fn round(n: f64) -> f64 {
    ((n + f64::EPSILON) * 100.0 + 0.5).floor() / 100.0
}
fn number(value: &Value) -> f64 {
    value.as_f64().unwrap_or_default()
}
fn range(v: &Value, min: f64, max: f64) -> bool {
    v.as_f64().is_some_and(|n| (min..=max).contains(&n))
}
pub(crate) fn revision(v: &mut Value) -> bool {
    range(v, 0.0, i32::MAX as f64) && number(v).fract() == 0.0
}
fn currency(v: &mut Value) -> bool {
    *v == "RUB"
}
fn url(v: &mut Value) -> bool {
    vd::text(v, 0, 2000)
        && v.as_str().is_some_and(|s| {
            s.is_empty() || {
                let lower = s.to_ascii_lowercase();
                (lower.starts_with("https://") || lower.starts_with("http://"))
                    && reqwest::Url::parse(s).is_ok_and(|url| url.host().is_some())
            }
        })
}
fn field(v: &mut Value) -> bool {
    if !vd::object(
        v,
        &[
            ("id", vd::uuid),
            ("label", |v| vd::trimmed(v, 1, 80)),
            ("type", |v| {
                vd::one_of(v, &["text", "link", "money", "date", "number"])
            }),
            ("value", |v| vd::text(v, 0, 2000)),
            ("currency", currency),
        ],
        &[],
    ) {
        return false;
    }
    let s = v["value"].as_str().unwrap_or("");
    s.is_empty()
        || match v["type"].as_str().unwrap_or("") {
            "date" => date(&mut json!(s)),
            "link" => url(&mut json!(s)),
            "number" | "money" => numeric(s).is_some_and(|n| n.abs() <= 1e12),
            _ => true,
        }
}
fn array_fields(v: &mut Value) -> bool {
    vd::array(v, 0, 20, field)
}
fn key(field: &Value) -> String {
    format!(
        "custom:{}:{}",
        field["type"].as_str().unwrap_or(""),
        field["label"].as_str().unwrap_or("").trim().to_lowercase()
    )
}
fn item(v: &mut Value) -> bool {
    if !v.is_object() {
        return false;
    }
    let defaults = [
        ("unit", json!("шт.")),
        ("counterpartyId", json!("")),
        ("internalCost", json!(false)),
        ("vatRate", json!(0)),
        ("vatGroup", json!("")),
    ];
    for (key, value) in defaults {
        v.as_object_mut().unwrap().entry(key).or_insert(value);
    }
    vd::object(
        v,
        &[
            ("id", vd::uuid),
            ("kind", |v| vd::one_of(v, &["product", "service"])),
            ("name", |v| vd::trimmed(v, 1, 160)),
            ("image", |v| {
                vd::text(v, 0, 350000) && (*v == "" || vd::raster(v))
            }),
            ("link", url),
            ("quantity", |v| range(v, 0.0, 1e6) && number(v) > 0.0),
            ("price", |v| {
                range(v, 0.0, 1e9)
                    && (number(v) * 100.0 - (number(v) * 100.0).round()).abs() < 0.0001
            }),
            ("currency", currency),
            ("deadline", date),
            ("unit", |v| vd::trimmed(v, 0, 30)),
            ("counterpartyId", |v| *v == "" || vd::uuid(v)),
            ("internalCost", |v| v.is_boolean()),
            ("vatRate", |v| range(v, 0.0, 100.0)),
            ("vatGroup", |v| vd::trimmed(v, 0, 100)),
            ("fields", |v| {
                array_fields(v) && {
                    let mut keys = HashSet::new();
                    v.as_array()
                        .unwrap()
                        .iter()
                        .all(|field| keys.insert(key(field)))
                }
            }),
        ],
        &[],
    ) && number(&v["quantity"]) * number(&v["price"]) <= 1e12
}
pub(crate) fn line_total(v: &Value) -> f64 {
    round(number(&v["quantity"]) * number(&v["price"]))
}
fn items(v: &mut Value) -> bool {
    vd::array(v, 0, 200, item)
        && docs::unique(v, "id")
        && v.as_array().unwrap().iter().map(line_total).sum::<f64>() <= 1e13
}
fn parties(v: &mut Value) -> bool {
    vd::array(v, 0, 200, |v| companies::company_data(v, "stored")) && docs::unique(v, "id")
}
fn details(v: &mut Value) -> bool {
    let Some(fields) = v.as_object_mut() else {
        return false;
    };
    for (key, value) in [
        ("title", json!("")),
        ("code", json!("")),
        ("description", json!("")),
        ("batchQuantity", json!(0)),
        ("clientUnitPrice", json!(0)),
        ("finishDate", json!("")),
        ("revenueVatRate", json!(0)),
        ("notice", json!("")),
        ("notes", json!([])),
        ("counterpartyNote", json!("")),
        ("revenueMode", json!("formula")),
        ("revenueAmount", json!(0)),
        ("markupPercent", json!(0)),
    ] {
        fields.entry(key).or_insert(value);
    }
    if !vd::object(
        v,
        &[
            ("title", |v| vd::trimmed(v, 0, 160)),
            ("code", |v| vd::trimmed(v, 0, 80)),
            ("description", |v| vd::trimmed(v, 0, 500)),
            ("batchQuantity", |v| range(v, 0.0, 1e6)),
            ("clientUnitPrice", |v| range(v, 0.0, 1e12)),
            ("finishDate", date),
            ("revenueVatRate", |v| range(v, 0.0, 100.0)),
            ("notice", |v| vd::trimmed(v, 0, 1000)),
            ("notes", |v| {
                vd::array(v, 0, 10, |v| vd::trimmed(v, 0, 2000))
            }),
            ("counterpartyNote", |v| vd::trimmed(v, 0, 2000)),
            ("revenueMode", |v| {
                vd::one_of(v, &["formula", "manual", "markup"])
            }),
            ("revenueAmount", |v| range(v, 0.0, 1e12)),
            ("markupPercent", |v| range(v, 0.0, 10000.0)),
        ],
        &[
            ("fields", array_fields),
            ("revenueFactors", |v| vd::array(v, 0, 2, vd::uuid)),
        ],
    ) {
        return false;
    }
    if v.get("fields").is_none() {
        v["fields"] = if number(&v["batchQuantity"]) != 0.0 || number(&v["clientUnitPrice"]) != 0.0
        {
            json!([{"id":"10000000-0000-4000-8000-000000000001","label":"Тираж, компл.","type":"number","value":number(&v["batchQuantity"]).to_string(),"currency":"RUB"},{"id":"10000000-0000-4000-8000-000000000002","label":"Цена набора для клиента, ₽","type":"money","value":number(&v["clientUnitPrice"]).to_string(),"currency":"RUB"}])
        } else {
            json!([])
        };
    }
    if !docs::unique(&v["fields"], "id") {
        return false;
    }
    let numeric_field = |field: &Value| matches!(field["type"].as_str(), Some("number" | "money"));
    if v.get("revenueFactors").is_none() {
        v["revenueFactors"] = json!(
            vd::values(v, "fields")
                .iter()
                .filter(|v| numeric_field(v))
                .take(2)
                .map(|v| &v["id"])
                .collect::<Vec<_>>()
        );
    }
    v["revenueMode"] != "formula"
        || vd::values(v, "revenueFactors").iter().all(|id| {
            vd::values(v, "fields")
                .iter()
                .any(|field| field["id"] == *id && numeric_field(field))
        })
}
pub(crate) fn normalize(mut value: Value) -> ApiResult<Value> {
    if value.is_array() {
        value = json!({"items":value});
    }
    if value.is_null() {
        value = json!({});
    }
    let Some(data) = value.as_object_mut() else {
        return Err(invalid());
    };
    for (key, default) in [
        ("items", json!([])),
        ("counterparties", json!([])),
        ("details", json!({})),
    ] {
        data.entry(key).or_insert(default);
    }
    if !vd::object(
        &mut value,
        &[
            ("items", items),
            ("details", details),
            ("counterparties", parties),
        ],
        &[],
    ) {
        return Err(invalid());
    }
    if vd::values(&value, "items").iter().any(|item| {
        item["counterpartyId"] != ""
            && !vd::values(&value, "counterparties")
                .iter()
                .any(|party| party["id"] == item["counterpartyId"])
    }) {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Сначала уберите связи с контрагентом из позиций сметы.",
        ));
    }
    let revenue = revenue(
        &value["details"],
        vd::values(&value, "items").iter().map(line_total).sum(),
    );
    if !revenue.is_finite() || !(0.0..=1e13).contains(&revenue) {
        return Err(invalid());
    }
    Ok(value)
}
fn revenue(details: &Value, cost: f64) -> f64 {
    match details["revenueMode"].as_str() {
        Some("manual") => round(number(&details["revenueAmount"])),
        Some("markup") => round(cost * (1.0 + number(&details["markupPercent"]) / 100.0)),
        _ => {
            let ids = vd::values(details, "revenueFactors");
            if ids.is_empty() {
                return 0.0;
            }
            let mut product = 1.0;
            for id in ids {
                let Some(value) = vd::values(details, "fields")
                    .iter()
                    .find(|row| row["id"] == *id)
                    .and_then(|row| row["value"].as_str())
                    .filter(|s| !s.is_empty())
                    .and_then(numeric)
                else {
                    return 0.0;
                };
                product *= value;
            }
            round(product)
        }
    }
}
pub(crate) struct Amount {
    pub(crate) total: f64,
    pub(crate) vat: f64,
}
pub(crate) fn amounts(items: &[Value]) -> Vec<Amount> {
    let mut groups = HashMap::<String, Vec<usize>>::new();
    let mut result: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let total = line_total(item);
            let rate = number(&item["vatRate"]);
            if rate != 0.0 && item["vatGroup"].as_str().is_some_and(|s| !s.is_empty()) {
                groups
                    .entry(format!(
                        "{}:{}:{rate}",
                        item["counterpartyId"], item["vatGroup"]
                    ))
                    .or_default()
                    .push(index);
            }
            Amount {
                total,
                vat: round(total * rate / (100.0 + rate)),
            }
        })
        .collect();
    for indices in groups.values() {
        let last = *indices.last().unwrap();
        let rate = number(&items[last]["vatRate"]);
        let group_vat =
            round(indices.iter().map(|i| result[*i].total).sum::<f64>() * rate / (100.0 + rate));
        result[last].vat = round(
            group_vat
                - indices[..indices.len() - 1]
                    .iter()
                    .map(|i| result[*i].vat)
                    .sum::<f64>(),
        );
    }
    result
}
pub(crate) fn financials(content: &Value) -> Value {
    let rows = amounts(vd::values(content, "items"));
    let cost = round(rows.iter().map(|row| row.total).sum());
    let input_vat = round(rows.iter().map(|row| row.vat).sum());
    let net_cost = round(cost - input_vat);
    let revenue = revenue(&content["details"], cost);
    let rate = number(&content["details"]["revenueVatRate"]);
    let output_vat = round(revenue * rate / (100.0 + rate));
    let net_revenue = round(revenue - output_vat);
    let profit = round(net_revenue - net_cost);
    json!({"cost":cost,"inputVat":input_vat,"netCost":net_cost,"revenue":revenue,"outputVat":output_vat,"netRevenue":net_revenue,"difference":round(revenue-cost),"profit":profit,"profitability":if net_revenue!=0.0{Some(profit/net_revenue)}else{None}})
}
pub(crate) fn decode(app: &App, project: &str, encrypted: &Value) -> ApiResult<Value> {
    let value = if encrypted.is_null() {
        json!({})
    } else {
        app.open(
            serde_json::from_value(encrypted.clone()).map_err(|_| failure())?,
            &format!("project-estimate:{project}"),
            1,
        )?
    };
    normalize(value).map_err(|_| failure())
}
pub(crate) fn company_records(app: &App, rows: &Value) -> ApiResult<Vec<Value>> {
    let mut parties = rows
        .as_array()
        .ok_or_else(failure)?
        .iter()
        .map(|row| {
            let mut data = companies::decode(app, row)?;
            data["id"] = row["localId"].clone();
            data["catalogId"] = row["id"].clone();
            Ok(data)
        })
        .collect::<ApiResult<Vec<_>>>()?;
    let collator =
        Collator::try_new(locale!("ru").into(), Default::default()).map_err(|_| failure())?;
    parties.sort_by(|a, b| {
        collator.compare(
            a["company"].as_str().unwrap_or(""),
            b["company"].as_str().unwrap_or(""),
        )
    });
    Ok(parties)
}
async fn load_companies(
    app: &App,
    actor: Uuid,
    project: &str,
    legacy: &[Value],
) -> ApiResult<Vec<Value>> {
    let mut result = postgrest::rpc(
        app,
        "project_company_migrate",
        json!({"p_actor":actor,"p_project":project,"p_records":null}),
    )
    .await
    .map_err(companies::error)?;
    if result["migrated"] != true {
        let records=legacy.iter().map(|party|{
            let id=Uuid::new_v4().to_string();
            let mut data=party.clone();data["id"]=json!(id);
            Ok(json!({"id":id,"localId":party["id"],"identityHash":app.vault_hash(&companies::identity(party))?,"encryptedData":app.seal(&data,&format!("project-company:{id}"),1)?}))
        }).collect::<ApiResult<Vec<_>>>()?;
        result = postgrest::rpc(
            app,
            "project_company_migrate",
            json!({"p_actor":actor,"p_project":project,"p_records":records}),
        )
        .await
        .map_err(companies::error)?;
    }
    company_records(app, &result["records"])
}
pub(crate) async fn load(app: &App, actor: Uuid, project: &str) -> ApiResult<Value> {
    docs::project_id(project)?;
    let row = postgrest::rpc(
        app,
        "project_estimate",
        json!({"p_actor":actor,"p_id":project,"p_revision":null,"p_data":null}),
    )
    .await
    .map_err(|failure| projects::project_error(&failure.message))?;
    let mut content = decode(app, project, &row["encryptedData"])?;
    content["counterparties"] =
        json!(load_companies(app, actor, project, vd::values(&content, "counterparties")).await?);
    for key in ["revision", "updatedAt", "projectName"] {
        content[key] = row[key].clone();
    }
    Ok(content)
}
fn signature(rows: &Value) -> Value {
    let mut result = rows
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            json!([
                row["id"],
                row["catalogId"],
                row["company"],
                row["inn"],
                row["kpp"],
                row.get("ogrn").cloned().unwrap_or(json!("")),
                row["director"],
                row["address"],
                row["bankAccount"],
                row["isOwnLegalEntity"]
            ])
        })
        .collect::<Vec<_>>();
    result.sort_by(|a, b| a[0].as_str().cmp(&b[0].as_str()));
    json!(result)
}
fn without_name(mut v: Value) -> Json<Value> {
    v.as_object_mut().unwrap().remove("projectName");
    Json(v)
}
async fn detail(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(without_name(load(&app, user.id, &project).await?))
}
async fn update(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let patch = vd::request(
        payload(body)?,
        &[("revision", revision)],
        &[
            ("items", items),
            ("details", details),
            ("counterparties", parties),
        ],
    )?;
    if patch.to_string().encode_utf16().count() > 12_000_000 {
        return Err(Error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Смета слишком большая. Уменьшите изображения.",
        ));
    }
    let current = load(&app, user.id, &project).await?;
    if patch.get("counterparties").is_some()
        && signature(&patch["counterparties"]) != signature(&current["counterparties"])
    {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Выбирайте компании из общей базы. Реквизиты редактируются на странице «Проекты».",
        ));
    }
    let mut content = json!({"items":current["items"],"details":current["details"],"counterparties":current["counterparties"]});
    for key in ["items", "details", "counterparties"] {
        if let Some(value) = patch.get(key) {
            content[key] = value.clone();
        }
    }
    let mut content = normalize(content)?;
    let stored = contracts::stored(&app, user.id, &project).await?;
    for contract in vd::values(&stored, "contracts") {
        if contracts::figures(&content, contract)["issue"] != "" {
            return Err(Error(
                StatusCode::BAD_REQUEST,
                "Договор связан с позициями сметы. Сначала измените договор.",
            ));
        }
    }
    if content.to_string().encode_utf16().count() > 12_000_000 {
        return Err(Error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Смета слишком большая. Уменьшите изображения.",
        ));
    }
    let data = app.seal(&content, &format!("project-estimate:{project}"), 1)?;
    let result=postgrest::rpc(&app,"project_estimate",json!({"p_actor":user.id,"p_id":project,"p_revision":rev(&patch["revision"]),"p_data":data})).await.map_err(|failure|projects::project_error(&failure.message))?;
    for key in ["revision", "updatedAt"] {
        content[key] = result[key].clone();
    }
    Ok(Json(content))
}
async fn company_link(
    app: &App,
    user: Uuid,
    project: &str,
    body: Body,
    remove: bool,
) -> ApiResult<Json<Value>> {
    let input = vd::request(
        payload(body)?,
        &[("catalogId", vd::uuid), ("revision", revision)],
        &[],
    )?;
    let current = load(app, user, project).await?;
    let mut empty = Value::Null;
    if remove {
        let local: Vec<_> = vd::values(&current, "counterparties")
            .iter()
            .filter(|party| party["catalogId"] == input["catalogId"])
            .collect();
        if local.iter().any(|party| party["isOwnLegalEntity"] == true) {
            return Err(Error(
                StatusCode::BAD_REQUEST,
                "Наши юридические лица подключаются к проекту автоматически.",
            ));
        }
        if local.is_empty() {
            return Err(Error(
                StatusCode::NOT_FOUND,
                "Компания не выбрана в этом проекте.",
            ));
        }
        if vd::values(&current, "items").iter().any(|item| {
            local
                .iter()
                .any(|party| party["id"] == item["counterpartyId"])
        }) {
            return Err(Error(
                StatusCode::CONFLICT,
                "Компания используется в смете. Сначала измените привязки позиций.",
            ));
        }
    } else {
        empty = json!(app.seal(
            &json!({"items":[],"details":current["details"],"counterparties":[]}),
            &format!("project-estimate:{project}"),
            1
        )?);
    }
    postgrest::rpc(app,"project_company_link",json!({"p_actor":user,"p_project":project,"p_catalog":input["catalogId"],"p_revision":rev(&input["revision"]),"p_empty_data":empty,"p_remove":remove})).await.map_err(companies::error)?;
    load(app, user, project).await.map(Json)
}
async fn link(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    company_link(&app, user.id, &project, body, false).await
}
async fn unlink(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    company_link(&app, user.id, &project, body, true).await
}
async fn summaries(State(app): State<App>, user: Account) -> ApiResult<Json<Vec<Value>>> {
    let projects = postgrest::rpc(&app, "list_projects", json!({"p_actor":user.id}))
        .await
        .map_err(|_| Error::unavailable("Не удалось проверить доступ к проектам"))?;
    let ids: Vec<_> = projects
        .as_array()
        .into_iter()
        .flatten()
        .filter(|project| {
            if project["permission"] == "owner" {
                true
            } else {
                vd::one_of(
                    project["sectionPermissions"]
                        .get("economy")
                        .unwrap_or(&project["permission"]),
                    &["viewer", "editor"],
                )
            }
        })
        .filter_map(|project| project["id"].as_str())
        .collect();
    let mut result: HashMap<_, _> = ids
        .iter()
        .map(|id| {
            (
                *id,
                json!({"projectId":id,"status":"empty","updatedAt":null}),
            )
        })
        .collect();
    let mut pending = Vec::new();
    let mut redis = app.redis.clone();
    for batch in ids.chunks(100) {
        let rows: Vec<Value> = read(
            app.request(Method::GET, "/rest/v1/project_estimates")
                .query(&[
                    ("select", "project_id,revision,updated_at".into()),
                    ("project_id", in_list(batch)),
                ]),
        )
        .await
        .map_err(|_| failure())?;
        for row in rows {
            let id = row["project_id"].as_str().ok_or_else(failure)?;
            let key = format!(
                "magnat:v1:project-summary:{id}:{}:{}",
                row["revision"],
                row["updated_at"].as_str().unwrap_or("")
            );
            let cached = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                redis::cmd("GET")
                    .arg(&key)
                    .query_async::<Option<String>>(&mut redis),
            )
            .await;
            if let Ok(Ok(Some(value))) = cached
                && let Ok(value) = serde_json::from_str::<Value>(&value)
                && value["projectId"] == id
                && value["updatedAt"] == row["updated_at"]
            {
                if let Some(summary) = result.get_mut(id) {
                    *summary = value;
                }
                continue;
            }
            pending.push(id.to_owned());
        }
    }
    for batch in pending.chunks(5) {
        let rows: Vec<Value> = read(
            app.request(Method::GET, "/rest/v1/project_estimates")
                .query(&[
                    (
                        "select",
                        "project_id,revision,updated_at,encrypted_data".into(),
                    ),
                    ("project_id", in_list(batch)),
                ]),
        )
        .await
        .map_err(|_| failure())?;
        for row in rows {
            let id = row["project_id"].as_str().ok_or_else(failure)?;
            let summary = if let Ok(content) = decode(&app, id, &row["encrypted_data"]) {
                let figures = financials(&content);
                let details = &content["details"];
                let count = vd::values(&content, "items").len();
                let summary = json!({"projectId":id,"status":if count>0||number(&figures["revenue"])!=0.0{"ready"}else{"empty"},"updatedAt":row["updated_at"],"title":details["title"],"code":details["code"],"finishDate":details["finishDate"],"itemCount":count,"financials":{"cost":figures["cost"],"revenue":figures["revenue"],"profit":figures["profit"],"profitability":figures["profitability"]}});
                let key = format!(
                    "magnat:v1:project-summary:{id}:{}:{}",
                    row["revision"],
                    row["updated_at"].as_str().unwrap_or("")
                );
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(500),
                    redis::cmd("SET")
                        .arg(key)
                        .arg(summary.to_string())
                        .arg("EX")
                        .arg(300)
                        .query_async::<()>(&mut redis),
                )
                .await;
                summary
            } else {
                json!({"projectId":id,"status":"error","updatedAt":row["updated_at"]})
            };
            if let Some(value) = result.get_mut(id) {
                *value = summary;
            }
        }
    }
    Ok(Json(
        ids.into_iter().filter_map(|id| result.remove(id)).collect(),
    ))
}
