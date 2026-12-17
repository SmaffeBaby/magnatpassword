use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State, multipart::MultipartRejection},
    http::{HeaderValue, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    ApiResult, App, Error,
    auth::Account,
    kaban, postgrest, project_documents as docs, read, vault_data as vd,
    vaults::{Body, now, payload, rev},
};

const BUCKET: &str = "/storage/v1/object/kaban-files";

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/kaban/tasks/{id}/copy", post(copy))
        .route("/api/kaban/tasks/{id}/files", get(list))
        .route(
            "/api/kaban/tasks/{id}/files/{file}",
            get(download).delete(remove),
        )
        .merge(
            Router::new()
                .route("/api/kaban/tasks/{id}/files", post(upload))
                .layer(DefaultBodyLimit::max(21_135_360)),
        )
}

fn context(task: &str, file: &str) -> String {
    format!("kaban-file:{task}:{file}")
}

fn decoded(app: &App, task: &str, row: &Value) -> ApiResult<Value> {
    let file = row["id"].as_str().ok_or_else(|| kaban::error(""))?;
    kaban::id(file)?;
    let value =
        serde_json::from_value(row["encrypted_data"].clone()).map_err(|_| kaban::error(""))?;
    let mut metadata: Value = app.open(value, &context(task, file), 1)?;
    metadata["id"] = row["id"].clone();
    Ok(metadata)
}

async fn files(app: &App, actor: Uuid, task: &str, write: bool) -> ApiResult<Vec<Value>> {
    let rows = kaban::rpc(
        app,
        actor,
        "kaban_files_access",
        json!({"p_task":task,"p_write":write}),
    )
    .await?;
    rows.as_array()
        .ok_or_else(|| kaban::error(""))?
        .iter()
        .map(|row| decoded(app, task, row))
        .collect()
}

async fn list(
    State(app): State<App>,
    user: Account,
    Path(task): Path<String>,
) -> ApiResult<Json<Vec<Value>>> {
    files(&app, user.id, kaban::id(&task)?, false)
        .await
        .map(Json)
}

#[derive(Deserialize)]
struct Preview {
    preview: Option<String>,
}

async fn download(
    State(app): State<App>,
    user: Account,
    Path((task, file)): Path<(String, String)>,
    Query(query): Query<Preview>,
) -> ApiResult<Response> {
    let task = kaban::id(&task)?;
    let file = kaban::id(&file)?;
    let metadata = files(&app, user.id, task, false)
        .await?
        .into_iter()
        .find(|row| row["id"] == file)
        .ok_or(Error(StatusCode::NOT_FOUND, "Файл не найден."))?;
    let response = app
        .request(Method::GET, &format!("{BUCKET}/{task}/{file}"))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error(StatusCode::NOT_FOUND, "Файл недоступен."))?;
    let name = metadata["name"].as_str().ok_or_else(|| kaban::error(""))?;
    let mut response = docs::attachment(name, response)?;
    if query.preview.as_deref() == Some("1")
        && let Some(media @ ("image/png" | "image/jpeg" | "image/webp" | "image/gif")) =
            metadata["type"].as_str()
    {
        let disposition = format!(
            "inline; filename*=UTF-8''{}",
            percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC)
        );
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_str(media).map_err(|_| kaban::error(""))?,
        );
        response.headers_mut().insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_str(&disposition).map_err(|_| kaban::error(""))?,
        );
    }
    Ok(response)
}

async fn discard(app: &App, files: &[String]) {
    if !files.is_empty() {
        let _ = app
            .request(Method::DELETE, BUCKET)
            .json(&json!({"prefixes":files}))
            .send()
            .await;
    }
}

async fn remove(
    State(app): State<App>,
    user: Account,
    Path((task, file)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let (task, file) = (kaban::id(&task)?, kaban::id(&file)?);
    kaban::rpc(
        &app,
        user.id,
        "kaban_files_access",
        json!({"p_task":task,"p_write":true,"p_file":file,"p_delete":true}),
    )
    .await?;
    discard(&app, &[format!("{task}/{file}")]).await;
    Ok(Json(json!({"ok":true})))
}

fn media(data: &[u8]) -> &'static str {
    if data.len() >= 24 && data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if data.len() >= 4 && data.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if data.len() >= 16 && data.starts_with(b"RIFF") && &data[8..12] == b"WEBP" {
        "image/webp"
    } else if data.len() >= 13 && (data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) {
        "image/gif"
    } else {
        "application/octet-stream"
    }
}

