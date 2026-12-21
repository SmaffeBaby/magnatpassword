use crate::{
    ApiResult, App, Error,
    auth::Account,
    contract_files::registry_error,
    postgrest, project_companies, read, vault_data as vd,
    vaults::{Body, in_list, payload, rev},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::StatusCode,
    routing::get,
};
use chrono::{Datelike, Days, FixedOffset, NaiveDate, Utc};
use icu_collator::Collator;
use icu_locale_core::locale;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/contract-register", get(list).post(create))
        .route("/api/contract-register/calendar", get(calendar))
        .route(
            "/api/contract-register/{origin}/{id}",
            get(detail).put(update).delete(remove),
        )
}
fn id(value: &str) -> ApiResult<&str> {
    if vd::uuid_text(value) {
        Ok(value)
    } else {
        Err(Error(
            StatusCode::BAD_REQUEST,
            "Некорректный идентификатор.",
        ))
    }
}
fn standalone(origin: &str, remove: bool) -> ApiResult<()> {
    match origin {
        "standalone" => Ok(()),
        "project" => Err(Error(
            StatusCode::FORBIDDEN,
            if remove {
                "Договор проекта удаляется в разделе «Договора» соответствующего проекта."
            } else {
                "Проектный договор редактируется в своём проекте."
            },
        )),
        _ => Err(Error(
            StatusCode::BAD_REQUEST,
            "Некорректный источник договора.",
        )),
    }
}
pub(crate) fn date(value: &mut Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.is_empty()
            || s.len() == 10
                && NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok_and(|d| d.to_string() == s)
    })
}
fn amount(value: &Value) -> bool {
    value.as_f64().is_some_and(|n| {
        (0.0..=1e12).contains(&n) && (n * 100.0 - (n * 100.0).round()).abs() < 0.0001
    })
}
fn nullable_amount(value: &mut Value) -> bool {
    value.is_null() || amount(value)
}
pub(crate) fn numeric(value: &str) -> Option<f64> {
    let s = value.trim();
    if s.is_empty() {
        return Some(0.0);
    }
    let lower = s.to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16), ("0b", 2), ("0o", 8)] {
        if let Some(value) = lower.strip_prefix(prefix) {
            return u64::from_str_radix(value, radix).ok().map(|n| n as f64);
        }
    }
    s.parse::<f64>().ok().filter(|n| n.is_finite())
}
pub(crate) fn fields(value: &mut Value) -> bool {
    vd::array(value, 0, 50, |field| {
        if !vd::object(
            field,
            &[
                ("id", vd::uuid),
                ("label", |v| vd::trimmed(v, 1, 120)),
                ("type", |v| {
                    vd::one_of(
                        v,
                        &[
                            "text",
                            "multiline",
                            "date",
                            "money",
                            "url",
                            "number",
                            "checkbox",
                        ],
                    )
                }),
                ("value", |v| vd::text(v, 0, 10000)),
            ],
            &[],
        ) {
            return false;
        }
        let s = field["value"].as_str().unwrap_or("");
        s.is_empty()
            || match field["type"].as_str().unwrap_or("") {
                "date" => date(&mut json!(s)),
                "money" => numeric(s).is_some_and(|n| amount(&json!(n))),
                "number" => numeric(s).is_some(),
                "url" => {
                    let url = if s.contains("://") {
                        s.to_owned()
                    } else {
                        format!("https://{s}")
                    };
                    reqwest::Url::parse(&url).is_ok_and(|url| {
                        matches!(url.scheme(), "http" | "https") && url.host().is_some()
                    })
                }
                "checkbox" => matches!(s, "true" | "false"),
                _ => true,
            }
    }) && crate::project_documents::unique(value, "id")
}
fn valid_data(value: &mut Value, updating: bool) -> bool {
    let mut required: Vec<(&str, vd::Rule)> = vec![
        ("number", |v| vd::trimmed(v, 1, 100)),
        ("seller", |v| vd::trimmed(v, 1, 300)),
        ("buyer", |v| vd::trimmed(v, 1, 300)),
        ("date", date),
        ("deadline", date),
        ("amount", nullable_amount),
        ("vatAmount", nullable_amount),
    ];
    if updating {
        required.push(("revision", vd::revision));
    }
    if !vd::object(
        value,
        &required,
        &[
            ("noDeadline", |v| v.is_boolean()),
            ("autoRenew", |v| v.is_boolean()),
            ("sellerCatalogId", vd::uuid),
            ("buyerCatalogId", vd::uuid),
            ("fields", fields),
            ("code", |v| vd::trimmed(v, 0, 30)),
            ("notes", |v| vd::text(v, 0, 10000)),
        ],
    ) {
        return false;
    }
    for (key, default) in [
        ("fields", json!([])),
        ("code", json!("")),
        ("notes", json!("")),
    ] {
        value.as_object_mut().unwrap().entry(key).or_insert(default);
    }
    valid_deadline(value)
}
fn valid_deadline(value: &Value) -> bool {
    !(value["noDeadline"] == true && (value["autoRenew"] == true || value["deadline"] != ""))
        && (value["date"] == ""
            || value["deadline"] == ""
            || value["date"].as_str() <= value["deadline"].as_str())
        && (value["vatAmount"].is_null()
            || value["amount"].is_number()
                && value["vatAmount"].as_f64() <= value["amount"].as_f64())
}
async fn save(
    app: &App,
    actor: Uuid,
    id: &str,
    mut value: Value,
    updating: bool,
) -> ApiResult<Json<Value>> {
    if !valid_data(&mut value, updating) {
        return Err(Error::invalid());
    }
    let revision = if updating { rev(&value["revision"]) } else { 0 };
    value.as_object_mut().unwrap().remove("revision");
    if updating && (value.get("noDeadline").is_none() || value.get("autoRenew").is_none()) {
        let rows: Vec<Value> = read(
            app.request(Method::GET, "/rest/v1/registry_contracts")
                .query(&[
                    ("select", "encrypted_data,owner_id".into()),
                    ("id", format!("eq.{id}")),
                ]),
        )
        .await
        .map_err(|_| Error::unavailable("Не удалось загрузить или сохранить реестр договоров."))?;
        if let Some(row) = rows
            .first()
            .filter(|row| row["owner_id"] == actor.to_string())
        {
            let mut previous: Value = app.open(
                serde_json::from_value(row["encrypted_data"].clone())
                    .map_err(|_| Error::invalid())?,
                &format!("registry-contract:{id}"),
                1,
            )?;
            if !valid_data(&mut previous, false) {
                return Err(Error::unavailable(
                    "Не удалось прочитать записи реестра. Повторите загрузку.",
                ));
            }
            for key in ["noDeadline", "autoRenew"] {
                if value.get(key).is_none()
                    && let Some(old) = previous.get(key)
                {
                    value[key] = old.clone();
                }
            }
        }
        if !valid_deadline(&value) {
            return Err(Error::invalid());
        }
    }
    if value["sellerCatalogId"].is_string() || value["buyerCatalogId"].is_string() {
        let catalog = project_companies::load(app, actor, None).await?;
        for (key, role) in [("sellerCatalogId", "seller"), ("buyerCatalogId", "buyer")] {
            if let Some(id) = value[key].as_str() {
                let company = catalog.iter().find(|row| row["id"] == id).ok_or(Error(
                    StatusCode::BAD_REQUEST,
                    "Выбранная компания больше недоступна. Выберите другую компанию из общей базы.",
                ))?;
                value[role] = company["company"].clone();
            }
        }
    }
    let encrypted = app.seal(&value, &format!("registry-contract:{id}"), 1)?;
    let revision = postgrest::rpc(
        app,
        "registry_contract_write",
        json!({"p_actor":actor,"p_id":id,"p_revision":revision,"p_data":encrypted}),
    )
    .await
    .map_err(registry_error)?;
    Ok(Json(json!({"id":id,"revision":revision})))
}
async fn create(State(app): State<App>, user: Account, body: Body) -> ApiResult<Json<Value>> {
    save(
        &app,
        user.id,
        &Uuid::new_v4().to_string(),
        payload(body)?,
        false,
    )
    .await
}
async fn update(
    State(app): State<App>,
    user: Account,
    Path((origin, value)): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    standalone(&origin, false)?;
    save(&app, user.id, id(&value)?, payload(body)?, true).await
}
async fn clean(app: &App) -> bool {
    let Ok(rows) = read::<Vec<Value>>(
        app.request(Method::GET, "/rest/v1/registry_file_cleanup")
            .query(&[("select", "id,contract_id"), ("limit", "100")]),
    )
    .await
    else {
        return false;
    };
    if rows.is_empty() {
        return true;
    }
    let paths: Vec<_> = rows
        .iter()
        .map(|row| {
            format!(
                "{}/{}",
                row["contract_id"].as_str().unwrap_or(""),
                row["id"].as_str().unwrap_or("")
            )
        })
        .collect();
    if app
        .request(Method::DELETE, "/storage/v1/object/contract-register")
        .json(&json!({"prefixes":paths}))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .is_err()
    {
        return false;
    }
    app.request(Method::DELETE, "/rest/v1/registry_file_cleanup")
        .query(&[(
            "id",
            in_list(rows.iter().filter_map(|row| row["id"].as_str())),
        )])
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .is_ok()
}
async fn remove(
    State(app): State<App>,
    user: Account,
    Path((origin, value)): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    standalone(&origin, true)?;
    let id = id(&value)?;
    let input = vd::request(payload(body)?, &[("revision", vd::revision)], &[])?;
    let rows = postgrest::rpc(&app, "contract_register_load", json!({"p_actor":user.id}))
        .await
        .map_err(registry_error)?;
    let contract = vd::values(&rows, "standalone")
        .iter()
        .find(|row| row["id"] == id)
        .ok_or(Error(StatusCode::NOT_FOUND, "Договор не найден."))?;
    if contract["owner_id"] != user.id.to_string() {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Удалить договор может только его автор.",
        ));
    }
    for project in vd::values(&rows, "projects") {
        for row in vd::values(project, "contracts") {
            let failure =
                || Error::unavailable("Не удалось прочитать записи реестра. Повторите загрузку.");
            let data: Value = app.open(
                serde_json::from_value(row["encryptedData"].clone()).map_err(|_| failure())?,
                &format!(
                    "project-contract:{}:{}",
                    project["id"].as_str().ok_or_else(failure)?,
                    row["id"].as_str().ok_or_else(failure)?
                ),
                1,
            )?;
            if data["registryRef"]["origin"] == "standalone" && data["registryRef"]["id"] == id {
                return Err(Error(
                    StatusCode::CONFLICT,
                    "Договор связан с проектом. Сначала уберите связь в договоре проекта.",
                ));
            }
        }
    }
    postgrest::rpc(
        &app,
        "registry_contract_delete",
        json!({"p_actor":user.id,"p_id":id,"p_revision":rev(&input["revision"])}),
    )
    .await
    .map_err(registry_error)?;
    Ok(Json(json!({"ok":true,"cleanupPending":!clean(&app).await})))
}

