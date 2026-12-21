use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State, multipart::MultipartRejection},
    http::StatusCode,
    response::Response,
    routing::{get, post},
};
use chrono::NaiveDate;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    ApiResult, App, Error,
    auth::Account,
    postgrest, project_documents as docs, projects, vault_data as vd,
    vaults::{Body, now, payload, rev},
};

const BUCKET: &str = "/storage/v1/object/project-inputs";

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route(
            "/api/projects/{id}/input-data",
            get(list).put(update).delete(remove),
        )
        .route("/api/projects/{id}/input-data/file", get(download))
        .route(
            "/api/projects/{id}/input-data/upload",
            post(upload).layer(DefaultBodyLimit::max(21_135_360)),
        )
}

pub(crate) struct Inputs {
    pub(crate) revision: i64,
    updated_at: Value,
    pub(crate) cards: Vec<Value>,
}
impl Inputs {
    fn response(self) -> Json<Value> {
        Json(json!({"revision":self.revision,"updatedAt":self.updated_at,"cards":self.cards}))
    }
    fn check(&self, revision: i64) -> ApiResult<()> {
        if self.revision != revision {
            return Err(Error(
                StatusCode::CONFLICT,
                "Входные данные изменились. Обновите страницу перед сохранением.",
            ));
        }
        Ok(())
    }
}

pub(crate) async fn load(app: &App, actor: Uuid, id: &str, write: bool) -> ApiResult<Inputs> {
    let project = docs::project_id(id)?;
    let result = postgrest::rpc(
        app,
        "project_input_data",
        json!({"p_actor":actor,"p_id":project}),
    )
    .await
    .map_err(|failure| projects::project_error(&failure.message))?;
    if write {
        let permission = postgrest::rpc(
            app,
            "project_section_permission",
            json!({"p_actor":actor,"p_id":project,"p_section":"economy"}),
        )
        .await
        .map_err(|failure| projects::project_error(&failure.message))?;
        if !vd::one_of(&permission, &["owner", "editor"]) {
            return Err(Error(
                StatusCode::FORBIDDEN,
                "Недостаточно прав для изменения входных данных",
            ));
        }
    }
    let failure = || Error::unavailable("Не удалось загрузить входные данные");
    let cards = if result["encryptedData"].is_null() {
        Vec::new()
    } else {
        let encrypted =
            serde_json::from_value(result["encryptedData"].clone()).map_err(|_| failure())?;
        let data: Value = app.open(encrypted, &format!("project-inputs:{project}"), 1)?;
        data["cards"].as_array().cloned().ok_or_else(failure)?
    };
    Ok(Inputs {
        revision: result["revision"].as_i64().ok_or_else(failure)?,
        updated_at: result["updatedAt"].clone(),
        cards,
    })
}

pub(crate) async fn save(
    app: &App,
    actor: Uuid,
    id: &str,
    current: Inputs,
    staged: Option<&str>,
) -> ApiResult<Json<Value>> {
    let data = json!({"cards":current.cards});
    if current.cards.len() > 500 || data["cards"].to_string().encode_utf16().count() > 4_000_000 {
        return Err(Error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Превышен объём карточек проекта",
        ));
    }
    let encrypted = app.seal(&data, &format!("project-inputs:{id}"), 1)?;
    let result = postgrest::rpc(
        app,
        "project_input_data",
        json!({"p_actor":actor,"p_id":id,"p_revision":current.revision,"p_data":encrypted}),
    )
    .await;
    match result {
        Ok(result) => Ok(Json(
            json!({"revision":result["revision"],"updatedAt":result["updatedAt"],"cards":current.cards}),
        )),
        Err(failure) => {
            if let Some(path) = staged.filter(|_| failure.rejected) {
                discard(app, &[path]).await;
            }
            Err(projects::project_error(&failure.message))
        }
    }
}

fn revision(value: &mut Value) -> bool {
    value
        .as_f64()
        .is_some_and(|n| n.fract() == 0.0 && (0.0..=i32::MAX as f64).contains(&n))
}

fn field(value: &mut Value) -> bool {
    if !vd::object(
        value,
        &[
            ("id", vd::uuid),
            ("label", |v| vd::trimmed(v, 1, 120)),
            ("type", |v| {
                vd::one_of(
                    v,
                    &["text", "multiline", "url", "date", "number", "checkbox"],
                )
            }),
            ("value", |v| vd::text(v, 0, 10000)),
        ],
        &[],
    ) {
        return false;
    }
    let text = value["value"].as_str().unwrap_or("");
    text.is_empty()
        || match value["type"].as_str().unwrap_or("") {
            "url" => {
                reqwest::Url::parse(text).is_ok_and(|url| {
                    matches!(url.scheme(), "http" | "https") && url.host().is_some()
                }) && text
                    .get(..7)
                    .is_some_and(|part| part.eq_ignore_ascii_case("http://"))
                    || (text
                        .get(..8)
                        .is_some_and(|part| part.eq_ignore_ascii_case("https://"))
                        && reqwest::Url::parse(text).is_ok_and(|url| url.host().is_some()))
            }
            "date" => {
                text.len() == 10
                    && !text.starts_with("0000")
                    && NaiveDate::parse_from_str(text, "%Y-%m-%d")
                        .is_ok_and(|date| date.to_string() == text)
            }
            "number" => {
                text.trim().is_empty()
                    || text.trim().parse::<f64>().is_ok_and(f64::is_finite)
                    || ["0x", "0o", "0b"]
                        .iter()
                        .zip([16, 8, 2])
                        .any(|(prefix, radix)| {
                            text.trim()
                                .to_ascii_lowercase()
                                .strip_prefix(prefix)
                                .is_some_and(|digits| u64::from_str_radix(digits, radix).is_ok())
                        })
            }
            "checkbox" => matches!(text, "true" | "false"),
            _ => true,
        }
}

