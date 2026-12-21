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
use icu_collator::Collator;
use icu_locale_core::locale;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/projects/companies", get(list).post(create))
        .route(
            "/api/projects/companies/{id}",
            axum::routing::put(update).delete(remove),
        )
}

pub(crate) fn error(failure: postgrest::Failure) -> Error {
    let message = &failure.message;
    if message.contains("CONTRACT_BOTH_OWN") {
        Error(
            StatusCode::BAD_REQUEST,
            "Договор между двумя нашими юридическими лицами запрещён. Сначала измените стороны или удалите договор.",
        )
    } else if message.contains("COMPANY_CONTRACT_IN_USE") {
        Error(
            StatusCode::BAD_REQUEST,
            "Компания используется в договоре. Сначала измените или удалите договор.",
        )
    } else if failure.code == "23505" {
        Error(
            StatusCode::CONFLICT,
            "Компания с таким ИНН или названием уже есть в общей базе.",
        )
    } else if message.contains("COMPANY_NOT_FOUND") {
        Error(StatusCode::NOT_FOUND, "Компания не найдена или недоступна.")
    } else if message.contains("COMPANY_IN_USE") {
        Error(
            StatusCode::CONFLICT,
            "Компания используется в проектах. Сначала уберите её из проектов.",
        )
    } else {
        projects::project_error(message)
    }
}

fn company_id(id: &str) -> ApiResult<&str> {
    if vd::uuid_text(id) {
        Ok(id)
    } else {
        Err(Error(StatusCode::BAD_REQUEST, "Некорректная компания"))
    }
}
fn digits(value: &Value, limits: &[usize]) -> bool {
    value.as_str().is_some_and(|s| {
        s.is_empty() || limits.contains(&s.len()) && s.bytes().all(|n| n.is_ascii_digit())
    })
}
pub(crate) fn company_data(value: &mut Value, mode: &str) -> bool {
    let required: [(&str, vd::Rule); 7] = [
        ("company", |v| vd::trimmed(v, 1, 160)),
        ("inn", |v| digits(v, &[10, 12])),
        ("kpp", |v| digits(v, &[9])),
        ("director", |v| vd::trimmed(v, 0, 160)),
        ("address", |v| vd::trimmed(v, 0, 500)),
        ("bankAccount", |v| digits(v, &[20])),
        ("isOwnLegalEntity", |v| v.is_boolean()),
    ];
    let mut fields = required.to_vec();
    let mut optional: Vec<(&str, vd::Rule)> = vec![("ogrn", |v| digits(v, &[13, 15]))];
    if mode == "stored" {
        fields.pop();
        fields.push(("id", vd::uuid));
        optional.extend([
            ("catalogId", vd::uuid as vd::Rule),
            ("isOwnLegalEntity", |v| v.is_boolean()),
        ]);
    } else if mode == "update" {
        fields.push(("revision", vd::revision));
    }
    vd::object(value, &fields, &optional)
}
pub(crate) fn decode(app: &App, row: &Value) -> ApiResult<Value> {
    let id = row["id"].as_str().ok_or_else(Error::invalid)?;
    let failure = || Error::unavailable("Не удалось загрузить компанию");
    let encrypted = serde_json::from_value(row["encryptedData"].clone()).map_err(|_| failure())?;
    let mut value = app.open(encrypted, &format!("project-company:{id}"), 1)?;
    if !company_data(&mut value, "stored") {
        return Err(failure());
    }
    value["id"] = row["id"].clone();
    value["isOwnLegalEntity"] = row["isOwnLegalEntity"].clone();
    Ok(value)
}
pub(crate) async fn load(app: &App, user: Uuid, project: Option<Uuid>) -> ApiResult<Vec<Value>> {
    let result = postgrest::rpc(
        app,
        "project_company_list",
        json!({"p_actor":user,"p_project":project}),
    )
    .await
    .map_err(error)?;
    let mut rows = result
        .as_array()
        .ok_or_else(Error::invalid)?
        .iter()
        .map(|row| {
            let mut data = decode(app, row)?;
            for key in [
                "ownerId",
                "revision",
                "canEdit",
                "projectCount",
                "updatedAt",
            ] {
                data[key] = row[key].clone();
            }
            data["projects"] = row.get("projects").cloned().unwrap_or_else(|| json!([]));
            Ok(data)
        })
        .collect::<ApiResult<Vec<_>>>()?;
    let collator = Collator::try_new(locale!("ru").into(), Default::default())
        .map_err(|_| Error::unavailable("Не удалось загрузить компании"))?;
    rows.sort_by(|a, b| {
        collator.compare(
            a["company"].as_str().unwrap_or(""),
            b["company"].as_str().unwrap_or(""),
        )
    });
    Ok(rows)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    project_id: Option<Uuid>,
}
async fn list(
    State(app): State<App>,
    user: Account,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> ApiResult<Json<Vec<Value>>> {
    let Query(query) = query.map_err(|_| Error(StatusCode::BAD_REQUEST, "Некорректный проект"))?;
    load(&app, user.id, query.project_id).await.map(Json)
}
pub(crate) fn identity(value: &Value) -> String {
    let inn = value["inn"].as_str().unwrap_or("");
    if inn.is_empty() {
        let text = icu_normalizer::ComposingNormalizer::new_nfkc()
            .normalize(value["company"].as_str().unwrap_or(""))
            .to_lowercase();
        format!(
            "company:{}",
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        )
    } else {
        format!("inn:{inn}")
    }
}

async fn save(
    app: &App,
    actor: Uuid,
    id: &str,
    revision: i64,
    mut value: Value,
    delete: bool,
) -> ApiResult<()> {
    let identity = identity(&value);
    value["id"] = json!(id);
    let sealed = app.seal(&value, &format!("project-company:{id}"), 1)?;
    postgrest::rpc(app,"project_company_mutate",json!({"p_actor":actor,"p_id":id,"p_revision":revision,"p_data":sealed,"p_hash":app.vault_hash(&identity)?,"p_own":value["isOwnLegalEntity"].as_bool().unwrap_or(false),"p_delete":delete})).await.map_err(error)?;
    Ok(())
}
async fn create(State(app): State<App>, user: Account, body: Body) -> ApiResult<Json<Value>> {
    let mut input = payload(body)?;
    if !company_data(&mut input, "create") {
        return Err(Error::invalid());
    }
    let id = Uuid::new_v4().to_string();
    save(&app, user.id, &id, 0, input, false).await?;
    Ok(Json(json!({"id":id})))
}
async fn update(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let id = company_id(&id)?;
    let mut input = payload(body)?;
    if !company_data(&mut input, "update") {
        return Err(Error::invalid());
    }
    let revision = rev(&input["revision"]);
    input.as_object_mut().unwrap().remove("revision");
    if input.get("ogrn").is_none()
        && let Some(previous) = load(&app, user.id, None)
            .await?
            .into_iter()
            .find(|row| row["id"] == id)
        && let Some(ogrn) = previous.get("ogrn")
    {
        input["ogrn"] = ogrn.clone();
    }
    save(&app, user.id, id, revision, input, false).await?;
    Ok(Json(json!({"ok":true})))
}
async fn remove(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let id = company_id(&id)?;
    let input = vd::request(payload(body)?, &[("revision", vd::revision)], &[])?;
    save(
        &app,
        user.id,
        id,
        rev(&input["revision"]),
        json!({"company":"","inn":"","kpp":"","director":"","address":"","bankAccount":""}),
        true,
    )
    .await?;
    Ok(Json(json!({"ok":true})))
}