async fn upload(
    State(app): State<App>,
    user: Account,
    Path(task): Path<String>,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Json<Value>> {
    let task = kaban::id(&task)?;
    if files(&app, user.id, task, true).await?.len() >= 20 {
        return Err(kaban::error("FILE_LIMIT"));
    }
    let form = docs::form(body).await?;
    let mut block = None;
    if let Some(value) = form.fields.get("blockId") {
        if !vd::uuid_text(value) {
            return Err(Error(
                StatusCode::BAD_REQUEST,
                "Некорректное поле вложений.",
            ));
        }
        let row = kaban::rpc(
            &app,
            user.id,
            "kaban_task_access",
            json!({"p_task":task,"p_write":true}),
        )
        .await?;
        let data = kaban::task_data(&app, &row)?;
        if !vd::values(&data, "blocks")
            .iter()
            .any(|block| block["id"] == *value && block["type"] == "files")
        {
            return Err(Error(
                StatusCode::CONFLICT,
                "Поле вложений изменилось. Обновите задачу.",
            ));
        }
        block = Some(value);
    }
    let file = Uuid::new_v4().to_string();
    let path = format!("{task}/{file}");
    let mut metadata = json!({"id":file,"name":form.file_name,"type":media(&form.bytes),"size":form.bytes.len(),"createdAt":now()});
    if let Some(block) = block {
        metadata["blockId"] = json!(block);
    }
    let encrypted = app.seal(&metadata, &context(task, &file), 1)?;
    app.request(Method::POST, &format!("{BUCKET}/{path}"))
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header("x-upsert", "false")
        .body(form.bytes)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::unavailable("Не удалось загрузить файл."))?;
    let result = postgrest::rpc(
        &app,
        "kaban_files_access",
        json!({
            "p_actor":user.id,"p_task":task,"p_write":true,"p_file":file,"p_data":encrypted
        }),
    )
    .await;
    if let Err(failure) = result {
        if failure.rejected {
            discard(&app, &[path]).await;
        }
        return Err(kaban::error(&failure.message));
    }
    Ok(Json(metadata))
}

async fn copy(
    State(app): State<App>,
    user: Account,
    Path(task): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let task = kaban::id(&task)?;
    let input = vd::request(
        payload(body)?,
        &[
            ("boardId", vd::uuid),
            ("revision", vd::revision),
            ("categoryId", |value| vd::text(value, 1, 128)),
        ],
        &[],
    )?;
    let board = &input["boardId"];
    let category = &input["categoryId"];
    let revision = rev(&input["revision"]);
    let access = kaban::rpc(
        &app,
        user.id,
        "kaban_task_access",
        json!({
            "p_task":task,"p_write":true,"p_board":board
        }),
    )
    .await?;
    if access["revision"].as_i64() != Some(revision) {
        return Err(kaban::error("REVISION_CONFLICT"));
    }
    let stages = postgrest::rpc(
        &app,
        "kaban_category_stages",
        json!({"p_board":board,"p_category":category}),
    )
    .await
    .map_err(|failure| kaban::error(&failure.message))?;
    let stages = stages
        .as_array()
        .ok_or_else(|| kaban::error("INVALID_CATEGORY"))?;
    let stage = stages
        .iter()
        .find(|stage| stage["done"] == false)
        .or_else(|| stages.first())
        .ok_or_else(|| kaban::error("INVALID_STAGE"))?;
    let mut participants = Vec::new();
    for participant in vd::values(&access, "participant_ids") {
        let allowed = kaban::rpc(
            &app,
            participant
                .as_str()
                .and_then(|id| id.parse().ok())
                .ok_or_else(|| kaban::error(""))?,
            "kaban_location_allowed",
            json!({"p_board":board,"p_categories":[category]}),
        )
        .await?;
        if allowed == true {
            participants.push(participant);
        }
    }
    let rows: Vec<Value> = read(
        app.request(Method::GET, "/rest/v1/kaban_files")
            .query(&[("select", "*".into()), ("task_id", format!("eq.{task}"))]),
    )
    .await
    .map_err(|_| kaban::error(""))?;
    let next = Uuid::new_v4().to_string();
    let encrypted = app.seal(
        &kaban::task_data(&app, &access)?,
        &format!("kaban-task:{next}"),
        1,
    )?;
    let mut pending = Vec::new();
    for row in rows {
        let mut metadata = decoded(&app, task, &row)?;
        let file = Uuid::new_v4().to_string();
        metadata["id"] = json!(file);
        metadata["createdAt"] = json!(now());
        let sealed = app.seal(&metadata, &context(&next, &file), 1)?;
        let source = row["id"].as_str().ok_or_else(|| kaban::error(""))?;
        pending.push((format!("{task}/{source}"),format!("{next}/{file}"),json!({
            "id":file,"sourceId":source,"sourceEncrypted":row["encrypted_data"],"encryptedData":sealed
        })));
    }
    let mut staged = Vec::new();
    let mut files = Vec::new();
    for (from, to, metadata) in pending {
        let result = app
            .request(Method::POST, "/storage/v1/object/copy")
            .json(&json!({"bucketId":"kaban-files","sourceKey":from,"destinationKey":to}))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status);
        staged.push(to);
        if result.is_err() {
            discard(&app, &staged).await;
            return Err(Error::unavailable(
                "Не удалось скопировать вложения задачи.",
            ));
        }
        files.push(metadata);
    }
    if let Err(failure)=postgrest::rpc(&app,"kaban_copy_task",json!({
        "p_actor":user.id,"p_source":board,"p_task":task,"p_revision":revision,"p_new":next,
        "p_payload":{"stageId":stage["id"],"categoryIds":[category],"participantIds":participants,"closerIds":[],"encryptedData":encrypted},
        "p_files":files,
    })).await {
        if failure.rejected {
            discard(&app,&staged).await;
        }
        return Err(kaban::error(&failure.message));
    }
    Ok(Json(json!({"id":next})))
}
