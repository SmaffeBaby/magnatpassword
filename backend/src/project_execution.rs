use crate::{
    ApiResult, App, Error,
    auth::Account,
    document_templates as templates, postgrest, project_contracts, project_estimates as est,
    projects,
    registry_contracts::date,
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
    Router::new().route("/api/projects/{id}/execution", get(detail).put(save))
}
pub(crate) fn document(value: &mut Value, appendix: bool) -> bool {
    let mut fields: Vec<(&str, vd::Rule)> = vec![
        ("number", |v| vd::trimmed(v, 0, 100)),
        ("date", date),
        ("title", |v| v.is_null() || templates::template_text(v, 200)),
        ("body", |v| {
            v.is_null() || templates::template_text(v, 20000)
        }),
    ];
    if appendix {
        fields.push(("id", vd::uuid));
    }
    vd::object(value, &fields, &[])
}
fn kit(value: &mut Value) -> bool {
    vd::object(
        value,
        &[
            ("contractId", vd::uuid),
            ("contract", |v| document(v, false)),
            ("appendices", |v| {
                vd::array(v, 0, 100, |v| document(v, true))
                    && crate::project_documents::unique(v, "id")
            }),
            ("prepayment", |v| {
                vd::object(
                    v,
                    &[
                        ("enabled", |v| v.is_boolean()),
                        ("percent", |v| {
                            v.as_f64().is_some_and(|n| n > 0.0 && n <= 100.0)
                        }),
                        ("document", |v| document(v, false)),
                    ],
                    &[],
                )
            }),
        ],
        &[],
    ) && {
        let mut numbers = HashSet::new();
        vd::values(value, "appendices").iter().all(|row| {
            row["number"]
                .as_str()
                .is_some_and(|number| !number.is_empty() && numbers.insert(number))
        })
    } && (value["prepayment"]["enabled"] != true
        || value["prepayment"]["document"]["number"]
            .as_str()
            .is_some_and(|number| !number.is_empty()))
}
fn state(value: &mut Value) -> bool {
    vd::object(
        value,
        &[
            ("templates", |v| {
                vd::object(
                    v,
                    &[
                        ("contract", templates::template),
                        ("appendix", templates::template),
                        ("invoice", templates::template),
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
pub(crate) async fn load(app: &App, user: Uuid, project: &str) -> ApiResult<Value> {
    for _ in 0..3 {
        let (estimate, mut contracts) = project_contracts::registry(app, user, project).await?;
        let row = postgrest::rpc(
            app,
            "project_execution_read",
            json!({"p_actor":user,"p_project":project}),
        )
        .await
        .map_err(|failure| projects::project_error(&failure.message))?;
        if estimate["revision"] != row["estimateRevision"] {
            continue;
        }
        let failure = || Error::unavailable("Не удалось загрузить документы исполнения");
        let mut value = if row["encryptedData"].is_null() {
            serde_json::from_str(include_str!("templates/execution-default.json"))
                .map_err(|_| failure())?
        } else {
            app.open(
                serde_json::from_value(row["encryptedData"].clone()).map_err(|_| failure())?,
                &format!("project-execution:{project}"),
                1,
            )?
        };
        if !state(&mut value) {
            return Err(failure());
        }
        let collator = Collator::try_new(locale!("ru-u-kn-true").into(), Default::default())
            .map_err(|_| failure())?;
        contracts.sort_by(|a, b| {
            (b["source"] == "revenue")
                .cmp(&(a["source"] == "revenue"))
                .then_with(|| {
                    collator.compare(
                        a["code"].as_str().unwrap_or(""),
                        b["code"].as_str().unwrap_or(""),
                    )
                })
        });
        return Ok(
            json!({"revision":row["revision"],"estimateRevision":estimate["revision"],"state":value,"contracts":contracts,"estimate":estimate}),
        );
    }
    Err(Error(
        StatusCode::CONFLICT,
        "Данные проекта изменились. Обновите страницу.",
    ))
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
            ("state", state),
        ],
        &[],
    )?;
    if input["state"].to_string().encode_utf16().count() > 1_500_000 {
        return Err(Error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Документы слишком большие. Сократите текст или число приложений.",
        ));
    }
    let snapshot = load(&app, user.id, &project).await?;
    if snapshot["revision"].as_i64() != Some(rev(&input["revision"]))
        || snapshot["estimateRevision"].as_i64() != Some(rev(&input["estimateRevision"]))
    {
        return Err(Error(
            StatusCode::CONFLICT,
            "Данные изменились. Обновите страницу перед сохранением.",
        ));
    }
    if vd::values(&input["state"], "kits").iter().any(|kit| {
        !vd::values(&snapshot, "contracts")
            .iter()
            .any(|contract| contract["id"] == kit["contractId"] && contract["issue"] == "")
    }) {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Проверьте связанные договоры и смету.",
        ));
    }
    let data = app.seal(&input["state"], &format!("project-execution:{project}"), 1)?;
    postgrest::rpc(&app,"project_execution_write",json!({"p_actor":user.id,"p_project":project,"p_revision":rev(&input["revision"]),"p_estimate_revision":rev(&input["estimateRevision"]),"p_contracts":vd::values(&input["state"],"kits").iter().map(|kit|&kit["contractId"]).collect::<Vec<_>>(),"p_data":data})).await
       .map_err(|failure|projects::project_error(&failure.message))?;
    Ok(Json(json!({"ok":true})))
}
