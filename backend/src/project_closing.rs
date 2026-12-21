use crate::{
    ApiResult, App, Error,
    auth::Account,
    document_templates, postgrest, project_estimates as est, project_execution, projects,
    registry_contracts::date,
    vault_data as vd,
    vaults::{Body, now, payload, rev},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::get,
};
use chrono::{FixedOffset, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub(crate) const CHECKS: [(&str, &str); 6] = [
    ("contractSigned", "Договор подписан"),
    ("appendicesSigned", "Приложения подписаны"),
    ("advancePaid", "Предоплата получена / перечислена"),
    ("fulfilled", "Товары / работы переданы и приняты"),
    ("actSigned", "Акт приёмки подписан"),
    ("updSigned", "УПД подписан"),
];
pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/projects/{id}/closing", get(detail).put(save))
        .route("/api/projects/{id}/progress", get(progress))
}
pub(crate) fn by_id<'a>(rows: &'a [Value], key: &str, id: &Value) -> Option<&'a Value> {
    rows.iter().find(|row| row[key] == *id)
}
pub(crate) fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}
fn empty_checks() -> Value {
    Value::Object(
        CHECKS
            .iter()
            .map(|(key, _)| (key.to_string(), json!(false)))
            .collect(),
    )
}
pub(crate) fn default_execution(id: &Value) -> Value {
    let doc = json!({"number":"","date":"","title":null,"body":null});
    json!({"contractId":id,"contract":doc,"appendices":[],"prepayment":{"enabled":false,"percent":50,"document":doc}})
}
pub(crate) fn execution_kit(execution: &Value, id: &Value) -> Value {
    by_id(vd::values(&execution["state"], "kits"), "contractId", id)
        .cloned()
        .unwrap_or_else(|| default_execution(id))
}
pub(crate) fn default_kit(contract: &Value) -> Value {
    let code = if s(contract, "code").is_empty() {
        s(contract, "number")
    } else {
        s(contract, "code")
    };
    let doc = |prefix| json!({"number":crate::project_documents::truncated(&format!("{prefix}{code}"),100),"date":contract["deadline"],"title":null,"body":null});
    json!({"contractId":contract["id"],"act":doc("АП-"),"upd":{"enabled":true,"document":doc("УПД-")},"deadlines":{},"confirmations":empty_checks()})
}
pub(crate) fn closing_kit(data: &Value, contract: &Value) -> Value {
    by_id(
        vd::values(&data["state"], "kits"),
        "contractId",
        &contract["id"],
    )
    .cloned()
    .unwrap_or_else(|| default_kit(contract))
}
pub(crate) fn required(execution: &Value, kit: &Value) -> Vec<&'static str> {
    let doc = execution_kit(execution, &kit["contractId"]);
    CHECKS
        .iter()
        .filter(|(key, _)| match *key {
            "appendicesSigned" => !vd::values(&doc, "appendices").is_empty(),
            "advancePaid" => doc["prepayment"]["enabled"] == true,
            "updSigned" => kit["upd"]["enabled"] == true,
            _ => true,
        })
        .map(|(key, _)| *key)
        .collect()
}
fn kit(value: &mut Value) -> bool {
    if value.get("deadlines").is_none() && value.is_object() {
        value["deadlines"] = json!({});
    }
    let deadline_fields: Vec<(&str, vd::Rule)> = CHECKS
        .iter()
        .map(|(key, _)| (*key, date as vd::Rule))
        .collect();
    let check_fields: Vec<(&str, vd::Rule)> = CHECKS
        .iter()
        .map(|(key, _)| (*key, boolean as vd::Rule))
        .collect();
    vd::object(
        value,
        &[
            ("contractId", vd::uuid),
            ("act", |v| project_execution::document(v, false)),
            ("upd", |v| {
                vd::object(
                    v,
                    &[
                        ("enabled", boolean),
                        ("document", |v| project_execution::document(v, false)),
                    ],
                    &[],
                )
            }),
            ("deadlines", |_| true),
            ("confirmations", |_| true),
        ],
        &[],
    ) && vd::object(&mut value["deadlines"], &[], &deadline_fields)
        && vd::object(&mut value["confirmations"], &check_fields, &[])
        && !s(&value["act"], "number").is_empty()
        && !s(&value["act"], "date").is_empty()
        && if value["upd"]["enabled"] == true {
            !s(&value["upd"]["document"], "number").is_empty()
                && !s(&value["upd"]["document"], "date").is_empty()
        } else {
            value["confirmations"]["updSigned"] != true
        }
}
fn boolean(v: &mut Value) -> bool {
    v.is_boolean()
}
fn state(v: &mut Value) -> bool {
    vd::object(
        v,
        &[
            ("templates", |v| {
                vd::object(
                    v,
                    &[
                        ("act", document_templates::template),
                        ("upd", document_templates::template),
                    ],
                    &[],
                )
            }),
            ("kits", |v| {
                vd::array(v, 0, 200, kit) && crate::project_documents::unique(v, "contractId")
            }),
        ],
        &[],
    )
}

