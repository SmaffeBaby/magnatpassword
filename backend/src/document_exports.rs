use crate::{
    ApiResult, App, Error,
    auth::Account,
    contract_files, project_closing as closing, project_companies, project_contracts,
    project_estimates as est, project_execution, registry_contracts, renderers, vault_data as vd,
    vaults::{Body, payload},
};
use axum::{
    Router,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use closing::s;
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::LazyLock};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/projects/{id}/estimate-export", post(estimate))
        .route("/api/projects/{id}/contracts/export", post(contracts))
        .route("/api/projects/companies/export", post(companies))
        .route(
            "/api/contract-register/{origin}/{id}/export",
            post(registry),
        )
        .route("/api/projects/{id}/execution/export", post(execution))
        .route("/api/projects/{id}/closing/export", post(closing_export))
}
fn format_sheet(v: &mut Value) -> bool {
    vd::one_of(v, &["pdf", "xlsx"])
}
fn format_document(v: &mut Value) -> bool {
    vd::one_of(v, &["pdf", "docx"])
}
fn n(value: &Value, key: &str) -> f64 {
    value[key].as_f64().unwrap_or_default()
}
pub(crate) fn money(value: f64) -> String {
    let rounded = format!("{:.2}", est::round(value));
    let (whole, decimal) = rounded.split_once('.').unwrap();
    let mut formatted = String::new();
    for (i, ch) in whole.chars().enumerate() {
        if i > 0 && ch != '-' && (whole.len() - i) % 3 == 0 && !formatted.ends_with('-') {
            formatted.push('\u{a0}');
        }
        formatted.push(ch);
    }
    format!("{formatted},{decimal} ₽")
}
fn date(value: &str) -> String {
    if value.is_empty() {
        "Не указан".into()
    } else {
        value.split('-').rev().collect::<Vec<_>>().join(".")
    }
}
fn table(headers: &[&str], rows: Vec<Vec<String>>) -> Value {
    json!({"type":"table","headers":headers,"rows":rows})
}
fn bad(message: &'static str) -> Error {
    Error(StatusCode::BAD_REQUEST, message)
}
fn contract<'a>(execution: &'a Value, id: &Value) -> ApiResult<&'a Value> {
    let row = closing::by_id(vd::values(execution, "contracts"), "id", id).ok_or(bad(
        "Договор недоступен. Проверьте смету и реестр договоров.",
    ))?;
    if row["issue"] != "" || row["amount"].is_null() || row["vatAmount"].is_null() {
        return Err(bad(
            "Договор недоступен. Проверьте смету и реестр договоров.",
        ));
    }
    Ok(row)
}
pub(crate) fn render_execution(
    data: &Value,
    id: &Value,
    kind: &str,
    appendix: Option<&Value>,
) -> ApiResult<Value> {
    contract(data, id)?;
    let kit = closing::execution_kit(data, id);
    let doc = match kind {
        "contract" => &kit["contract"],
        "invoice" => {
            if kit["prepayment"]["enabled"] != true {
                return Err(bad("Счёт на предоплату не включён"));
            }
            &kit["prepayment"]["document"]
        }
        "appendix" => appendix
            .and_then(|id| closing::by_id(vd::values(&kit, "appendices"), "id", id))
            .ok_or(bad("Приложение не найдено"))?,
        _ => return Err(Error::invalid()),
    };
    render_document(data, id, kind, doc, &data["state"]["templates"][kind])
}
pub(crate) fn render_closing(data: &Value, id: &Value, kind: &str) -> ApiResult<Value> {
    let contract = closing::by_id(vd::values(&data["execution"], "contracts"), "id", id)
        .ok_or(bad("Договор недоступен"))?;
    let kit = closing::closing_kit(data, contract);
    if kind == "upd" && kit["upd"]["enabled"] != true {
        return Err(bad("УПД не включён в комплект"));
    }
    let document = if kind == "act" {
        &kit["act"]
    } else {
        &kit["upd"]["document"]
    };
    if s(document, "number").is_empty() || s(document, "date").is_empty() {
        return Err(bad("Заполните номер и дату документа"));
    }
    render_document(
        &data["execution"],
        id,
        kind,
        document,
        &data["state"]["templates"][kind],
    )
}
fn render_document(
    data: &Value,
    id: &Value,
    kind: &str,
    doc: &Value,
    template: &Value,
) -> ApiResult<Value> {
    static TOKEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\{\{\s*([A-Za-z0-9_]+)\s*\}\}").unwrap());
    static QUANTITY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^(тираж|количество)(?:[ ,]|$)").unwrap());
    let contract = contract(data, id)?;
    let kit = closing::execution_kit(data, id);
    let estimate = &data["estimate"];
    let parties = vd::values(estimate, "counterparties");
    let seller = closing::by_id(parties, "id", &contract["sellerId"]).ok_or(Error::invalid())?;
    let buyer = closing::by_id(parties, "id", &contract["buyerId"]).ok_or(Error::invalid())?;
    let prepayment = &kit["prepayment"];
    let percent = n(prepayment, "percent");
    let contract_amount = n(contract, "amount");
    let amount = if kind == "invoice" {
        est::round(contract_amount * percent / 100.0)
    } else {
        contract_amount
    };
    let vat = if kind == "invoice" {
        est::round(n(contract, "vatAmount") * percent / 100.0)
    } else {
        n(contract, "vatAmount")
    };
    let enabled = prepayment["enabled"] == true;
    let fallback = |value: &Value, key: &str, default: &str| {
        let v = s(value, key);
        if v.is_empty() {
            default.to_owned()
        } else {
            v.to_owned()
        }
    };
    let deadline = if contract["noDeadline"] == true {
        "Без срока".into()
    } else {
        format!(
            "{}{}",
            date(s(contract, "deadline")),
            if contract["autoRenew"] == true {
                " (автопродление)"
            } else {
                ""
            }
        )
    };
    let terms = if enabled {
        format!(
            "Предоплата {percent}% от суммы договора ({}). Оставшаяся часть — {}%. Расчёты производятся безналично по реквизитам продавца / исполнителя.",
            money(est::round(contract_amount * percent / 100.0)),
            est::round(100.0 - percent)
        )
    } else {
        "Предоплата не предусмотрена. Порядок и сроки окончательного расчёта согласовываются сторонами.".into()
    };
    let values = HashMap::from([
        ("project", s(estimate, "projectName").to_owned()),
        ("contractNumber", s(contract, "number").into()),
        ("contractDate", date(s(contract, "date"))),
        ("deadline", deadline),
        (
            "number",
            if kind == "contract" {
                s(contract, "number").into()
            } else {
                s(doc, "number").into()
            },
        ),
        (
            "date",
            date(if kind == "contract" {
                s(contract, "date")
            } else {
                s(doc, "date")
            }),
        ),
        ("seller", s(seller, "company").into()),
        ("buyer", s(buyer, "company").into()),
        ("sellerInn", s(seller, "inn").into()),
        ("buyerInn", s(buyer, "inn").into()),
        (
            "sellerDirector",
            fallback(seller, "director", "________________"),
        ),
        (
            "buyerDirector",
            fallback(buyer, "director", "________________"),
        ),
        ("contractAmount", money(contract_amount)),
        ("amount", money(amount)),
        ("vat", money(vat)),
        ("net", money(est::round(amount - vat))),
        (
            "percent",
            if enabled {
                percent.to_string()
            } else {
                "0".into()
            },
        ),
        (
            "balancePercent",
            if enabled {
                est::round(100.0 - percent).to_string()
            } else {
                "100".into()
            },
        ),
        ("paymentTerms", terms),
    ]);
    let replace = |v: &str| {
        TOKEN
            .replace_all(v, |captures: &regex::Captures| {
                values.get(&captures[1]).cloned().unwrap_or_default()
            })
            .into_owned()
    };
    let body = doc["body"].as_str().unwrap_or_else(|| s(template, "body"));
    let title = doc["title"]
        .as_str()
        .unwrap_or_else(|| s(template, "title"));
    let items = vd::values(estimate, "items");
    let amounts = est::amounts(items);
    let chosen: Vec<_> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            if contract["source"] == "revenue" {
                item["internalCost"] != true
            } else {
                vd::values(contract, "itemIds").contains(&item["id"])
            }
        })
        .collect();
    let table = if kind == "invoice" {
        table(
            &["Основание", "Сумма, ₽"],
            vec![vec![
                format!(
                    "Предоплата {percent}% по договору № {}",
                    s(contract, "number")
                ),
                money(amount),
            ]],
        )
    } else if matches!(kind, "act" | "upd") && contract["source"] == "revenue" {
        let field = vd::values(&estimate["details"], "fields")
            .iter()
            .find(|field| {
                field["type"] == "number"
                    && QUANTITY.is_match(s(field, "label").trim())
                    && registry_contracts::numeric(s(field, "value")).is_some_and(|n| n > 0.0)
            });
        let quantity = field
            .and_then(|field| registry_contracts::numeric(s(field, "value")))
            .unwrap_or_default();
        let name = if s(&estimate["details"], "description").is_empty() {
            format!("Исполнение по договору № {}", s(contract, "number"))
        } else {
            s(&estimate["details"], "description").into()
        };
        let price = if quantity > 0.0 {
            est::round(amount / quantity)
        } else {
            0.0
        };
        if quantity > 0.0 && est::round(price * quantity) == amount {
            let unit = field
                .and_then(|field| s(field, "label").split_once(','))
                .map(|(_, unit)| unit.trim())
                .filter(|v| !v.is_empty())
                .unwrap_or("—");
            table(
                &["Наименование", "Кол-во", "Ед.", "Цена, ₽", "Сумма, ₽"],
                vec![vec![
                    name,
                    quantity.to_string(),
                    unit.into(),
                    money(price),
                    money(amount),
                ]],
            )
        } else if quantity > 0.0 {
            table(
                &["Наименование", "Количество", "Сумма, ₽"],
                vec![vec![name, quantity.to_string(), money(amount)]],
            )
        } else {
            table(
                &["Наименование", "Сумма, ₽"],
                vec![vec![name, money(amount)]],
            )
        }
    } else if contract["source"] == "revenue" {
        table(
            &["Наименование", "Количество", "Ед."],
            chosen
                .iter()
                .map(|(_, item)| {
                    vec![
                        s(item, "name").into(),
                        n(item, "quantity").to_string(),
                        s(item, "unit").into(),
                    ]
                })
                .collect(),
        )
    } else {
        table(
            &["Наименование", "Кол-во", "Ед.", "Цена, ₽", "Сумма, ₽"],
            chosen
                .iter()
                .map(|(i, item)| {
                    vec![
                        s(item, "name").into(),
                        n(item, "quantity").to_string(),
                        s(item, "unit").into(),
                        money(n(item, "price")),
                        money(amounts[*i].total),
                    ]
                })
                .collect(),
        )
    };
    let requisites = [
        ("Продавец / исполнитель", seller),
        ("Покупатель / заказчик", buyer),
    ]
    .iter()
    .map(|(role, p)| {
        format!(
            "{role}: {}\nИНН: {}; КПП: {}\nРуководитель: {}\nАдрес: {}\nРасчётный счёт: {}",
            s(p, "company"),
            fallback(p, "inn", "Не указан"),
            fallback(p, "kpp", "Не указан"),
            fallback(p, "director", "Не указан"),
            fallback(p, "address", "Не указан"),
            fallback(p, "bankAccount", "Не указан")
        )
    })
    .collect::<Vec<_>>()
    .join("\n\n");
    let mut blocks = Vec::new();
    let mut start = 0;
    for capture in TOKEN
        .captures_iter(body)
        .filter(|capture| matches!(&capture[1], "positions" | "requisites"))
    {
        let token = capture.get(0).unwrap();
        let before = replace(&body[start..token.start()]);
        if !before.trim().is_empty() {
            blocks.push(json!({"type":"text","text":before.trim()}));
        }
        if &capture[1] == "requisites" {
            blocks.push(json!({"type":"text","text":requisites}));
        } else if !vd::values(&table, "rows").is_empty() {
            blocks.push(table.clone());
        }
        start = token.end();
    }
    let rest = replace(&body[start..]);
    if !rest.trim().is_empty() {
        blocks.push(json!({"type":"text","text":rest.trim()}));
    }
    Ok(json!({"title":replace(title),"blocks":blocks,"amount":amount,"vat":vat}))
}
fn response(bytes: Vec<u8>, format: &str, name: &str, title: Option<&str>) -> Response {
    let media = match format {
        "pdf" => "application/pdf",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        _ => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    };
    let mut disposition = format!("attachment; filename=\"{name}.{format}\"");
    if let Some(title) = title {
        let title = title.replace(
            ['\\', '/', ':', '*', '?', '"', '<', '>', '|', '\r', '\n'],
            "-",
        );
        disposition.push_str(&format!(
            "; filename*=UTF-8''{}.{format}",
            percent_encoding::utf8_percent_encode(&title, percent_encoding::NON_ALPHANUMERIC)
        ));
    }
    (
        [
            (header::CONTENT_TYPE, media),
            (header::CONTENT_DISPOSITION, disposition.as_str()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response()
}
async fn sheet(data: &Value, format: &str, name: &str) -> ApiResult<Response> {
    let bytes =
        renderers::render("project-estimate.py", Some(format), data, 30 * 1024 * 1024).await?;
    Ok(response(bytes, format, name, None))
}
async fn estimate(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Response> {
    let mut estimate = est::load(&app, user.id, &project).await?;
    let input = vd::request(
        payload(body)?,
        &[
            ("format", format_sheet),
            ("view", |v| {
                vd::object(
                    v,
                    &[
                        ("hiddenRows", |v| vd::array(v, 0, 200, vd::uuid)),
                        ("hiddenColumns", |v| {
                            vd::array(v, 0, 4000, |v| vd::text(v, 0, 200))
                        }),
                    ],
                    &[],
                )
            }),
        ],
        &[
            ("target", |v| vd::one_of(v, &["estimate", "counterparties"])),
            ("companyKind", |v| {
                vd::one_of(v, &["all", "counterparties", "legal-entities"])
            }),
        ],
    )?;
    let target = input["target"].as_str().unwrap_or("estimate");
    let kind = input["companyKind"].as_str().unwrap_or("all");
    let items: Vec<_> = vd::values(&estimate, "items")
        .iter()
        .filter(|item| !vd::values(&input["view"], "hiddenRows").contains(&item["id"]))
        .cloned()
        .collect();
    estimate["items"] = json!(items);
    estimate["financials"] = est::financials(&estimate);
    estimate["amounts"] = json!(
        est::amounts(&items)
            .iter()
            .map(|row| json!({"total":row.total,"vat":row.vat,"net":est::round(row.total-row.vat)}))
            .collect::<Vec<_>>()
    );
    estimate["target"] = json!(target);
    if target == "counterparties" && kind != "all" {
        estimate["counterparties"] = json!(
            vd::values(&estimate, "counterparties")
                .iter()
                .filter(|party| (party["isOwnLegalEntity"] == true) == (kind == "legal-entities"))
                .collect::<Vec<_>>()
        );
    }
    if kind == "legal-entities" {
        estimate["counterpartyTitle"] = json!("НАШИ ЮР. ЛИЦА");
    }
    sheet(
        &estimate,
        s(&input, "format"),
        &format!("{target}_{project}"),
    )
    .await
}
async fn contracts(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Response> {
    let (mut estimate, contracts) = project_contracts::registry(&app, user.id, &project).await?;
    let input = vd::request(payload(body)?, &[("format", format_sheet)], &[])?;
    if contracts.iter().any(|contract| contract["issue"] != "") {
        return Err(Error(
            StatusCode::CONFLICT,
            "Сначала исправьте договоры, требующие проверки.",
        ));
    }
    estimate["target"] = json!("contracts");
    estimate["contracts"] = json!(contracts);
    sheet(
        &estimate,
        s(&input, "format"),
        &format!("contracts_{project}"),
    )
    .await
}
async fn companies(State(app): State<App>, user: Account, body: Body) -> ApiResult<Response> {
    let input = vd::request(
        payload(body)?,
        &[
            ("format", format_sheet),
            ("isOwnLegalEntity", |v| v.is_boolean()),
        ],
        &[],
    )?;
    let own = input["isOwnLegalEntity"] == true;
    let rows = project_companies::load(&app, user.id, None)
        .await?
        .into_iter()
        .filter(|row| (row["isOwnLegalEntity"] == true) == own)
        .collect::<Vec<_>>();
    let data = json!({"target":"counterparties","counterparties":rows,"counterpartyTitle":if own{"НАШИ ЮР. ЛИЦА"}else{"КОНТРАГЕНТЫ"},"details":{"notice":"","counterpartyNote":""}});
    sheet(
        &data,
        s(&input, "format"),
        if own {
            "legal-entities"
        } else {
            "counterparties"
        },
    )
    .await
}
async fn registry(
    State(app): State<App>,
    user: Account,
    Path((origin, id)): Path<(String, String)>,
    body: Body,
) -> ApiResult<Response> {
    if !matches!(origin.as_str(), "project" | "standalone") || !vd::uuid_text(&id) {
        return Err(Error::invalid());
    }
    let input = vd::request(payload(body)?, &[("format", format_sheet)], &[])?;
    let contract = registry_contracts::rows(&app, user.id)
        .await?
        .into_iter()
        .find(|row| row["id"] == id && row["origin"] == origin)
        .ok_or(Error(StatusCode::NOT_FOUND, "Договор не найден."))?;
    let files = contract_files::registry_rows(&app, user.id, &origin, &id, false)
        .await?
        .files;
    sheet(
        &json!({"target":"contract-card","contract":contract,"files":files}),
        s(&input, "format"),
        &format!("contract_{id}"),
    )
    .await
}
async fn document_file(document: Value, input: &Value) -> ApiResult<Response> {
    let format = s(input, "format");
    let bytes = renderers::render(
        "project-execution.py",
        Some(format),
        &document,
        30 * 1024 * 1024,
    )
    .await?;
    Ok(response(
        bytes,
        format,
        &format!("{}_{}", s(input, "kind"), s(input, "contractId")),
        Some(s(&document, "title")),
    ))
}
async fn execution(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Response> {
    let snapshot = project_execution::load(&app, user.id, &project).await?;
    let input = vd::request(
        payload(body)?,
        &[
            ("contractId", vd::uuid),
            ("kind", |v| {
                vd::one_of(v, &["contract", "appendix", "invoice"])
            }),
            ("format", format_document),
        ],
        &[("appendixId", vd::uuid)],
    )?;
    document_file(
        render_execution(
            &snapshot,
            &input["contractId"],
            s(&input, "kind"),
            input.get("appendixId"),
        )?,
        &input,
    )
    .await
}
async fn closing_export(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Response> {
    let snapshot = closing::load(&app, user.id, &project).await?;
    let input = vd::request(
        payload(body)?,
        &[
            ("contractId", vd::uuid),
            ("kind", |v| vd::one_of(v, &["act", "upd"])),
            ("format", format_document),
        ],
        &[],
    )?;
    document_file(
        render_closing(&snapshot, &input["contractId"], s(&input, "kind"))?,
        &input,
    )
    .await
}
