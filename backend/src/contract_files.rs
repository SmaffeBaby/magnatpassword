use crate::{
    ApiResult, App, Error, auth::Account, postgrest, project_documents as docs, projects,
    vault_data as vd, vaults::now,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Multipart, Path, State, multipart::MultipartRejection},
    http::StatusCode,
    response::Response,
    routing::{get, post},
};
use reqwest::Method;
use serde_json::{Value, json};
use std::collections::HashSet;
use uuid::Uuid;

const PROJECT_BUCKET: &str = "/storage/v1/object/project-contracts";
const REGISTRY_BUCKET: &str = "/storage/v1/object/contract-register";
pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route(
            "/api/projects/{project}/contracts/{contract}/files",
            get(project_list),
        )
        .route(
            "/api/projects/{project}/contracts/{contract}/files/{file}",
            get(project_download).delete(project_delete),
        )
        .route(
            "/api/contract-register/{origin}/{contract}/files",
            get(registry_list),
        )
        .route(
            "/api/contract-register/{origin}/{contract}/files/{file}",
            get(registry_download).delete(registry_delete),
        )
        .merge(
            Router::new()
                .route(
                    "/api/projects/{project}/contracts/{contract}/files",
                    post(project_upload),
                )
                .route(
                    "/api/contract-register/{origin}/{contract}/files",
                    post(registry_upload),
                )
                .layer(DefaultBodyLimit::max(21_135_360)),
        )
}
pub(crate) fn registry_error(failure: postgrest::Failure) -> Error {
    let message = &failure.message;
    for (code, status, detail) in [
        (
            "ACCESS_DENIED",
            StatusCode::FORBIDDEN,
            "Нет прав на это действие в реестре договоров.",
        ),
        (
            "CONTRACT_NOT_FOUND",
            StatusCode::NOT_FOUND,
            "Договор не найден.",
        ),
        ("FILE_NOT_FOUND", StatusCode::NOT_FOUND, "Файл не найден."),
        (
            "FILE_LIMIT",
            StatusCode::BAD_REQUEST,
            "К договору можно прикрепить до 20 файлов.",
        ),
        (
            "REVISION_CONFLICT",
            StatusCode::CONFLICT,
            "Договор изменился. Обновите запись перед сохранением.",
        ),
    ] {
        if message.contains(code) {
            return Error(status, detail);
        }
    }
    Error::unavailable("Не удалось загрузить или сохранить реестр договоров.")
}
fn project_error(failure: postgrest::Failure) -> Error {
    if failure.message.contains("FILE_LIMIT") {
        Error(
            StatusCode::BAD_REQUEST,
            "К договору можно прикрепить до 20 файлов",
        )
    } else if failure.message.contains("FILE_NOT_FOUND") {
        Error(StatusCode::NOT_FOUND, "Файл не найден")
    } else {
        projects::project_error(&failure.message)
    }
}
fn check_id(value: &str) -> ApiResult<&str> {
    if vd::uuid_text(value) {
        Ok(value)
    } else {
        Err(Error(
            StatusCode::BAD_REQUEST,
            "Некорректный идентификатор.",
        ))
    }
}
fn origin(value: &str) -> ApiResult<&str> {
    if matches!(value, "project" | "standalone") {
        Ok(value)
    } else {
        Err(Error(
            StatusCode::BAD_REQUEST,
            "Некорректный источник договора.",
        ))
    }
}
fn context(project: Option<&str>, contract: &str, file: &str) -> String {
    match project {
        Some(project) => format!("contract-file:{project}:{contract}:{file}"),
        None => format!("registry-file:{contract}:{file}"),
    }
}
fn path(project: Option<&str>, contract: &str, file: &str) -> String {
    match project {
        Some(project) => format!("{project}/{contract}/{file}"),
        None => format!("{contract}/{file}"),
    }
}
fn bucket(project: Option<&str>) -> &'static str {
    if project.is_some() {
        PROJECT_BUCKET
    } else {
        REGISTRY_BUCKET
    }
}
fn decode(app: &App, project: Option<&str>, contract: &str, row: &Value) -> ApiResult<Value> {
    let id = row["id"]
        .as_str()
        .filter(|id| vd::uuid_text(id))
        .ok_or_else(Error::invalid)?;
    let mut metadata: Value = app.open(
        serde_json::from_value(row["encryptedData"].clone()).map_err(|_| Error::invalid())?,
        &context(project, contract, id),
        1,
    )?;
    metadata["id"] = row["id"].clone();
    Ok(metadata)
}
async fn project_rows(
    app: &App,
    user: Uuid,
    project: &str,
    contract: &str,
    write: bool,
) -> ApiResult<Vec<Value>> {
    docs::project_id(project)?;
    check_id(contract)?;
    let result = postgrest::rpc(
        app,
        "project_contract_files_access",
        json!({"p_actor":user,"p_project":project,"p_contract":contract,"p_write":write}),
    )
    .await
    .map_err(project_error)?;
    result
        .as_array()
        .ok_or_else(Error::invalid)?
        .iter()
        .map(|row| decode(app, Some(project), contract, row))
        .collect()
}
pub(crate) struct RegistryFiles {
    pub(crate) files: Vec<Value>,
    pub(crate) revision: Option<Value>,
}
pub(crate) async fn registry_rows(
    app: &App,
    user: Uuid,
    first_origin: &str,
    first_contract: &str,
    write: bool,
) -> ApiResult<RegistryFiles> {
    origin(first_origin)?;
    check_id(first_contract)?;
    let mut source = first_origin.to_owned();
    let mut contract = first_contract.to_owned();
    let mut seen = HashSet::new();
    let mut unique = HashSet::new();
    let mut files = Vec::new();
    let mut revision = None;
    loop {
        if seen.len() >= 10 || !seen.insert((source.clone(), contract.clone())) {
            return Err(Error(
                StatusCode::CONFLICT,
                "Связь договоров образует цикл или слишком длинную цепочку.",
            ));
        }
        let row = postgrest::rpc(
            app,
            "registry_contract_files_access",
            json!({"p_actor":user,"p_origin":source,"p_contract":contract,"p_write":write}),
        )
        .await
        .map_err(registry_error)?;
        if seen.len() == 1 {
            revision = row.get("revision").cloned();
        }
        let project = row["projectId"].as_str();
        for file in vd::values(&row, "files") {
            let id = file["id"].as_str().ok_or_else(Error::invalid)?;
            if unique.insert((source.clone(), contract.clone(), id.to_owned())) {
                let mut file = decode(app, project, &contract, file)?;
                file["origin"] = json!(source);
                file["contractId"] = json!(contract);
                if let Some(project) = project {
                    file["projectId"] = json!(project);
                }
                files.push(file);
            }
        }
        if write || source != "project" || row["contractData"].is_null() {
            break;
        }
        let data: Value = app.open(
            serde_json::from_value(row["contractData"].clone()).map_err(|_| Error::invalid())?,
            &format!(
                "project-contract:{}:{contract}",
                project.ok_or_else(Error::invalid)?
            ),
            1,
        )?;
        if data["registryRef"].is_null() {
            break;
        }
        source = origin(
            data["registryRef"]["origin"]
                .as_str()
                .ok_or_else(Error::invalid)?,
        )?
        .to_owned();
        contract = check_id(
            data["registryRef"]["id"]
                .as_str()
                .ok_or_else(Error::invalid)?,
        )?
        .to_owned();
    }
    Ok(RegistryFiles { files, revision })
}
async fn project_list(
    State(app): State<App>,
    user: Account,
    Path((project, contract)): Path<(String, String)>,
) -> ApiResult<Json<Vec<Value>>> {
    project_rows(&app, user.id, &project, &contract, false)
        .await
        .map(Json)
}
async fn registry_list(
    State(app): State<App>,
    user: Account,
    Path((origin, contract)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let current = registry_rows(&app, user.id, &origin, &contract, false).await?;
    let mut result = json!({"files":current.files});
    if let Some(revision) = current.revision {
        result["revision"] = revision;
    }
    Ok(Json(result))
}
fn find<'a>(files: &'a [Value], id: &str) -> ApiResult<&'a Value> {
    check_id(id)?;
    files
        .iter()
        .find(|row| row["id"] == id)
        .ok_or(Error(StatusCode::NOT_FOUND, "Файл не найден"))
}
async fn download(
    app: &App,
    project: Option<&str>,
    contract: &str,
    id: &str,
    name: &str,
) -> ApiResult<Response> {
    let path = path(project, contract, id);
    let response = app
        .request(Method::GET, &format!("{}/{path}", bucket(project)))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error(StatusCode::NOT_FOUND, "Файл недоступен"))?;
    docs::attachment(name, response)
}
async fn project_download(
    State(app): State<App>,
    user: Account,
    Path((project, contract, id)): Path<(String, String, String)>,
) -> ApiResult<Response> {
    let files = project_rows(&app, user.id, &project, &contract, false).await?;
    let file = find(&files, &id)?;
    download(
        &app,
        Some(&project),
        &contract,
        &id,
        file["name"].as_str().unwrap_or("file"),
    )
    .await
}
async fn registry_download(
    State(app): State<App>,
    user: Account,
    Path((origin, contract, id)): Path<(String, String, String)>,
) -> ApiResult<Response> {
    let current = registry_rows(&app, user.id, &origin, &contract, false).await?;
    let file = find(&current.files, &id)?;
    download(
        &app,
        file["projectId"].as_str(),
        file["contractId"].as_str().ok_or_else(Error::invalid)?,
        &id,
        file["name"].as_str().unwrap_or("file"),
    )
    .await
}
async fn discard(app: &App, project: Option<&str>, contract: &str, id: &str) {
    let _ = app
        .request(Method::DELETE, bucket(project))
        .json(&json!({"prefixes":[path(project,contract,id)]}))
        .send()
        .await;
}
async fn project_delete(
    State(app): State<App>,
    user: Account,
    Path((project, contract, id)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    find(
        &project_rows(&app, user.id, &project, &contract, true).await?,
        &id,
    )?;
    postgrest::rpc(&app,"project_contract_files_access",json!({"p_actor":user.id,"p_project":project,"p_contract":contract,"p_write":true,"p_file":id,"p_delete":true})).await.map_err(project_error)?;
    discard(&app, Some(&project), &contract, &id).await;
    Ok(Json(json!({"ok":true})))
}
async fn registry_delete(
    State(app): State<App>,
    user: Account,
    Path((origin, contract, id)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    find(
        &registry_rows(&app, user.id, &origin, &contract, true)
            .await?
            .files,
        &id,
    )?;
    let result=postgrest::rpc(&app,"registry_contract_files_access",json!({"p_actor":user.id,"p_origin":"standalone","p_contract":contract,"p_write":true,"p_file":id,"p_delete":true})).await.map_err(registry_error)?;
    discard(&app, None, &contract, &id).await;
    Ok(Json(json!({"revision":result["revision"]})))
}
fn group(form: &docs::Upload) -> ApiResult<&str> {
    let kind = form.fields.get("kind").map_or("contract", String::as_str);
    if matches!(kind, "contract" | "supplement") {
        Ok(kind)
    } else {
        Err(Error(
            StatusCode::BAD_REQUEST,
            "Некорректная группа файлов.",
        ))
    }
}
fn metadata(id: &str, kind: &str, form: &docs::Upload) -> Value {
    json!({"id":id,"kind":kind,"name":form.file_name,"size":form.bytes.len(),"type":docs::truncated(&form.media_type,120),"createdAt":now()})
}
struct UploadContext<'a> {
    app: &'a App,
    actor: Uuid,
    project: Option<&'a str>,
    contract: &'a str,
    id: &'a str,
}
impl UploadContext<'_> {
    async fn save(&self, form: docs::Upload, metadata: &Value) -> ApiResult<Value> {
        let Self {
            app,
            actor,
            project,
            contract,
            id,
        } = *self;
        let encrypted = app.seal(metadata, &context(project, contract, id), 1)?;
        let path = path(project, contract, id);
        app.request(Method::POST, &format!("{}/{path}", bucket(project)))
            .header("Content-Type", "application/octet-stream")
            .header("x-upsert", "false")
            .body(form.bytes)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| Error::unavailable("Не удалось загрузить файл договора"))?;
        let (function, args) = if let Some(project) = project {
            (
                "project_contract_files_access",
                json!({"p_actor":actor,"p_project":project,"p_contract":contract,"p_write":true,"p_file":id,"p_data":encrypted}),
            )
        } else {
            (
                "registry_contract_files_access",
                json!({"p_actor":actor,"p_origin":"standalone","p_contract":contract,"p_write":true,"p_file":id,"p_data":encrypted}),
            )
        };
        match postgrest::rpc(app, function, args).await {
            Ok(value) => Ok(value),
            Err(failure) => {
                if failure.rejected {
                    discard(app, project, contract, id).await;
                }
                Err(if project.is_some() {
                    project_error(failure)
                } else {
                    registry_error(failure)
                })
            }
        }
    }
}
async fn project_upload(
    State(app): State<App>,
    user: Account,
    Path((project, contract)): Path<(String, String)>,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Json<Value>> {
    if project_rows(&app, user.id, &project, &contract, true)
        .await?
        .len()
        >= 20
    {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "К договору можно прикрепить до 20 файлов",
        ));
    }
    let form = docs::form(body).await?;
    let id = Uuid::new_v4().to_string();
    let metadata = metadata(&id, group(&form)?, &form);
    UploadContext {
        app: &app,
        actor: user.id,
        project: Some(&project),
        contract: &contract,
        id: &id,
    }
    .save(form, &metadata)
    .await?;
    Ok(Json(metadata))
}
async fn registry_upload(
    State(app): State<App>,
    user: Account,
    Path((origin, contract)): Path<(String, String)>,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Json<Value>> {
    let current = registry_rows(&app, user.id, &origin, &contract, true).await?;
    let form = docs::form(body).await?;
    let id = form
        .fields
        .get("fileId")
        .filter(|id| vd::uuid_text(id))
        .ok_or(Error(StatusCode::BAD_REQUEST, "Выберите непустой файл."))?
        .clone();
    let kind = group(&form)?;
    if let Some(existing) = current.files.iter().find(|row| row["id"] == id) {
        if existing["kind"].as_str().unwrap_or("contract") != kind {
            return Err(Error(
                StatusCode::CONFLICT,
                "Этот файл уже загружен в другую группу.",
            ));
        }
        return Ok(Json(json!({"file":existing,"revision":current.revision})));
    }
    if current.files.len() >= 20 {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "К договору можно прикрепить до 20 файлов.",
        ));
    }
    let metadata = metadata(&id, kind, &form);
    let result = UploadContext {
        app: &app,
        actor: user.id,
        project: None,
        contract: &contract,
        id: &id,
    }
    .save(form, &metadata)
    .await?;
    Ok(Json(json!({"file":metadata,"revision":result["revision"]})))
}