// The previous application used JSON.stringify on Zod-parsed snapshots.
// Keep the field order from those schemas and the original JavaScript number spelling.
const CONTRACT: &[&str] = &[
    "noDeadline",
    "autoRenew",
    "fields",
    "registryRef",
    "code",
    "number",
    "sellerId",
    "buyerId",
    "date",
    "deadline",
    "source",
    "itemIds",
    "id",
    "revision",
    "fileCount",
    "seller",
    "buyer",
    "amount",
    "vatAmount",
    "netAmount",
    "issue",
];
const PARTY: &[&str] = &[
    "id",
    "company",
    "ogrn",
    "inn",
    "kpp",
    "director",
    "address",
    "bankAccount",
    "isOwnLegalEntity",
    "catalogId",
];
const PARTY_LEGACY: &[&str] = &[
    "id",
    "company",
    "ogrn",
    "inn",
    "kpp",
    "director",
    "address",
    "bankAccount",
    "catalogId",
    "isOwnLegalEntity",
];
const ITEM: &[&str] = &[
    "id",
    "kind",
    "name",
    "image",
    "link",
    "quantity",
    "price",
    "currency",
    "deadline",
    "unit",
    "counterpartyId",
    "internalCost",
    "vatRate",
    "vatGroup",
    "fields",
];
const FIELDS: &[&str] = &["id", "label", "type", "value", "currency"];
const DOC: &[&str] = &["number", "date", "title", "body", "id"];
fn js_number(v: &serde_json::Number) -> String {
    let n = v.as_f64().unwrap_or_default();
    if n == 0.0 {
        return "0".into();
    }
    if n.abs() < 1e-6 || n.abs() >= 1e21 {
        let text = format!("{n:e}");
        if let Some((mantissa, exponent)) = text.split_once('e')
            && !exponent.starts_with('-')
        {
            return format!("{mantissa}e+{exponent}");
        }
        text
    } else {
        n.to_string()
    }
}
fn ordered(value: &Value, keys: &[&str], child: impl Fn(&str, &Value) -> String) -> String {
    let body = keys
        .iter()
        .filter_map(|key| {
            value
                .get(key)
                .map(|child_value| format!("{}:{}", json!(key), child(key, child_value)))
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("{{{body}}}")
}
fn array(rows: &[Value], item: impl Fn(&Value) -> String) -> String {
    format!("[{}]", rows.iter().map(item).collect::<Vec<_>>().join(","))
}
fn scalar(v: &Value) -> String {
    match v {
        Value::Number(n) => js_number(n),
        Value::Array(values) => array(values, scalar),
        _ => v.to_string(),
    }
}
fn plain(value: &Value, keys: &[&str]) -> String {
    ordered(value, keys, |_, v| scalar(v))
}
fn doc(v: &Value) -> String {
    plain(v, DOC)
}
fn template(v: &Value) -> String {
    plain(v, &["title", "body"])
}
fn document_kit(v: &Value) -> String {
    ordered(
        v,
        &["contractId", "contract", "appendices", "prepayment"],
        |key, v| match key {
            "contract" => doc(v),
            "appendices" => array(v.as_array().map(Vec::as_slice).unwrap_or_default(), doc),
            "prepayment" => ordered(v, &["enabled", "percent", "document"], |key, v| {
                if key == "document" { doc(v) } else { scalar(v) }
            }),
            _ => scalar(v),
        },
    )
}
fn fingerprint(execution: &Value, state: &Value, kit: &Value, party_order: u32) -> String {
    let contract = by_id(vd::values(execution, "contracts"), "id", &kit["contractId"]);
    let doc_kit = execution_kit(execution, &kit["contractId"]);
    let parties: Vec<_> = vd::values(&execution["estimate"], "counterparties")
        .iter()
        .filter(|party| {
            contract.is_some_and(|c| party["id"] == c["sellerId"] || party["id"] == c["buyerId"])
        })
        .collect();
    let items: Vec<_> = vd::values(&execution["estimate"], "items")
        .iter()
        .filter(|item| {
            contract.is_some_and(|c| {
                if c["source"] == "revenue" {
                    item["internalCost"] != true
                } else {
                    vd::values(c, "itemIds").contains(&item["id"])
                }
            })
        })
        .collect();
    let contract = contract.map(|v| {
        ordered(v, CONTRACT, |key, v| match key {
            "fields" => array(v.as_array().map(Vec::as_slice).unwrap_or_default(), |v| {
                plain(v, FIELDS)
            }),
            "registryRef" if !v.is_null() => plain(v, &["origin", "id"]),
            _ => scalar(v),
        })
    });
    let parties = format!(
        "[{}]",
        parties
            .iter()
            .enumerate()
            .map(|(i, v)| plain(
                v,
                if party_order & (1 << i) != 0 {
                    PARTY_LEGACY
                } else {
                    PARTY
                }
            ))
            .collect::<Vec<_>>()
            .join(",")
    );
    let items = format!(
        "[{}]",
        items
            .iter()
            .map(|v| ordered(v, ITEM, |key, v| if key == "fields" {
                array(v.as_array().map(Vec::as_slice).unwrap_or_default(), |f| {
                    plain(f, FIELDS)
                })
            } else {
                scalar(v)
            }))
            .collect::<Vec<_>>()
            .join(",")
    );
    let exec_templates = ordered(
        &execution["state"]["templates"],
        &["contract", "appendix", "invoice"],
        |_, v| template(v),
    );
    let templates = ordered(&state["templates"], &["act", "upd"], |_, v| template(v));
    let upd = ordered(&kit["upd"], &["enabled", "document"], |key, v| {
        if key == "document" { doc(v) } else { scalar(v) }
    });
    let mut fields = Vec::new();
    if let Some(contract) = contract {
        fields.push(format!("\"contract\":{contract}"));
    }
    fields.extend([
        format!("\"parties\":{parties}"),
        format!("\"items\":{items}"),
        format!("\"project\":{}", execution["estimate"]["projectName"]),
        format!("\"executionKit\":{}", document_kit(&doc_kit)),
        format!("\"executionTemplates\":{exec_templates}"),
        format!("\"templates\":{templates}"),
        format!("\"act\":{}", doc(&kit["act"])),
        format!("\"upd\":{upd}"),
    ]);
    format!(
        "{:x}",
        Sha256::digest(format!("{{{}}}", fields.join(",")).as_bytes())
    )
}
fn valid_proof(execution: &Value, state: &Value, kit: &Value, proof: &Value) -> bool {
    proof["fingerprint"]
        .as_str()
        .is_some_and(|saved| (0..4).any(|order| fingerprint(execution, state, kit, order) == saved))
}
struct Current {
    execution: Value,
    stored: Value,
    revision: Value,
}
async fn read_closing(app: &App, actor: Uuid, project: &str) -> ApiResult<Current> {
    for _ in 0..3 {
        let execution = project_execution::load(app, actor, project).await?;
        let row = postgrest::rpc(
            app,
            "project_closing_read",
            json!({"p_actor":actor,"p_project":project}),
        )
        .await
        .map_err(|failure| projects::project_error(&failure.message))?;
        if row["estimateRevision"] != execution["estimateRevision"]
            || row["executionRevision"] != execution["revision"]
        {
            continue;
        }
        let failure = || Error::unavailable("Не удалось загрузить закрывающие документы");
        let mut stored: Value = if row["encryptedData"].is_null() {
            json!({"state":serde_json::from_str::<Value>(include_str!("templates/closing-default.json")).map_err(|_|failure())?,"proofs":{}})
        } else {
            app.open(
                serde_json::from_value(row["encryptedData"].clone()).map_err(|_| failure())?,
                &format!("project-closing:{project}"),
                1,
            )?
        };
        if !state(&mut stored["state"]) {
            return Err(failure());
        }
        if stored["proofs"].is_null() {
            stored["proofs"] = json!({});
        }
        if !stored["proofs"].is_object() {
            return Err(failure());
        }
        return Ok(Current {
            execution,
            stored,
            revision: row["revision"].clone(),
        });
    }
    Err(Error(
        StatusCode::CONFLICT,
        "Данные изменились. Обновите страницу.",
    ))
}
pub(crate) async fn load(app: &App, user: Uuid, project: &str) -> ApiResult<Value> {
    let current = read_closing(app, user, project).await?;
    let mut state = current.stored["state"].clone();
    let templates = state["templates"].clone();
    let mut audit = json!({});
    let mut review = Vec::new();
    for kit in state["kits"].as_array_mut().ok_or_else(Error::invalid)? {
        let id = s(kit, "contractId").to_owned();
        let proof = &current.stored["proofs"][&id];
        let valid = valid_proof(
            &current.execution,
            &json!({"templates":templates}),
            kit,
            proof,
        );
        if !valid
            && CHECKS
                .iter()
                .any(|(key, _)| kit["confirmations"][*key] == true)
        {
            review.push(id.clone());
            kit["confirmations"] = empty_checks();
        }
        audit[&id] = if valid {
            proof["checks"].clone()
        } else {
            json!({})
        };
    }
    Ok(
        json!({"revision":current.revision,"estimateRevision":current.execution["estimateRevision"],"executionRevision":current.execution["revision"],"state":state,"execution":current.execution,"needsReview":review,"audit":audit}),
    )
}
async fn detail(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    load(&app, user.id, &project).await.map(Json)
}
async fn save(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let input = vd::request(
        payload(body)?,
        &[
            ("revision", est::revision),
            ("estimateRevision", est::revision),
            ("executionRevision", est::revision),
            ("state", state),
        ],
        &[],
    )?;
    let state = &input["state"];
    if state.to_string().encode_utf16().count() > 1_500_000 {
        return Err(Error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Документы слишком большие. Сократите текст.",
        ));
    }
    let current = read_closing(&app, user.id, &project).await?;
    if current.revision.as_i64() != Some(rev(&input["revision"]))
        || current.execution["estimateRevision"].as_i64() != Some(rev(&input["estimateRevision"]))
        || current.execution["revision"].as_i64() != Some(rev(&input["executionRevision"]))
    {
        return Err(Error(
            StatusCode::CONFLICT,
            "Данные изменились. Загрузите актуальные документы перед сохранением.",
        ));
    }
    let mut proofs = json!({});
    for kit in vd::values(state, "kits") {
        let id = s(kit, "contractId");
        if by_id(
            vd::values(&current.execution, "contracts"),
            "id",
            &kit["contractId"],
        )
        .is_none_or(|contract| contract["issue"] != "")
        {
            return Err(Error(StatusCode::BAD_REQUEST, "Проверьте договор и смету."));
        }
        let allowed = required(&current.execution, kit);
        if CHECKS
            .iter()
            .any(|(key, _)| kit["confirmations"][*key] == true && !allowed.contains(key))
        {
            return Err(Error(
                StatusCode::BAD_REQUEST,
                "Подтверждайте только документы, включённые в комплект.",
            ));
        }
        let previous = &current.stored["proofs"][id];
        let valid = valid_proof(&current.execution, state, kit, previous);
        let mut checks = json!({});
        for (key, _) in CHECKS {
            if kit["confirmations"][key] == true {
                checks[key] = if valid && !previous["checks"][key].is_null() {
                    previous["checks"][key].clone()
                } else {
                    json!({"at":now(),"by":user.id})
                };
            }
        }
        proofs[id] =
            json!({"fingerprint":fingerprint(&current.execution,state,kit,0),"checks":checks});
    }
    let encrypted = app.seal(
        &json!({"state":state,"proofs":proofs}),
        &format!("project-closing:{project}"),
        1,
    )?;
    postgrest::rpc(&app,"project_closing_write",json!({"p_actor":user.id,"p_project":project,"p_revision":rev(&input["revision"]),"p_estimate_revision":rev(&input["estimateRevision"]),"p_execution_revision":rev(&input["executionRevision"]),"p_contracts":vd::values(state,"kits").iter().map(|kit|&kit["contractId"]).collect::<Vec<_>>(),"p_data":encrypted})).await.map_err(|failure|projects::project_error(&failure.message))?;
    Ok(Json(json!({"ok":true})))
}
pub(crate) fn today() -> String {
    Utc::now()
        .with_timezone(&FixedOffset::east_opt(3 * 3600).unwrap())
        .format("%Y-%m-%d")
        .to_string()
}
pub(crate) fn deadline<'a>(contract: &'a Value, kit: &'a Value, key: &str) -> &'a str {
    kit["deadlines"]
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| s(contract, "deadline"))
}
pub(crate) fn contract_timeline(
    execution: &Value,
    contract: &Value,
    kit: &Value,
    today: &str,
    stage: &str,
) -> Value {
    let required: Vec<_> = required(execution, kit)
        .into_iter()
        .filter(|key| match stage {
            "contracts" => matches!(*key, "contractSigned" | "appendicesSigned"),
            "execution" => matches!(*key, "advancePaid" | "fulfilled"),
            _ => true,
        })
        .collect();
    let open: Vec<_> = required
        .iter()
        .filter(|key| kit["confirmations"][**key] != true)
        .collect();
    let mut dates: Vec<_> = open
        .iter()
        .map(|key| deadline(contract, kit, key))
        .filter(|date| !date.is_empty())
        .collect();
    dates.sort_unstable();
    let overdue = dates.iter().filter(|date| **date < today).count();
    json!({"status":if contract["issue"]==""&&!required.is_empty()&&open.is_empty(){"complete"}else if overdue>0{"overdue"}else{"pending"},"done":required.len()-open.len(),"total":required.len(),"overdueCount":overdue,"nextDue":dates.first().copied().unwrap_or("")})
}
pub(crate) fn timeline(data: &Value, today: &str) -> Value {
    let contracts:Vec<_>=vd::values(&data["execution"],"contracts").iter().map(|contract|{
       let kit=closing_kit(data,contract);
       let closing=contract_timeline(&data["execution"],contract,&kit,today,"closing");
       let mut result=json!({"id":contract["id"],"number":contract["number"],"seller":contract["seller"],"buyer":contract["buyer"],"source":contract["source"],"deadline":contract["deadline"],"stages":{"contracts":contract_timeline(&data["execution"],contract,&kit,today,"contracts"),"execution":contract_timeline(&data["execution"],contract,&kit,today,"execution"),"closing":closing}});
       result.as_object_mut().unwrap().extend(closing.as_object().unwrap().clone());
       result
    }).collect();
    let aggregate = |stage: &str| {
        let rows: Vec<_> = contracts
            .iter()
            .map(|contract| &contract["stages"][stage])
            .collect();
        let sum = |key: &str| rows.iter().filter_map(|row| row[key].as_u64()).sum::<u64>();
        json!({"status":if !rows.is_empty()&&rows.iter().all(|row|row["status"]=="complete"){"complete"}else if rows.iter().any(|row|row["status"]=="overdue"){"overdue"}else{"pending"},
            "done":sum("done"),"total":sum("total"),"overdueCount":sum("overdueCount"),"nextDue":rows.iter().map(|row|s(row,"nextDue")).filter(|date|!date.is_empty()).min().unwrap_or("")})
    };
    json!({"today":today,"contracts":contracts,"stages":{"contracts":aggregate("contracts"),"execution":aggregate("execution"),"closing":aggregate("closing")}})
}
async fn progress(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(timeline(
        &load(&app, user.id, &project).await?,
        &today(),
    )))
}
