use crate::{
    ApiResult, App, Error,
    auth::Account,
    postgrest, projects, vault_data as vd,
    vaults::{Body, payload, rev},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::StatusCode,
    routing::get,
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::LazyLock;
use uuid::Uuid;

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/projects/document-templates", get(list).post(create))
        .route(
            "/api/projects/document-templates/{id}",
            get(detail).put(update),
        )
}

fn error(failure: postgrest::Failure) -> Error {
    let message = &failure.message;
    if message.contains("TEMPLATE_NOT_FOUND") {
        Error(StatusCode::NOT_FOUND, "Шаблон не найден")
    } else if message.contains("TEMPLATE_AUTHOR_REQUIRED") {
        Error(
            StatusCode::FORBIDDEN,
            "Редактировать общий шаблон может только его автор. Создайте свою копию.",
        )
    } else if message.contains("TEMPLATE_KIND_FIXED") {
        Error(
            StatusCode::BAD_REQUEST,
            "Этап и тип сохранённого шаблона менять нельзя. Создайте новый шаблон.",
        )
    } else if failure.code == "23505" {
        Error(
            StatusCode::CONFLICT,
            "Шаблон уже существует. Обновите список.",
        )
    } else {
        projects::project_error(message)
    }
}
fn label(kind: &str) -> &'static str {
    match kind {
        "contract" => "Договор",
        "appendix" => "Приложение",
        "invoice" => "Счёт на предоплату",
        "act" => "Акт приёмки",
        "upd" => "УПД",
        _ => "",
    }
}
fn kind(stage: &str, kind: &str) -> bool {
    match stage {
        "execution" => matches!(kind, "contract" | "appendix" | "invoice"),
        "closing" => matches!(kind, "act" | "upd"),
        _ => false,
    }
}
fn stage(value: &str) -> bool {
    matches!(value, "execution" | "closing")
}
pub(crate) fn template_text(value: &mut Value, max: usize) -> bool {
    static TOKEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\{\{\s*([A-Za-z0-9_]+)\s*\}\}").unwrap());
    const VARIABLES: [&str; 21] = [
        "project",
        "contractNumber",
        "contractDate",
        "deadline",
        "number",
        "date",
        "seller",
        "buyer",
        "sellerInn",
        "buyerInn",
        "sellerDirector",
        "buyerDirector",
        "contractAmount",
        "amount",
        "vat",
        "net",
        "percent",
        "balancePercent",
        "paymentTerms",
        "positions",
        "requisites",
    ];
    if !vd::trimmed(value, 1, max) {
        return false;
    }
    let s = value.as_str().unwrap_or("");
    if TOKEN.captures_iter(s).any(|cap| {
        !VARIABLES.contains(&&cap[1]) || max == 200 && matches!(&cap[1], "positions" | "requisites")
    }) {
        return false;
    }
    let remainder = TOKEN.replace_all(s, "");
    !remainder.contains("{{") && !remainder.contains("}}")
}
pub(crate) fn template(value: &mut Value) -> bool {
    vd::object(
        value,
        &[
            ("title", |v| template_text(v, 200)),
            ("body", |v| template_text(v, 20000)),
        ],
        &[],
    )
}
fn summary(app: &App, row: &Value) -> ApiResult<Value> {
    let failure = || Error::unavailable("Не удалось загрузить шаблон");
    let id = row["id"].as_str().ok_or_else(failure)?;
    let mut data = app.open(
        serde_json::from_value(row["summary"].clone()).map_err(|_| failure())?,
        &format!("document-template-summary:{id}"),
        1,
    )?;
    if !vd::object(
        &mut data,
        &[
            ("name", |v| vd::text(v, 1, 120)),
            ("description", |v| vd::text(v, 0, 500)),
            ("title", |v| vd::text(v, 0, 200)),
            ("excerpt", |v| vd::text(v, 0, 200)),
        ],
        &[],
    ) {
        return Err(failure());
    }
    for key in [
        "id",
        "stage",
        "kind",
        "ownerId",
        "author",
        "canEdit",
        "revision",
        "updatedAt",
    ] {
        data[key] = row[key].clone();
    }
    Ok(data)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    stage: String,
    #[serde(default)]
    q: String,
    kind: Option<String>,
    owner: Option<String>,
    page: Option<usize>,
}
async fn list(
    State(app): State<App>,
    user: Account,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    let invalid = || {
        Error(
            StatusCode::BAD_REQUEST,
            "Проверьте параметры поиска шаблонов",
        )
    };
    let Query(query) = query.map_err(|_| invalid())?;
    let page = query.page.unwrap_or(1);
    let owner = query.owner.as_deref().unwrap_or("all");
    if !stage(&query.stage)
        || query
            .kind
            .as_deref()
            .is_some_and(|value| !kind(&query.stage, value))
        || !matches!(owner, "all" | "mine")
        || query.q.trim().encode_utf16().count() > 200
        || !(1..=100000).contains(&page)
    {
        return Err(invalid());
    }
    let rows = postgrest::rpc(
        &app,
        "project_document_template_list",
        json!({"p_actor":user.id,"p_stage":query.stage}),
    )
    .await
    .map_err(error)?;
    let normalizer = icu_normalizer::ComposingNormalizer::new_nfkc();
    let text = normalizer.normalize(query.q.trim()).to_lowercase();
    let tokens: Vec<_> = text.split_whitespace().collect();
    let mut result = Vec::new();
    for row in rows.as_array().ok_or_else(Error::invalid)? {
        let item = summary(&app, row)?;
        if query
            .kind
            .as_ref()
            .is_some_and(|kind| item["kind"] != *kind)
            || owner == "mine" && item["ownerId"] != user.id.to_string()
        {
            continue;
        }
        let search = ["name", "description", "title", "author"]
            .iter()
            .filter_map(|key| item[*key].as_str())
            .chain(std::iter::once(label(item["kind"].as_str().unwrap_or(""))))
            .collect::<Vec<_>>()
            .join(" ");
        let search = normalizer.normalize(&search).to_lowercase();
        if tokens.iter().all(|token| search.contains(token)) {
            result.push(item);
        }
    }
    Ok(Json(
        json!({"total":result.len(),"items":result.into_iter().skip((page-1)*24).take(24).collect::<Vec<_>>(),"page":page,"pageSize":24}),
    ))
}
fn id(value: &str) -> ApiResult<&str> {
    if vd::uuid_text(value) {
        Ok(value)
    } else {
        Err(Error(StatusCode::BAD_REQUEST, "Некорректный шаблон"))
    }
}
async fn detail(
    State(app): State<App>,
    user: Account,
    Path(value): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = id(&value)?;
    let row = postgrest::rpc(
        &app,
        "project_document_template_read",
        json!({"p_actor":user.id,"p_id":id}),
    )
    .await
    .map_err(error)?;
    let mut result = summary(&app, &row)?;
    let failure = || Error::unavailable("Не удалось загрузить шаблон");
    let mut data = app.open(
        serde_json::from_value(row["data"].clone()).map_err(|_| failure())?,
        &format!("document-template:{id}"),
        1,
    )?;
    if !template(&mut data) {
        return Err(failure());
    }
    result["template"] = data;
    Ok(Json(result))
}
async fn save(
    app: &App,
    user: Uuid,
    id: &str,
    mut input: Value,
    update: bool,
) -> ApiResult<Json<Value>> {
    let mut fields: Vec<(&str, vd::Rule)> = vec![
        ("stage", |v| v.as_str().is_some_and(stage)),
        ("kind", |v| v.is_string()),
        ("name", |v| vd::trimmed(v, 1, 120)),
        ("description", |v| vd::trimmed(v, 0, 500)),
        ("template", template),
    ];
    if update {
        fields.push(("revision", vd::revision));
    }
    if !vd::object(&mut input, &fields, &[])
        || !kind(
            input["stage"].as_str().unwrap_or(""),
            input["kind"].as_str().unwrap_or(""),
        )
    {
        return Err(Error::invalid());
    }
    let revision = if update { rev(&input["revision"]) } else { 0 };
    let excerpt =
        crate::project_documents::truncated(input["template"]["body"].as_str().unwrap_or(""), 200);
    let summary=app.seal(&json!({"name":input["name"],"description":input["description"],"title":input["template"]["title"],"excerpt":excerpt}),&format!("document-template-summary:{id}"),1)?;
    let data = app.seal(&input["template"], &format!("document-template:{id}"), 1)?;
    postgrest::rpc(app,"project_document_template_write",json!({"p_actor":user,"p_id":id,"p_revision":revision,"p_stage":input["stage"],"p_kind":input["kind"],"p_summary":summary,"p_data":data})).await.map_err(error)?;
    Ok(Json(json!({"id":id})))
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
    Path(value): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    save(&app, user.id, id(&value)?, payload(body)?, true).await
}