pub(crate) async fn rows(app: &App, actor: Uuid) -> ApiResult<Vec<Value>> {
    let data = postgrest::rpc(app, "contract_register_load", json!({"p_actor":actor}))
        .await
        .map_err(registry_error)?;
    let failure = || Error::unavailable("Не удалось прочитать записи реестра. Повторите загрузку.");
    let mut result = Vec::new();
    for project in vd::values(&data, "projects") {
        let id = project["id"].as_str().ok_or_else(failure)?;
        let mut estimate = crate::project_estimates::decode(app, id, &project["estimate"])?;
        if project["migrated"] == true {
            estimate["counterparties"] = json!(crate::project_estimates::company_records(
                app,
                &project["companies"]
            )?);
        }
        for row in vd::values(project, "contracts") {
            let contract = crate::project_contracts::decode(app, id, row)?;
            let figures = crate::project_contracts::figures(&estimate, &contract);
            let mut item = json!({"id":row["id"],"origin":"project","projectId":id,"projectName":project["name"],"source":contract["source"],"revision":row["revision"],"canEdit":false,"canOpenProject":project["canOpen"],
                "fileCount":row["fileCount"],"issue":figures["issue"],"updatedAt":"","code":contract["code"],"number":contract["number"],"seller":figures["seller"],"buyer":figures["buyer"],"date":contract["date"],"deadline":contract["deadline"],"amount":figures["amount"],"vatAmount":figures["vatAmount"],"notes":"","fields":vd::values(&contract,"fields")});
            for key in ["noDeadline", "autoRenew", "registryRef"] {
                if let Some(value) = contract.get(key) {
                    item[key] = value.clone();
                }
            }
            for (key, party) in [
                ("sellerCatalogId", "sellerId"),
                ("buyerCatalogId", "buyerId"),
            ] {
                if let Some(value) = vd::values(&estimate, "counterparties")
                    .iter()
                    .find(|row| row["id"] == contract[party])
                    .and_then(|row| row.get("catalogId"))
                {
                    item[key] = value.clone();
                }
            }
            result.push(item);
        }
    }
    for row in vd::values(&data, "standalone") {
        let id = row["id"].as_str().ok_or_else(failure)?;
        let mut value = app.open(
            serde_json::from_value(row["encrypted_data"].clone()).map_err(|_| failure())?,
            &format!("registry-contract:{id}"),
            1,
        )?;
        if !valid_data(&mut value, false) {
            return Err(failure());
        }
        value.as_object_mut().unwrap().extend(json!({"id":id,"origin":"standalone","projectId":null,"projectName":"","source":"manual","revision":row["revision"],"canEdit":row["owner_id"]==actor.to_string(),"canOpenProject":false,"fileCount":row["fileCount"].as_u64().unwrap_or(0),"issue":"","updatedAt":row["updated_at"]}).as_object().unwrap().clone());
        result.push(value);
    }
    let counts = {
        let lookup: HashMap<_, _> = result
            .iter()
            .filter_map(|row| Some(((row["origin"].as_str()?, row["id"].as_str()?), row)))
            .collect();
        result
            .iter()
            .map(|row| {
                let mut current = Some(row);
                let mut seen = HashSet::new();
                let mut count = 0u64;
                while let Some(row) = current {
                    let key = (
                        row["origin"].as_str().unwrap_or(""),
                        row["id"].as_str().unwrap_or(""),
                    );
                    if !seen.insert(key) {
                        break;
                    }
                    count = count.saturating_add(row["fileCount"].as_u64().unwrap_or(0));
                    current = lookup
                        .get(&(
                            row["registryRef"]["origin"].as_str().unwrap_or(""),
                            row["registryRef"]["id"].as_str().unwrap_or(""),
                        ))
                        .copied();
                }
                count
            })
            .collect::<Vec<_>>()
    };
    for (row, count) in result.iter_mut().zip(counts) {
        row["fileCount"] = json!(count);
    }
    Ok(result)
}
fn all() -> String {
    "all".into()
}
fn default_sort() -> String {
    "date-desc".into()
}
fn size() -> usize {
    25
}
fn page() -> usize {
    1
}
#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Filters {
    legal_entity_id: String,
    counterparty_id: String,
    q: String,
    origin: String,
    project_id: String,
    source: String,
    status: String,
    from: String,
    until: String,
    files: String,
    sort: String,
    page_size: usize,
    page: usize,
}
impl Default for Filters {
    fn default() -> Self {
        Self {
            legal_entity_id: all(),
            counterparty_id: all(),
            q: String::new(),
            origin: all(),
            project_id: all(),
            source: all(),
            status: all(),
            from: String::new(),
            until: String::new(),
            files: all(),
            sort: default_sort(),
            page_size: size(),
            page: page(),
        }
    }
}
impl Filters {
    fn valid(&self) -> bool {
        [
            &self.legal_entity_id,
            &self.counterparty_id,
            &self.project_id,
        ]
        .iter()
        .all(|id| **id == "all" || vd::uuid_text(id))
            && self.q.trim().encode_utf16().count() <= 300
            && matches!(self.origin.as_str(), "all" | "project" | "standalone")
            && matches!(
                self.source.as_str(),
                "all" | "revenue" | "expenses" | "manual"
            )
            && matches!(
                self.status.as_str(),
                "all" | "overdue" | "upcoming" | "no-deadline" | "auto-renew"
            )
            && date(&mut json!(self.from))
            && date(&mut json!(self.until))
            && (self.from.is_empty() || self.until.is_empty() || self.from <= self.until)
            && matches!(self.files.as_str(), "all" | "yes" | "no")
            && matches!(
                self.sort.as_str(),
                "date-desc"
                    | "date-asc"
                    | "deadline"
                    | "amount-desc"
                    | "number"
                    | "number-asc"
                    | "number-desc"
                    | "project-asc"
                    | "project-desc"
                    | "seller-asc"
                    | "seller-desc"
                    | "buyer-asc"
                    | "buyer-desc"
                    | "deadline-asc"
                    | "deadline-desc"
                    | "amount-asc"
                    | "vat-asc"
                    | "vat-desc"
                    | "files-asc"
                    | "files-desc"
            )
            && matches!(self.page_size, 10 | 25 | 50 | 100)
            && (1..=100000).contains(&self.page)
    }
}
fn normalize_name(value: &str) -> String {
    value.trim().to_lowercase().replace('ё', "е")
}
fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or("")
}
async fn populate_company_ids(
    app: &App,
    actor: Uuid,
    rows: &mut [Value],
    filters: &Filters,
) -> ApiResult<()> {
    if filters.legal_entity_id == "all" && filters.counterparty_id == "all" {
        return Ok(());
    }
    let catalog = project_companies::load(app, actor, None).await?;
    for row in rows {
        for (role, key) in [("seller", "sellerCatalogId"), ("buyer", "buyerCatalogId")] {
            if row[key].as_str().is_some_and(|s| !s.is_empty()) {
                continue;
            }
            let name = normalize_name(text(row, role));
            let mut matches = catalog
                .iter()
                .filter(|company| normalize_name(text(company, "company")) == name);
            if let Some(company) = matches.next()
                && matches.next().is_none()
            {
                row[key] = company["id"].clone();
            }
        }
    }
    Ok(())
}
fn today() -> String {
    Utc::now()
        .with_timezone(&FixedOffset::east_opt(3 * 3600).unwrap())
        .format("%Y-%m-%d")
        .to_string()
}
fn sort_value<'a>(row: &'a Value, key: &str) -> &'a Value {
    match key {
        "project" => &row["projectName"],
        "vat" => &row["vatAmount"],
        "files" => &row["fileCount"],
        "deadline" if row["noDeadline"] == true => &Value::Null,
        _ => &row[key],
    }
}
fn filtered(rows: &[Value], filters: &Filters) -> ApiResult<Vec<Value>> {
    let q = normalize_name(&filters.q);
    let words: Vec<_> = q.split_whitespace().collect();
    let today = today();
    let mut result: Vec<_> = rows
        .iter()
        .filter(|row| {
            let party = |id: &str| {
                id == "all" || row["sellerCatalogId"] == id || row["buyerCatalogId"] == id
            };
            let option = |value: &str, key: &str| value == "all" || row[key] == value;
            let deadline = text(row, "deadline");
            let date = text(row, "date");
            party(&filters.legal_entity_id)
                && party(&filters.counterparty_id)
                && option(&filters.origin, "origin")
                && option(&filters.project_id, "projectId")
                && option(&filters.source, "source")
                && (filters.from.is_empty() || !date.is_empty() && date >= filters.from.as_str())
                && (filters.until.is_empty() || !date.is_empty() && date <= filters.until.as_str())
                && (filters.files == "all"
                    || (filters.files == "yes") == row["fileCount"].as_u64().is_some_and(|n| n > 0))
                && match filters.status.as_str() {
                    "all" => true,
                    "auto-renew" => row["autoRenew"] == true,
                    "no-deadline" => row["noDeadline"] == true || deadline.is_empty(),
                    "overdue" => {
                        row["autoRenew"] != true
                            && !deadline.is_empty()
                            && deadline < today.as_str()
                    }
                    _ => !deadline.is_empty() && deadline >= today.as_str(),
                }
                && {
                    let haystack = ["number", "seller", "buyer", "projectName"]
                        .iter()
                        .map(|key| text(row, key))
                        .chain(
                            vd::values(row, "fields")
                                .iter()
                                .flat_map(|field| [text(field, "label"), text(field, "value")]),
                        )
                        .collect::<Vec<_>>()
                        .join(" ");
                    let haystack = normalize_name(&haystack);
                    words.iter().all(|word| haystack.contains(word))
                }
        })
        .cloned()
        .collect();
    let sort = match filters.sort.as_str() {
        "number" => "number-asc",
        "deadline" => "deadline-asc",
        sort => sort,
    };
    let (key, direction) = sort.rsplit_once('-').unwrap();
    let collator = Collator::try_new(locale!("ru-u-kn-true").into(), Default::default())
        .map_err(|_| Error::unavailable("Не удалось загрузить реестр"))?;
    result.sort_by(|a, b| {
        let (av, bv) = (sort_value(a, key), sort_value(b, key));
        let empty = |value: &Value| value.is_null() || *value == "";
        if empty(av) != empty(bv) {
            return empty(av).cmp(&empty(bv));
        }
        let compare = if let (Some(a), Some(b)) = (av.as_f64(), bv.as_f64()) {
            a.total_cmp(&b)
        } else {
            collator.compare(av.as_str().unwrap_or(""), bv.as_str().unwrap_or(""))
        };
        let compare = if direction == "desc" {
            compare.reverse()
        } else {
            compare
        };
        compare
            .then_with(|| collator.compare(text(a, "projectName"), text(b, "projectName")))
            .then_with(|| collator.compare(text(a, "id"), text(b, "id")))
    });
    Ok(result)
}
fn projects(rows: &[Value]) -> ApiResult<Vec<Value>> {
    let mut seen = HashSet::new();
    let mut projects: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            let id = row["projectId"].as_str()?;
            seen.insert(id)
                .then(|| json!({"id":id,"name":row["projectName"]}))
        })
        .collect();
    let collator = Collator::try_new(locale!("ru").into(), Default::default())
        .map_err(|_| Error::unavailable("Не удалось загрузить реестр"))?;
    projects.sort_by(|a, b| collator.compare(text(a, "name"), text(b, "name")));
    Ok(projects)
}
async fn list(
    State(app): State<App>,
    user: Account,
    query: Result<Query<Filters>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    let invalid = || {
        Error(
            StatusCode::BAD_REQUEST,
            "Проверьте фильтры, номер страницы и диапазон дат.",
        )
    };
    let Query(filters) = query.map_err(|_| invalid())?;
    if !filters.valid() {
        return Err(invalid());
    }
    let mut all = rows(&app, user.id).await?;
    clean(&app).await;
    populate_company_ids(&app, user.id, &mut all, &filters).await?;
    let result = filtered(&all, &filters)?;
    let pages = result.len().div_ceil(filters.page_size).max(1);
    let page = filters.page.min(pages);
    Ok(Json(
        json!({"contracts":result.iter().skip((page-1)*filters.page_size).take(filters.page_size).collect::<Vec<_>>(),"total":result.len(),"page":page,"pages":pages,"pageSize":filters.page_size,"projects":projects(&all)?}),
    ))
}
async fn detail(
    State(app): State<App>,
    user: Account,
    Path((origin, value)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let files =
        crate::contract_files::registry_rows(&app, user.id, &origin, id(&value)?, false).await?;
    let contract = rows(&app, user.id)
        .await?
        .into_iter()
        .find(|row| row["origin"] == origin && row["id"] == value)
        .ok_or(Error(StatusCode::NOT_FOUND, "Договор не найден."))?;
    Ok(Json(json!({"contract":contract,"files":files.files})))
}
#[derive(Deserialize)]
struct Calendar {
    month: String,
    #[serde(default = "all")]
    kind: String,
    #[serde(flatten)]
    filters: Filters,
}
async fn calendar(
    State(app): State<App>,
    user: Account,
    query: Result<Query<Calendar>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    let invalid = || {
        Error(
            StatusCode::BAD_REQUEST,
            "Проверьте месяц и фильтры календаря договоров.",
        )
    };
    let Query(query) = query.map_err(|_| invalid())?;
    let month = NaiveDate::parse_from_str(&format!("{}-01", query.month), "%Y-%m-%d")
        .map_err(|_| invalid())?;
    if query.month.len() != 7
        || !(1900..=9998).contains(&month.year())
        || !query.filters.valid()
        || !matches!(query.kind.as_str(), "all" | "date" | "deadline")
    {
        return Err(invalid());
    }
    let from = month
        .checked_sub_days(Days::new(month.weekday().num_days_from_monday().into()))
        .ok_or_else(invalid)?;
    let until = from.checked_add_days(Days::new(41)).ok_or_else(invalid)?;
    let mut all = rows(&app, user.id).await?;
    populate_company_ids(&app, user.id, &mut all, &query.filters).await?;
    let rows = filtered(&all, &query.filters)?;
    let mut without = 0;
    let selected: Vec<_> = rows
        .iter()
        .filter(|row| {
            let dates = [
                ("date", query.kind != "deadline"),
                (
                    "deadline",
                    query.kind != "date" && row["noDeadline"] != true,
                ),
            ]
            .into_iter()
            .filter(|(_, valid)| *valid)
            .filter_map(|(key, _)| NaiveDate::parse_from_str(text(row, key), "%Y-%m-%d").ok())
            .collect::<Vec<_>>();
            if dates.is_empty() {
                without += 1;
            }
            dates.iter().any(|date| (from..=until).contains(date))
        })
        .collect();
    Ok(Json(
        json!({"contracts":selected,"total":rows.len(),"withoutDates":without,"projects":projects(&all)?}),
    ))
}