async fn list(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(load(&app, user.id, &id, false).await?.response())
}

async fn update(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let mut current = load(&app, user.id, &id, true).await?;
    let input = vd::request(
        payload(body)?,
        &[
            ("revision", revision),
            ("id", vd::uuid),
            ("title", |v| vd::trimmed(v, 1, 160)),
            ("description", |v| vd::text(v, 0, 30000)),
            ("fields", |v| {
                vd::array(v, 0, 50, field) && docs::unique(v, "id")
            }),
        ],
        &[],
    )?;
    current.check(rev(&input["revision"]))?;
    let existing = current
        .cards
        .iter()
        .position(|card| card["id"] == input["id"]);
    let timestamp = now();
    let mut card = json!({"id":input["id"],"title":input["title"],"description":input["description"],"fields":input["fields"],"attachments":[],"createdAt":timestamp,"updatedAt":timestamp,"createdBy":user.id});
    if let Some(index) = existing {
        for key in ["attachments", "createdAt", "createdBy"] {
            card[key] = current.cards[index][key].clone();
        }
        current.cards[index] = card;
    } else {
        current.cards.insert(0, card);
    }
    save(&app, user.id, &id, current, None).await
}

async fn discard(app: &App, paths: &[&str]) {
    if !paths.is_empty() {
        let _ = app
            .request(Method::DELETE, BUCKET)
            .json(&json!({"prefixes":paths}))
            .send()
            .await;
    }
}
async fn remove(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let mut current = load(&app, user.id, &id, true).await?;
    let input = vd::request(
        payload(body)?,
        &[("revision", revision), ("id", vd::uuid)],
        &[("attachmentId", vd::uuid)],
    )?;
    current.check(rev(&input["revision"]))?;
    let index = current
        .cards
        .iter()
        .position(|card| card["id"] == input["id"])
        .ok_or(Error(StatusCode::NOT_FOUND, "Карточка не найдена"))?;
    let mut paths = Vec::new();
    if let Some(file) = input["attachmentId"].as_str() {
        let card = &mut current.cards[index];
        let files = card["attachments"]
            .as_array_mut()
            .ok_or_else(Error::invalid)?;
        files.retain(|row| {
            if row["id"] == file {
                paths.extend(row["path"].as_str().map(str::to_owned));
                false
            } else {
                true
            }
        });
        card["updatedAt"] = json!(now());
    } else {
        paths.extend(
            vd::values(&current.cards.remove(index), "attachments")
                .iter()
                .filter_map(|row| row["path"].as_str().map(str::to_owned)),
        );
    }
    let result = save(&app, user.id, &id, current, None).await?;
    discard(&app, &paths.iter().map(String::as_str).collect::<Vec<_>>()).await;
    Ok(result)
}

#[derive(Deserialize)]
struct FileQuery {
    file: Uuid,
}

async fn download(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    query: Result<Query<FileQuery>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<Response> {
    let current = load(&app, user.id, &id, false).await?;
    let Query(query) = query.map_err(|_| Error(StatusCode::BAD_REQUEST, "Некорректный файл"))?;
    let id = query.file.to_string();
    let file = current
        .cards
        .iter()
        .flat_map(|card| vd::values(card, "attachments"))
        .find(|file| file["id"] == id)
        .ok_or(Error(StatusCode::NOT_FOUND, "Файл не найден"))?;
    let path = file["path"].as_str().ok_or_else(Error::invalid)?;
    let mut url = reqwest::Url::parse("http://storage.invalid").unwrap();
    url.path_segments_mut()
        .map_err(|_| Error::invalid())?
        .extend(BUCKET.trim_start_matches('/').split('/'))
        .extend(path.split('/'));
    let response = app
        .request(Method::GET, url.path())
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error(StatusCode::NOT_FOUND, "Файл недоступен"))?;
    docs::attachment(file["name"].as_str().unwrap_or("file"), response)
}

async fn upload(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Json<Value>> {
    let mut current = load(&app, user.id, &id, true).await?;
    let form = docs::form(body).await?;
    let card_id = form
        .fields
        .get("cardId")
        .filter(|id| vd::uuid_text(id))
        .ok_or_else(Error::invalid)?;
    let revision = form
        .fields
        .get("revision")
        .and_then(|v| v.parse::<i64>().ok())
        .ok_or_else(Error::invalid)?;
    current.check(revision)?;
    let card = current
        .cards
        .iter_mut()
        .find(|row| row["id"] == *card_id)
        .ok_or(Error(StatusCode::NOT_FOUND, "Сначала сохраните карточку"))?;
    let files = card["attachments"]
        .as_array_mut()
        .ok_or_else(Error::invalid)?;
    if files.len() >= 50 {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "В одной карточке можно сохранить до 50 файлов",
        ));
    }
    let file = Uuid::new_v4();
    let path = format!("{id}/{card_id}/{file}");
    let timestamp = now();
    files.push(json!({"id":file,"path":path,"name":form.file_name,"type":form.media_type,"size":form.bytes.len(),"createdAt":timestamp}));
    card["updatedAt"] = json!(timestamp);
    // Validate the new state before staging the binary object.
    if current.cards.len() > 500
        || json!(current.cards).to_string().encode_utf16().count() > 4_000_000
    {
        return Err(Error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Превышен объём карточек проекта",
        ));
    }
    app.request(Method::POST, &format!("{BUCKET}/{path}"))
        .header("Content-Type", "application/octet-stream")
        .header("x-upsert", "false")
        .body(form.bytes)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::unavailable("Не удалось загрузить файл в хранилище"))?;
    save(&app, user.id, &id, current, Some(&path)).await
}
