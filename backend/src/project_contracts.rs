use crate::{
    ApiResult, App, Error,
    auth::Account,
    contract_files, postgrest, project_documents as docs, project_estimates as est, projects,
    registry_contracts::{date, fields},
    vault_data as vd,
    vaults::{Body, payload, rev},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::get,
};
use icu_collator::Collator;
use icu_locale_core::locale;
use serde_json::{Value, json};
use std::collections::HashSet;
use uuid::Uuid;

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/projects/{id}/contracts", get(list).post(create))
        .route(
            "/api/projects/{id}/contracts/{contract}",
            axum::routing::put(update).delete(remove),
        )
}
fn error(failure: postgrest::Failure) -> Error {
    let message = &failure.message;
    if failure.code == "23503" {
        return Error(
            StatusCode::CONFLICT,
            "У договора есть прикреплённые файлы или документы исполнения и закрытия. Сначала удалите файлы и сбросьте соответствующие комплекты документов.",
        );
    }
    if failure.code == "23505" {
        return Error(
            StatusCode::CONFLICT,
            "Договор на выручку или одна из позиций уже используются в другом договоре.",
        );
    }
    for (code, detail) in [
        (
            "CONTRACT_BOTH_OWN",
            "Договор между двумя нашими юридическими лицами запрещён. Сначала измените стороны или удалите договор.",
        ),
        ("CONTRACT_SAME_PARTY", "Стороны договора должны различаться"),
        (
            "CONTRACT_PARTY_NOT_LINKED",
            "Выберите стороны из компаний проекта",
        ),
        (
            "COMPANY_CONTRACT_IN_USE",
            "Компания используется в договоре. Сначала измените или удалите договор.",
        ),
    ] {
        if message.contains(code) {
            return Error(StatusCode::BAD_REQUEST, detail);
        }
    }
    projects::project_error(message)
}
fn reference(value: &mut Value) -> bool {
    value.is_null()
        || vd::object(
            value,
            &[
                ("origin", |v| vd::one_of(v, &["project", "standalone"])),
                ("id", vd::uuid),
            ],
            &[],
        )
}
pub(crate) fn validate(value: &mut Value) -> bool {
    vd::object(
        value,
        &[
            ("code", |v| vd::trimmed(v, 0, 30)),
            ("number", |v| vd::trimmed(v, 1, 100)),
            ("sellerId", vd::uuid),
            ("buyerId", vd::uuid),
            ("date", date),
            ("deadline", date),
            ("source", |v| vd::one_of(v, &["revenue", "expenses"])),
            ("itemIds", |v| vd::array(v, 0, 200, vd::uuid)),
        ],
        &[
            ("noDeadline", |v| v.is_boolean()),
            ("autoRenew", |v| v.is_boolean()),
            ("fields", fields),
            ("registryRef", reference),
        ],
    ) && !(value["noDeadline"] == true && (value["autoRenew"] == true || value["deadline"] != ""))
        && value["sellerId"] != value["buyerId"]
        && (value["date"] == ""
            || value["deadline"] == ""
            || value["date"].as_str() <= value["deadline"].as_str())
        && {
            let mut ids = HashSet::new();
            vd::values(value, "itemIds")
                .iter()
                .all(|id| ids.insert(id.as_str().unwrap_or("")))
        }
        && (value["source"] == "expenses" && !vd::values(value, "itemIds").is_empty()
            || value["source"] == "revenue" && vd::values(value, "itemIds").is_empty())
}
fn id(value: &str) -> ApiResult<&str> {
    if vd::uuid_text(value) {
        Ok(value)
    } else {
        Err(Error(StatusCode::BAD_REQUEST, "Некорректный договор"))
    }
}
pub(crate) fn decode(app: &App, project: &str, row: &Value) -> ApiResult<Value> {
    let failure = || Error::unavailable("Не удалось прочитать договор");
    let id = row["id"].as_str().ok_or_else(failure)?;
    let mut value = app.open(
        serde_json::from_value(row["encryptedData"].clone()).map_err(|_| failure())?,
        &format!("project-contract:{project}:{id}"),
        1,
    )?;
    if !validate(&mut value) {
        return Err(failure());
    }
    value["id"] = row["id"].clone();
    value["revision"] = row["revision"].clone();
    value["fileCount"] = row.get("fileCount").cloned().unwrap_or(json!(0));
    Ok(value)
}
pub(crate) async fn stored(app: &App, user: Uuid, project: &str) -> ApiResult<Value> {
    let rows = postgrest::rpc(
        app,
        "project_contract_list",
        json!({"p_actor":user,"p_project":project}),
    )
    .await
    .map_err(error)?;
    let mut contracts = Vec::new();
    for row in vd::values(&rows, "contracts") {
        let mut contract = decode(app, project, row)?;
        if let (Some(origin), Some(id)) = (
            contract["registryRef"]["origin"].as_str(),
            contract["registryRef"]["id"].as_str(),
        ) {
            match contract_files::registry_rows(app, user, origin, id, false).await {
                Ok(result) => {
                    contract["fileCount"] = json!(
                        contract["fileCount"].as_u64().unwrap_or(0) + result.files.len() as u64
                    )
                }
                Err(error)
                    if matches!(error.0, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) =>
                {
                    return Err(error);
                }
                _ => {}
            }
        }
        contracts.push(contract);
    }
    Ok(json!({"estimateRevision":rows["estimateRevision"],"contracts":contracts}))
}
pub(crate) fn figures(content: &Value, contract: &Value) -> Value {
    let parties = vd::values(content, "counterparties");
    let seller = parties
        .iter()
        .find(|party| party["id"] == contract["sellerId"]);
    let buyer = parties
        .iter()
        .find(|party| party["id"] == contract["buyerId"]);
    let seller_name = seller
        .and_then(|party| party["company"].as_str())
        .unwrap_or("");
    let buyer_name = buyer
        .and_then(|party| party["company"].as_str())
        .unwrap_or("");
    let failure = |issue| json!({"seller":seller_name,"buyer":buyer_name,"amount":null,"vatAmount":null,"netAmount":null,"issue":issue});
    let (Some(seller), Some(buyer)) = (seller, buyer) else {
        return failure("Выберите обе стороны из компаний проекта");
    };
    if seller["id"] == buyer["id"] {
        return failure("Стороны договора должны различаться");
    }
    if seller["isOwnLegalEntity"] == true && buyer["isOwnLegalEntity"] == true {
        return failure("Договор между двумя нашими юридическими лицами запрещён");
    }
    if contract["source"] == "revenue" {
        let figures = est::financials(content);
        if figures["revenue"].as_f64().unwrap_or_default() <= 0.0 {
            return failure("Сначала укажите положительную выручку в параметрах сметы");
        }
        return json!({"seller":seller_name,"buyer":buyer_name,"amount":figures["revenue"],"vatAmount":figures["outputVat"],"netAmount":figures["netRevenue"],"issue":""});
    }
    let ids = vd::values(contract, "itemIds");
    if ids.is_empty() {
        return failure("Выберите позиции поставщика из сметы");
    }
    let items = vd::values(content, "items");
    let amounts = est::amounts(items);
    let mut amount = 0.0;
    let mut vat = 0.0;
    for id in ids {
        let Some(index) = items.iter().position(|item| {
            item["id"] == *id
                && item["internalCost"] != true
                && item["counterpartyId"] == contract["sellerId"]
        }) else {
            return failure(
                "Позиции должны существовать в смете и относиться к продавцу / исполнителю этого договора",
            );
        };
        amount += amounts[index].total;
        vat += amounts[index].vat;
    }
    let amount = est::round(amount);
    let vat = est::round(vat);
    if amount <= 0.0 {
        return failure("Сумма выбранных позиций сметы должна быть больше нуля");
    }
    json!({"seller":seller_name,"buyer":buyer_name,"amount":amount,"vatAmount":vat,"netAmount":est::round(amount-vat),"issue":""})
}
pub(crate) async fn registry(
    app: &App,
    user: Uuid,
    project: &str,
) -> ApiResult<(Value, Vec<Value>)> {
    for _ in 0..3 {
        let estimate = est::load(app, user, project).await?;
        let stored = stored(app, user, project).await?;
        if estimate["revision"] != stored["estimateRevision"] {
            continue;
        }
        let mut result = vd::values(&stored, "contracts").to_vec();
        for row in &mut result {
            let figures = figures(&estimate, row);
            row.as_object_mut()
                .unwrap()
                .extend(figures.as_object().unwrap().clone());
        }
        let numeric = Collator::try_new(locale!("ru-u-kn-true").into(), Default::default())
            .map_err(|_| Error::unavailable("Не удалось загрузить договоры"))?;
        let normal = Collator::try_new(locale!("ru").into(), Default::default())
            .map_err(|_| Error::unavailable("Не удалось загрузить договоры"))?;
        result.sort_by(|a, b| {
            numeric
                .compare(
                    a["code"].as_str().unwrap_or(""),
                    b["code"].as_str().unwrap_or(""),
                )
                .then_with(|| {
                    normal.compare(
                        a["number"].as_str().unwrap_or(""),
                        b["number"].as_str().unwrap_or(""),
                    )
                })
        });
        return Ok((estimate, result));
    }
    Err(Error(
        StatusCode::CONFLICT,
        "Смета изменилась во время загрузки. Обновите реестр.",
    ))
}
async fn list(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let (estimate, contracts) = registry(&app, user.id, &project).await?;
    Ok(Json(
        json!({"contracts":contracts,"estimateRevision":estimate["revision"]}),
    ))
}
async fn save(
    app: &App,
    user: Uuid,
    project: &str,
    contract_id: &str,
    input: Value,
    mode: &str,
) -> ApiResult<Json<Value>> {
    docs::project_id(project)?;
    id(contract_id)?;
    let mut required: Vec<(&str, vd::Rule)> = vec![("estimateRevision", est::revision)];
    if mode != "create" {
        required.push(("revision", vd::revision));
    }
    if mode != "delete" {
        required.push(("contract", validate));
    }
    let input = vd::request(input, &required, &[])?;
    let revision = if mode == "create" {
        0
    } else {
        rev(&input["revision"])
    };
    let estimate = est::load(app, user, project).await?;
    let existing = stored(app, user, project).await?;
    if estimate["revision"].as_i64() != Some(rev(&input["estimateRevision"])) {
        return Err(Error(
            StatusCode::CONFLICT,
            "Смета изменилась. Обновите данные и повторите действие.",
        ));
    }
    let previous = vd::values(&existing, "contracts")
        .iter()
        .find(|row| row["id"] == contract_id);
    if revision > 0 && previous.is_none() {
        return Err(Error(StatusCode::NOT_FOUND, "Договор не найден"));
    }
    let mut contract = input["contract"].clone();
    if contract["registryRef"].is_object()
        && previous.is_none_or(|row| row["registryRef"] != contract["registryRef"])
    {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Подгрузка договоров из общего реестра в проект отключена.",
        ));
    }
    if mode != "delete"
        && let Some(previous) = previous
    {
        for key in ["noDeadline", "autoRenew", "fields", "registryRef"] {
            if contract.get(key).is_none() {
                if let Some(value) = previous.get(key) {
                    contract[key] = value.clone();
                } else if key == "fields" {
                    contract[key] = json!([]);
                }
            }
        }
    }
    if mode != "delete" {
        if let (Some(origin), Some(id)) = (
            contract["registryRef"]["origin"].as_str(),
            contract["registryRef"]["id"].as_str(),
        ) {
            if origin == "project" && id == contract_id {
                return Err(Error(
                    StatusCode::CONFLICT,
                    "Связь договоров образует цикл или слишком длинную цепочку.",
                ));
            }
            contract_files::registry_rows(app, user, origin, id, false).await?;
        }
        if figures(&estimate, &contract)["issue"] != "" {
            return Err(Error(
                StatusCode::BAD_REQUEST,
                "Проверьте стороны договора и позиции сметы",
            ));
        }
        for row in vd::values(&existing, "contracts")
            .iter()
            .filter(|row| row["id"] != contract_id)
        {
            if contract["source"] == "revenue" && row["source"] == "revenue"
                || contract["source"] == "expenses"
                    && row["source"] == "expenses"
                    && vd::values(row, "itemIds")
                        .iter()
                        .any(|id| vd::values(&contract, "itemIds").contains(id))
            {
                return Err(Error(
                    StatusCode::BAD_REQUEST,
                    "Договор или позиция уже используется в другом договоре",
                ));
            }
        }
    }
    let seller = vd::values(&estimate, "counterparties")
        .iter()
        .find(|party| party["id"] == contract["sellerId"])
        .map(|party| &party["catalogId"]);
    let buyer = vd::values(&estimate, "counterparties")
        .iter()
        .find(|party| party["id"] == contract["buyerId"])
        .map(|party| &party["catalogId"]);
    let encrypted = if mode == "delete" {
        None
    } else {
        Some(app.seal(
            &contract,
            &format!("project-contract:{project}:{contract_id}"),
            1,
        )?)
    };
    postgrest::rpc(app,"project_contract_mutate",json!({"p_actor":user,"p_project":project,"p_id":contract_id,"p_revision":revision,"p_estimate_revision":rev(&input["estimateRevision"]),"p_seller":seller,"p_buyer":buyer,"p_source":contract["source"],"p_items":vd::values(&contract,"itemIds"),"p_data":encrypted,"p_delete":mode=="delete"})).await.map_err(error)?;
    Ok(Json(
        json!({"ok":true,"id":contract_id,"revision":revision+1}),
    ))
}
async fn create(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    save(
        &app,
        user.id,
        &project,
        &Uuid::new_v4().to_string(),
        payload(body)?,
        "create",
    )
    .await
}
async fn update(
    State(app): State<App>,
    user: Account,
    Path((project, id)): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    save(&app, user.id, &project, &id, payload(body)?, "update").await
}
async fn remove(
    State(app): State<App>,
    user: Account,
    Path((project, id)): Path<(String, String)>,
    body: Body,
) -> ApiResult<Json<Value>> {
    save(&app, user.id, &project, &id, payload(body)?, "delete").await
}
