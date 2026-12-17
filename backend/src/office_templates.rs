use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    ApiResult, App, Error,
    auth::Account,
    project_documents as docs, vault_data as vd,
    vaults::{Body, payload},
};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/office/blank", get(blank))
        .route("/api/projects/{id}/documents/create", post(create))
}

fn template(kind: &str) -> ApiResult<(&'static str, &'static [u8])> {
    match kind {
        "wordcraft" => Ok(("docx", include_bytes!("templates/blank.docx"))),
        "pdfcraft" => Ok(("pdf", include_bytes!("templates/blank.pdf"))),
        "gridcraft" => Ok(("xlsx", include_bytes!("templates/blank.xlsx"))),
        "deckcraft" => Ok(("pptx", include_bytes!("templates/blank.pptx"))),
        "photocraft" => Ok(("png", include_bytes!("templates/blank.png"))),
        _ => Err(Error(StatusCode::BAD_REQUEST, "Выберите редактор")),
    }
}

#[derive(Deserialize)]
struct Kind {
    kind: String,
}

async fn blank(_: Account, query: Result<Query<Kind>, QueryRejection>) -> ApiResult<Response> {
    let Query(query) = query.map_err(|_| Error(StatusCode::BAD_REQUEST, "Выберите редактор"))?;
    let (_, bytes) = template(&query.kind)?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response())
}

async fn create(
    State(app): State<App>,
    user: Account,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let project = docs::project_id(&project)?;
    docs::rows(&app, user.id, project, None).await?;
    let input = vd::request(
        payload(body)?,
        &[
            ("kind", |value| {
                value.as_str().is_some_and(|kind| template(kind).is_ok())
            }),
            ("name", docs::file_name),
            ("folderId", |value| value.is_null() || vd::uuid(value)),
        ],
        &[],
    )?;
    docs::permission(&app, user.id, project, "Нет прав на создание файлов").await?;
    let (extension, bytes) = template(input["kind"].as_str().ok_or_else(Error::invalid)?)?;
    let mut name = input["name"]
        .as_str()
        .ok_or_else(Error::invalid)?
        .to_owned();
    let suffix = format!(".{extension}");
    if !name.to_ascii_lowercase().ends_with(&suffix) {
        name.push_str(&suffix);
    }
    if name.encode_utf16().count() > 240 {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Название файла слишком длинное",
        ));
    }
    let metadata = docs::Metadata {
        name,
        description: String::new(),
        tags: Vec::new(),
        size: bytes.len(),
        media_type: "application/octet-stream".into(),
    };
    docs::store(
        &app,
        user.id,
        project,
        &Uuid::new_v4().to_string(),
        (metadata, Bytes::from_static(bytes)),
        0,
        json!({"folderId":input["folderId"]}),
    )
    .await
}
