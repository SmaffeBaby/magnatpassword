use crate::{
    ApiResult, App, Error, auth::Account, contract_files, kaban, postgrest,
    project_documents as docs, project_inputs as inputs, vault_data as vd,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Multipart, Query, State, multipart::MultipartRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub(crate) fn routes() -> Router<App> {
    Router::new().route(
        "/api/office/file",
        get(get_file)
            .put(put_file)
            .layer(DefaultBodyLimit::max(21_135_360)),
    )
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Source {
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    record_id: Option<Uuid>,
    file_id: Uuid,
}
fn source(raw: &str) -> ApiResult<Source> {
    let error = || Error(StatusCode::BAD_REQUEST, "Некорректный источник файла");
    let s: Source = serde_json::from_str(raw).map_err(|_| error())?;
    if !matches!(
        s.kind.as_str(),
        "document" | "input" | "task" | "contract" | "registry"
    ) || (matches!(s.kind.as_str(), "document" | "input" | "contract") && s.project_id.is_none())
        || (matches!(s.kind.as_str(), "task" | "contract" | "registry") && s.record_id.is_none())
    {
        return Err(error());
    }
    Ok(s)
}
struct Current {
    file: Value,
    bucket: &'static str,
    path: String,
    token: String,
    expected: Value,
    inputs: Option<inputs::Inputs>,
    card: Option<usize>,
}
fn missing() -> Error {
    Error(StatusCode::NOT_FOUND, "Файл не найден или недоступен")
}
fn conflict() -> Error {
    Error(StatusCode::CONFLICT, "Файл изменился. Откройте его заново.")
}
fn encryption(s: &Source, id: Uuid) -> String {
    match s.kind.as_str() {
        "task" => format!("kaban-file:{}:{id}", s.record_id.unwrap()),
        "contract" => format!(
            "contract-file:{}:{}:{id}",
            s.project_id.unwrap(),
            s.record_id.unwrap()
        ),
        _ => format!("registry-file:{}:{id}", s.record_id.unwrap()),
    }
}
async fn current(app: &App, actor: Uuid, s: &Source, write: bool) -> ApiResult<Current> {
    let project = s.project_id.map(|x| x.to_string()).unwrap_or_default();
    let record = s.record_id.map(|x| x.to_string()).unwrap_or_default();
    let id = s.file_id.to_string();
    let mut revision = Value::Null;
    let mut expected = Value::Null;
    let mut input_state = None;
    let mut card = None;
    let (file, bucket, path) = match s.kind.as_str() {
        "document" => {
            let row = docs::one(app, actor, &project, &id).await?;
            if write && !matches!(row.permission.as_str(), "owner" | "editor") {
                return Err(Error(StatusCode::FORBIDDEN, "Нет прав на изменение файла"));
            }
            let file = row.serialize(app, &project)?;
            (file, "project-documents", row.path)
        }
        "input" => {
            let state = inputs::load(app, actor, &project, write).await?;
            let (index, file) = state
                .cards
                .iter()
                .enumerate()
                .find_map(|(i, c)| {
                    vd::values(c, "attachments")
                        .iter()
                        .find(|f| f["id"] == id)
                        .map(|f| (i, f.clone()))
                })
                .ok_or_else(missing)?;
            let path = file["path"].as_str().ok_or_else(missing)?.to_owned();
            revision = json!(state.revision);
            card = Some(index);
            input_state = Some(state);
            (file, "project-inputs", path)
        }
        kind => {
            let (rows,bucket,path,key)=match kind{
          "task"=>(kaban::rpc(app,actor,"kaban_files_access",json!({"p_task":record,"p_write":write})).await?,"kaban-files",format!("{record}/{id}"),"encrypted_data"),
          "contract"=>(postgrest::rpc(app,"project_contract_files_access",json!({"p_actor":actor,"p_project":project,"p_contract":record,"p_write":write})).await.map_err(|f|crate::projects::project_error(&f.message))?,"project-contracts",format!("{project}/{record}/{id}"),"encryptedData"),
          _=>{let result=postgrest::rpc(app,"registry_contract_files_access",json!({"p_actor":actor,"p_origin":"standalone","p_contract":record,"p_write":write})).await.map_err(contract_files::registry_error)?;revision=result.get("revision").cloned().unwrap_or(Value::Null);(result["files"].clone(),"contract-register",format!("{record}/{id}"),"encryptedData")}
        };
            let row = rows
                .as_array()
                .and_then(|rows| rows.iter().find(|r| r["id"] == id))
                .ok_or_else(missing)?;
            expected = row[key].clone();
            let mut file: Value = app.open(
                serde_json::from_value(expected.clone()).map_err(|_| missing())?,
                &encryption(s, s.file_id),
                1,
            )?;
            file["id"] = json!(id);
            if kind == "registry" {
                file["origin"] = json!("standalone");
                file["contractId"] = json!(record);
            }
            (file, bucket, path)
        }
    };
    let token = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(s, &file, &revision)).map_err(|_| Error::invalid())?)
    );
    Ok(Current {
        file,
        bucket,
        path,
        token,
        expected,
        inputs: input_state,
        card,
    })
}
async fn info(app: &App, actor: Uuid, s: &Source) -> ApiResult<Response> {
    let read = current(app, actor, s, false).await?;
    let can_edit = match current(app, actor, s, true).await {
        Ok(_) => true,
        Err(e) if matches!(e.0, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND) => false,
        Err(e) => return Err(e),
    };
    Ok(([(header::CACHE_CONTROL,"private, no-store")],Json(json!({"source":s,"name":read.file["name"],"type":read.file["type"],"size":read.file["size"],"token":read.token,"canEdit":can_edit}))).into_response())
}
#[derive(Deserialize)]
struct Params {
    source: String,
    content: Option<String>,
    token: Option<String>,
}
fn storage(bucket: &str, path: &str) -> ApiResult<String> {
    let mut url = reqwest::Url::parse("http://storage.invalid").unwrap();
    {
        let mut segments = url.path_segments_mut().unwrap();
        segments.extend(["storage", "v1", "object", bucket]);
        for part in path.split('/') {
            if part.is_empty() || matches!(part, "." | "..") {
                return Err(missing());
            }
            segments.push(part);
        }
    }
    Ok(url.path().into())
}
async fn get_file(
    State(app): State<App>,
    user: Account,
    Query(q): Query<Params>,
) -> ApiResult<Response> {
    let s = source(&q.source)?;
    if q.content.as_deref() != Some("1") {
        return info(&app, user.id, &s).await;
    }
    let read = current(&app, user.id, &s, false).await?;
    if q.token.as_deref() != Some(&read.token) {
        return Err(conflict());
    };
    let bytes = docs::collected(
        app.request(Method::GET, &storage(read.bucket, &read.path)?)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| missing())?,
    )
    .await?;
    Ok((
        [
            (header::CACHE_CONTROL, "private, no-store"),
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}
async fn discard(app: &App, bucket: &str, path: &str) {
    let _ = app
        .request(Method::DELETE, &format!("/storage/v1/object/{bucket}"))
        .json(&json!({"prefixes":[path]}))
        .send()
        .await;
}
async fn put_file(
    State(app): State<App>,
    user: Account,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Response> {
    let form = docs::form(body).await?;
    let mut s = source(form.fields.get("source").ok_or_else(Error::invalid)?)?;
    let mut read = current(&app, user.id, &s, true).await?;
    if form.fields.get("token") != Some(&read.token) {
        return Err(conflict());
    };
    if s.kind == "document" {
        let project = s.project_id.unwrap().to_string();
        let id = s.file_id.to_string();
        let mut metadata:docs::Metadata=serde_json::from_value(json!({"name":form.file_name,"type":form.media_type,"size":form.bytes.len(),"description":read.file["description"],"tags":read.file["tags"]})).map_err(|_|Error::invalid())?;
        metadata.size = form.bytes.len();
        let _ = docs::store(
            &app,
            user.id,
            &project,
            &id,
            (metadata, form.bytes),
            read.file["revision"].as_i64().ok_or_else(Error::invalid)?,
            json!({}),
        )
        .await?;
        return info(&app, user.id, &s).await;
    }
    let new_id = Uuid::new_v4();
    let mut metadata = read.file.clone();
    metadata["id"] = json!(new_id);
    metadata["name"] = json!(form.file_name);
    metadata["type"] = json!(form.media_type);
    metadata["size"] = json!(form.bytes.len());
    metadata["createdAt"] = json!(chrono::Utc::now().to_rfc3339());
    let path = match s.kind.as_str() {
        "input" => format!(
            "{}/{}/{new_id}",
            s.project_id.unwrap(),
            read.inputs.as_ref().unwrap().cards[read.card.unwrap()]["id"]
                .as_str()
                .ok_or_else(Error::invalid)?
        ),
        "contract" => format!(
            "{}/{}/{new_id}",
            s.project_id.unwrap(),
            s.record_id.unwrap()
        ),
        _ => format!("{}/{new_id}", s.record_id.unwrap()),
    };
    app.request(Method::POST, &storage(read.bucket, &path)?)
        .header("Content-Type", "application/octet-stream")
        .body(form.bytes)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::unavailable("Не удалось сохранить файл в хранилище"))?;
    if let Some(mut state) = read.inputs.take() {
        let card = &mut state.cards[read.card.unwrap()];
        card["updatedAt"] = metadata["createdAt"].clone();
        metadata["path"] = json!(path);
        let files = card["attachments"]
            .as_array_mut()
            .ok_or_else(Error::invalid)?;
        let file = files
            .iter_mut()
            .find(|f| f["id"] == json!(s.file_id))
            .ok_or_else(missing)?;
        *file = metadata;
        let _ = inputs::save(
            &app,
            user.id,
            &s.project_id.unwrap().to_string(),
            state,
            Some(&path),
        )
        .await?;
    } else {
        let encrypted = app.seal(&metadata, &encryption(&s, new_id), 1)?;
        if let Err(err)=postgrest::rpc(&app,"office_attachment_replace",json!({"p_actor":user.id,"p_kind":s.kind,"p_project":s.project_id,"p_record":s.record_id,"p_file":s.file_id,"p_expected":read.expected,"p_new_file":new_id,"p_data":encrypted})).await{if err.rejected{discard(&app,read.bucket,&path).await;}return Err(docs::error(&err.message));}
    }
    discard(&app, read.bucket, &read.path).await;
    s.file_id = new_id;
    info(&app, user.id, &s).await
}
