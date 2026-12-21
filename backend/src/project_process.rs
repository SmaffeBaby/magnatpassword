use crate::{
    ApiResult, App, auth::Account, document_exports as render, project_closing as cl,
    project_estimates as est, vault_data as vd,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use cl::s;
use serde_json::{Value, json};

pub(crate) fn routes() -> Router<App> {
    Router::new().route("/api/projects/{id}/process-map", get(detail))
}

async fn detail(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let data = cl::load(&app, user.id, &project).await?;
    Ok(Json(build(&data, &cl::today())))
}

fn build(data: &Value, today: &str) -> Value {
    let execution = &data["execution"];
    let estimate = &execution["estimate"];
    let parties = vd::values(estimate, "counterparties");
    let items = vd::values(estimate, "items");
    let items:Vec<_>=items.iter().zip(est::amounts(items)).map(|(item,amount)| {
        let mut row=json!({"total":amount.total,"vat":amount.vat,"counterparty":cl::by_id(parties,"id",&item["counterpartyId"]).map(|p|s(p,"company")).unwrap_or("")});
        for key in ["id","name","kind","quantity","unit","price","deadline","counterpartyId","internalCost","link","fields"]{row[key]=item[key].clone();}
        row
    }).collect();
    let contracts = vd::values(execution, "contracts");
    let mut result: Vec<_> = contracts
        .iter()
        .map(|contract| contract_map(data, contract, parties, &items, today))
        .collect();
    let collator = icu_collator::Collator::try_new(
        icu_locale_core::locale!("ru-u-kn-true").into(),
        Default::default(),
    )
    .expect("Russian collation data");
    result.sort_by(|a, b| {
        (b["source"] == "revenue")
            .cmp(&(a["source"] == "revenue"))
            .then_with(|| collator.compare(s(a, "code"), s(b, "code")))
    });
    let mut finances = est::financials(estimate);
    finances["itemCount"] = json!(items.len());
    finances["fields"] = estimate["details"]["fields"].clone();
    let count: usize = result
        .iter()
        .map(|c| vd::values(c, "documents").len())
        .sum();
    let internal: Vec<_> = items
        .iter()
        .filter(|item| item["internalCost"] == true)
        .collect();
    let unallocated: Vec<_> = items
        .iter()
        .filter(|item| {
            item["internalCost"] != true
                && !contracts.iter().any(|c| {
                    c["source"] == "expenses" && vd::values(c, "itemIds").contains(&item["id"])
                })
        })
        .collect();
    json!({"name":estimate["projectName"],"today":today,"generatedAt":chrono::Utc::now().to_rfc3339(),"sourceRevisions":{"estimate":data["estimateRevision"],"execution":data["executionRevision"],"closing":data["revision"]},"inputDocuments":{"available":false,"count":null},"estimate":finances,"parties":parties,"contracts":result,"internalItems":internal,"unallocatedItems":unallocated,"stages":cl::timeline(data,today)["stages"],"documentCount":count})
}
fn contract_map(data: &Value, c: &Value, parties: &[Value], items: &[Value], today: &str) -> Value {
    let execution = &data["execution"];
    let id = &c["id"];
    let kit = cl::execution_kit(execution, id);
    let closing = cl::closing_kit(data, c);
    let saved_execution =
        cl::by_id(vd::values(&execution["state"], "kits"), "contractId", id).is_some();
    let saved_closing = cl::by_id(vd::values(&data["state"], "kits"), "contractId", id).is_some();
    let progress = cl::contract_timeline(execution, c, &closing, today, "closing");
    let seller = s(c, "seller");
    let buyer = s(c, "buyer");
    let confirmed = |key: &str| c["issue"] == "" && closing["confirmations"][key] == true;
    let deadline = |key: &str| cl::deadline(c, &closing, key);
    let status = |key: &str| {
        if confirmed(key) {
            "complete"
        } else if !deadline(key).is_empty() && deadline(key) < today {
            "overdue"
        } else {
            "pending"
        }
    };
    let audit = &data["audit"][s(c, "id")];
    let checks:Vec<_>=cl::required(execution,&closing).into_iter().map(|key|{
        let action=match key{"contractSigned"=>format!("{seller} и {buyer} подписывают договор"),"appendicesSigned"=>format!("{seller} и {buyer} согласовывают и подписывают приложения"),"advancePaid"=>format!("{buyer} перечисляет предоплату {seller}"),"fulfilled"=>format!("{seller} передаёт товары / результат работ; {buyer} принимает исполнение"),"actSigned"=>format!("{seller} и {buyer} подписывают акт приёмки"),_=>format!("{seller} и {buyer} подписывают УПД")};
        json!({"key":key,"label":cl::CHECKS.iter().find(|(k,_)|*k==key).unwrap().1,"action":action,"confirmed":confirmed(key),"deadline":deadline(key),"status":status(key),"at":s(&audit[key],"at"),"by":s(&audit[key],"by")})
    }).collect();
    let mut documents = Vec::new();
    let mut document = |kind: &str,
                        label: &str,
                        source: &Value,
                        automatic: bool,
                        key: &str,
                        appendix: Option<&Value>| {
        let final_stage = matches!(kind, "act" | "upd");
        let rendered = if final_stage {
            render::render_closing(data, id, kind)
        } else {
            render::render_execution(execution, id, kind, appendix)
        };
        let (title, issue) = match rendered {
            Ok(doc) => (s(&doc, "title").to_owned(), s(c, "issue")),
            Err(error) => (
                if s(source, "number").is_empty() {
                    label.to_owned()
                } else {
                    format!("{label} № {}", s(source, "number"))
                },
                error.1,
            ),
        };
        let mut item = json!({"id":format!("{}:{kind}{}",s(c,"id"),appendix.and_then(Value::as_str).map(|id|format!(":{id}")).unwrap_or_default()),"kind":kind,"title":title,"number":source["number"],"date":source["date"],"stage":if final_stage{"closing"}else{"execution"},"automatic":automatic,"confirmed":confirmed(key),"status":status(key),"deadline":deadline(key),"confirmedAt":s(&audit[key],"at"),"confirmedBy":s(&audit[key],"by"),"issue":issue});
        if let Some(id) = appendix {
            item["appendixId"] = id.clone();
        }
        documents.push(item);
    };
    document(
        "contract",
        "Договор",
        c,
        !saved_execution,
        "contractSigned",
        None,
    );
    for a in vd::values(&kit, "appendices") {
        document(
            "appendix",
            "Приложение",
            a,
            false,
            "appendicesSigned",
            Some(&a["id"]),
        );
    }
    let pre = &kit["prepayment"];
    let enabled = pre["enabled"] == true;
    if enabled {
        document(
            "invoice",
            "Счёт на предоплату",
            &pre["document"],
            false,
            "advancePaid",
            None,
        );
    }
    document(
        "act",
        "Акт приёмки",
        &closing["act"],
        !saved_closing,
        "actSigned",
        None,
    );
    let upd = closing["upd"]["enabled"] == true;
    if upd {
        document(
            "upd",
            "УПД",
            &closing["upd"]["document"],
            !saved_closing,
            "updSigned",
            None,
        );
    }
    let revenue = c["source"] == "revenue";
    let scope: Vec<_> = items
        .iter()
        .filter(|i| revenue || vd::values(c, "itemIds").contains(&i["id"]))
        .collect();
    let percent = if enabled {
        pre["percent"].as_f64().unwrap_or_default()
    } else {
        0.0
    };
    let amount = |key: &str| {
        if enabled {
            c[key].as_f64().map(|n| est::round(n * percent / 100.0))
        } else {
            Some(0.0)
        }
    };
    let money = |n: Option<f64>| {
        n.map(render::money)
            .unwrap_or_else(|| "Требуется проверка".into())
    };
    let mut steps = Vec::new();
    let mut step = |phase: &str, label: &str, status: &str, summary: String, detail: String| {
        steps.push(json!({"id":format!("{}:{phase}",s(c,"id")),"phase":phase,"label":label,"status":status,"summary":summary,"detail":detail}))
    };
    step(
        "parties",
        "Стороны",
        "pending",
        if revenue {
            "Заказчик"
        } else {
            "Поставщик"
        }
        .into(),
        format!("{seller} → {buyer}"),
    );
    step(
        "estimate",
        "Смета",
        "pending",
        if revenue {
            "Выручка сметы".into()
        } else {
            format!("Позиций: {}", scope.len())
        },
        money(c["amount"].as_f64()),
    );
    let count = vd::values(&kit, "appendices").len();
    step(
        "contracts",
        "Договор",
        s(
            &cl::contract_timeline(execution, c, &closing, today, "contracts"),
            "status",
        ),
        format!("№ {}", s(c, "number")),
        if count > 0 {
            format!("Приложений: {count}")
        } else {
            "Без приложений".into()
        },
    );
    step(
        "execution",
        "Исполнение",
        s(
            &cl::contract_timeline(execution, c, &closing, today, "execution"),
            "status",
        ),
        if enabled {
            format!("Предоплата {percent}%")
        } else {
            "Без предоплаты".into()
        },
        if enabled {
            money(amount("amount"))
        } else {
            "Оплата без аванса".into()
        },
    );
    step(
        "closing",
        "Закрытие",
        s(&progress, "status"),
        if progress["status"] == "complete" {
            "Договор закрыт".into()
        } else {
            format!("Подтверждено {} из {}", progress["done"], progress["total"])
        },
        if upd {
            "Акт приёмки + УПД"
        } else {
            "Акт приёмки"
        }
        .into(),
    );
    let edges: Vec<_> = steps
        .windows(2)
        .map(|pair| json!({"from":pair[0]["id"],"to":pair[1]["id"]}))
        .collect();
    let mut row = json!({"seller":cl::by_id(parties,"id",&c["sellerId"]),"buyer":cl::by_id(parties,"id",&c["buyerId"]),"sellerName":seller,"buyerName":buyer,"payerId":c["buyerId"],"payeeId":c["sellerId"],"scopeBasis":if revenue{"Сумма договора определяется выручкой сметы. В составе ниже показаны затраты проекта."}else{"Сумма договора складывается из выбранных позиций этого поставщика."},"scope":scope,"documents":documents,"checks":checks,"steps":steps,"edges":edges,"prepayment":{"enabled":enabled,"percent":percent,"amount":amount("amount"),"vat":amount("vatAmount")},"needsReview":vd::values(data,"needsReview").contains(id),"vat":c["vatAmount"],"net":c["netAmount"]});
    for key in [
        "id", "source", "number", "code", "date", "deadline", "amount", "issue",
    ] {
        row[key] = c[key].clone();
    }
    row.as_object_mut()
        .unwrap()
        .extend(progress.as_object().unwrap().clone());
    row
}
