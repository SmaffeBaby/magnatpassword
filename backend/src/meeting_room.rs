mod ews;
use std::collections::{HashMap, HashSet};

use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, Multipart, Path, Query, State, multipart::MultipartRejection,
        rejection::QueryRejection,
    },
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use chrono::{NaiveDate, NaiveTime};
use reqwest::{Method, RequestBuilder};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{ApiResult, App, Error, auth::Account, read, team, vault_data as vd, vaults::in_list};

const TABLE: &str = "/rest/v1/meeting_room_bookings";
const COLUMNS: &str = "id,creator_id,booking_date,starts_at,ends_at,title,notes,participant_ids,attachment_name,revision";
const MAX_FILE: usize = 10 * 1024 * 1024;

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/meeting-room", get(list))
        .route(
            "/api/meeting-room/EWS/Exchange.asmx",
            post(ews::calendar).layer(DefaultBodyLimit::max(65536)),
        )
        .route("/api/meeting-room/{id}", get(detail).delete(remove))
        .route("/api/meeting-room/{id}/file", get(file))
        .merge(
            Router::new()
                .route("/api/meeting-room", post(create))
                .route("/api/meeting-room/{id}", put(update))
                .layer(DefaultBodyLimit::max(10_616_832)),
        )
}

fn id(value: &str) -> ApiResult<Uuid> {
    value
        .parse()
        .map_err(|_| Error(StatusCode::BAD_REQUEST, "Некорректный номер брони."))
}
fn valid_date(value: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .filter(|date| value.len() == 10 && !value.starts_with("0000") && date.to_string() == value)
}
fn time(value: &str) -> bool {
    value.len() == 5
        && NaiveTime::parse_from_str(value, "%H:%M")
            .is_ok_and(|time| time.format("%H:%M").to_string() == value)
}
#[derive(Deserialize)]
struct Booking {
    id: Uuid,
    creator_id: Option<Uuid>,
    booking_date: String,
    starts_at: String,
    ends_at: String,
    title: String,
    notes: String,
    participant_ids: Vec<Uuid>,
    attachment_name: Option<String>,
    revision: i32,
}
#[derive(Deserialize)]
struct Person {
    user_id: Uuid,
    full_name: String,
    account_email: String,
    avatar_path: Option<String>,
}
async fn people(
    app: &App,
    actor: Uuid,
    ids: impl IntoIterator<Item = Uuid>,
    avatars: bool,
) -> ApiResult<HashMap<Uuid, Value>> {
    let ids: Vec<_> = ids
        .into_iter()
        .collect::<HashSet<_>>()
        .into_iter()
        .map(|id| id.to_string())
        .collect();
    let mut rows: Vec<Person> = Vec::new();
    for chunk in ids.chunks(100) {
        let page: Vec<Person> = read(app.request(Method::GET, "/rest/v1/team_profiles").query(&[
            (
                "select",
                "user_id,full_name,account_email,avatar_path".into(),
            ),
            ("or", format!("(is_hidden.eq.false,user_id.eq.{actor})")),
            ("user_id", in_list(chunk)),
        ]))
        .await
        .map_err(|_| Error::unavailable("Не удалось загрузить участников."))?;
        rows.extend(page);
    }
    let urls = if avatars {
        team::avatar_urls(
            app,
            actor,
            rows.iter()
                .filter_map(|row| row.avatar_path.as_deref())
                .collect(),
        )
        .await
    } else {
        HashMap::new()
    };
    Ok(rows.into_iter().map(|row|{
        let mut person=json!({"id":row.user_id,"name":if row.full_name.is_empty(){row.account_email}else{row.full_name}});
        if let Some(url)=row.avatar_path.and_then(|path|urls.get(&path)){
            person["avatarUrl"]=json!(url);
        }
        (row.user_id,person)
    }).collect())
}
async fn serialize(app: &App, actor: Uuid, rows: Vec<Booking>) -> ApiResult<Vec<Value>> {
    let persons = people(
        app,
        actor,
        rows.iter().flat_map(|row| {
            row.creator_id
                .into_iter()
                .chain(row.participant_ids.iter().copied())
        }),
        true,
    )
    .await?;
    Ok(rows.into_iter().map(|row|{
        let own=row.creator_id==Some(actor);
        json!({"id":row.id,"date":row.booking_date,"start":row.starts_at.get(..5).unwrap_or_default(),"end":row.ends_at.get(..5).unwrap_or_default(),
            "title":row.title,"notes":row.notes,"organizer":row.creator_id.and_then(|id|persons.get(&id)),
            "participants":row.participant_ids.iter().filter_map(|id|persons.get(id)).collect::<Vec<_>>(),
            "attachmentName":row.attachment_name,"canDelete":own,"canEdit":own,"revision":row.revision})
    }).collect())
}
#[derive(Deserialize)]
struct Range {
    from: String,
    to: String,
}
async fn list(
    State(app): State<App>,
    user: Account,
    query: Result<Query<Range>, QueryRejection>,
) -> ApiResult<Json<Vec<Value>>> {
    let invalid = || Error(StatusCode::BAD_REQUEST, "Выберите период до 62 дней.");
    let Query(query) = query.map_err(|_| invalid())?;
    let (from, to) = (
        valid_date(&query.from).ok_or_else(invalid)?,
        valid_date(&query.to).ok_or_else(invalid)?,
    );
    if !(0..=61).contains(&(to - from).num_days()) {
        return Err(invalid());
    }
    let mut rows: Vec<Booking> = Vec::new();
    loop {
        let mut request = app.request(Method::GET, TABLE).query(&[
            ("select", COLUMNS.to_owned()),
            ("booking_date", format!("gte.{from}")),
            ("booking_date", format!("lte.{to}")),
            ("order", "booking_date.asc,starts_at.asc".into()),
            ("limit", "500".into()),
        ]);
        if let Some(row) = rows.last() {
            request = request.query(&[(
                "or",
                format!(
                    "(booking_date.gt.{},and(booking_date.eq.{},starts_at.gt.{}))",
                    row.booking_date, row.booking_date, row.starts_at
                ),
            )]);
        }
        let page: Vec<Booking> = read(request)
            .await
            .map_err(|_| Error::unavailable("Не удалось загрузить расписание."))?;
        let done = page.len() < 500;
        rows.extend(page);
        if done {
            break;
        }
    }
    Ok(Json(serialize(&app, user.id, rows).await?))
}
async fn detail(
    State(app): State<App>,
    user: Account,
    Path(value): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = id(&value)?;
    let rows: Vec<Booking> = read(
        app.request(Method::GET, TABLE)
            .query(&[("select", COLUMNS.to_owned()), ("id", format!("eq.{id}"))]),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось загрузить бронь."))?;
    serialize(&app, user.id, rows)
        .await?
        .pop()
        .map(Json)
        .ok_or(Error(StatusCode::NOT_FOUND, "Бронь не найдена."))
}

async fn mutation(request: RequestBuilder, message: &'static str) -> ApiResult<Vec<Value>> {
    let response = request
        .header("Prefer", "return=representation")
        .send()
        .await
        .map_err(|_| Error::unavailable(message))?;
    if !response.status().is_success() {
        let problem = response.json::<Value>().await.unwrap_or_default();
        return Err(if problem["code"] == "23P01" {
            Error(StatusCode::CONFLICT, "Переговорная уже занята в это время.")
        } else {
            Error::unavailable(message)
        });
    }
    response
        .json()
        .await
        .map_err(|_| Error::unavailable(message))
}

async fn form(
    app: &App,
    actor: Uuid,
    body: Result<Multipart, MultipartRejection>,
    previous: &[Uuid],
) -> ApiResult<(Value, Option<i64>)> {
    let invalid = || Error(StatusCode::BAD_REQUEST, "Некорректные данные брони.");
    let mut body = body.map_err(|_| invalid())?;
    let mut booking = None;
    let mut file = None;
    while let Some(field) = body
        .next_field()
        .await
        .map_err(|error| Error(error.status(), "Некорректные данные брони."))?
    {
        match field.name() {
            Some("booking") if field.file_name().is_none() && booking.is_none() => {
                let bytes = field.bytes().await.map_err(|_| invalid())?;
                booking = Some(serde_json::from_slice::<Value>(&bytes).map_err(|_| invalid())?);
            }
            Some("file") if file.is_none() => {
                let name = field
                    .file_name()
                    .filter(|name| !name.is_empty())
                    .ok_or(Error(StatusCode::BAD_REQUEST, "Выберите непустой файл."))?
                    .to_owned();
                let bytes = field
                    .bytes()
                    .await
                    .map_err(|error| Error(error.status(), "Некорректный файл"))?;
                if bytes.is_empty() {
                    return Err(Error(StatusCode::BAD_REQUEST, "Выберите непустой файл."));
                }
                if bytes.len() > MAX_FILE {
                    return Err(Error(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "Максимальный размер файла — 10 МБ.",
                    ));
                }
                file = Some((name, bytes));
            }
            _ => {}
        }
    }
    let input = vd::request(
        booking.ok_or_else(invalid)?,
        &[
            ("date", |value| {
                value.as_str().and_then(valid_date).is_some()
            }),
            ("start", |value| value.is_string()),
            ("end", |value| value.is_string()),
            ("title", |value| vd::trimmed(value, 1, 120)),
            ("notes", |value| vd::trimmed(value, 0, 4000)),
            ("participantIds", |value| vd::array(value, 0, 25, vd::uuid)),
        ],
        &[
            ("revision", |value| {
                value
                    .as_f64()
                    .is_some_and(|n| n.fract() == 0.0 && (1.0..=2147483646.0).contains(&n))
            }),
            ("removeAttachment", |value| value.is_boolean()),
        ],
    )
    .map_err(|_| {
        Error(
            StatusCode::BAD_REQUEST,
            "Проверьте тему, дату и участников брони.",
        )
    })?;
    let (start, end) = (
        input["start"].as_str().unwrap(),
        input["end"].as_str().unwrap(),
    );
    if !time(start) || !time(end) || start < "10:00" || start >= end || end > "19:00" {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Укажите время начала и окончания в пределах 10:00–19:00.",
        ));
    }
    let mut seen = HashSet::new();
    let mut ids: Vec<Uuid> = vd::values(&input, "participantIds")
        .iter()
        .filter_map(|v| v.as_str().and_then(|id| id.parse::<Uuid>().ok()))
        .filter(|id| seen.insert(*id))
        .collect();
    let persons = people(
        app,
        actor,
        ids.iter().copied().chain(previous.iter().copied()),
        false,
    )
    .await?;
    if ids.iter().any(|id| !persons.contains_key(id)) {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Кто-то из участников недоступен. Проверьте список.",
        ));
    }
    ids.extend(
        previous
            .iter()
            .copied()
            .filter(|id| !persons.contains_key(id) && seen.insert(*id)),
    );
    if ids.len() > 25 {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "К брони можно добавить до 25 участников.",
        ));
    }
    let mut values = json!({"booking_date":input["date"],"starts_at":start,"ends_at":end,"title":input["title"],"notes":input["notes"],"participant_ids":ids});
    if let Some((name, bytes)) = file {
        let name = crate::project_documents::truncated(
            &name.replace(
                |ch: char| ch <= '\u{001f}' || matches!(ch, '\u{007f}' | '/' | '\\'),
                "_",
            ),
            240,
        );
        let mut hex = String::with_capacity(2 + bytes.len() * 2);
        hex.push_str("\\x");
        use std::fmt::Write;
        for byte in bytes {
            let _ = write!(hex, "{byte:02x}");
        }
        values["attachment_name"] = json!(name);
        values["attachment"] = json!(hex);
    } else if input["removeAttachment"] == true {
        values["attachment_name"] = Value::Null;
        values["attachment"] = Value::Null;
    }
    Ok((values, input["revision"].as_f64().map(|n| n as i64)))
}

async fn create(
    State(app): State<App>,
    user: Account,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let (mut values, _) = form(&app, user.id, body, &[]).await?;
    values["creator_id"] = json!(user.id);
    let mut rows = mutation(
        app.request(Method::POST, TABLE)
            .query(&[("select", "id")])
            .json(&values),
        "Не удалось создать бронь.",
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(
            rows.pop()
                .ok_or_else(|| Error::unavailable("Не удалось создать бронь."))?,
        ),
    ))
}
#[derive(Deserialize)]
struct Current {
    participant_ids: Vec<Uuid>,
}
async fn update(
    State(app): State<App>,
    user: Account,
    Path(value): Path<String>,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Json<Value>> {
    let id = id(&value)?;
    let filter = [
        ("id", format!("eq.{id}")),
        ("creator_id", format!("eq.{}", user.id)),
    ];
    let rows: Vec<Current> = read(
        app.request(Method::GET, TABLE)
            .query(&filter)
            .query(&[("select", "participant_ids")]),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось загрузить бронь."))?;
    let current = rows.first().ok_or(Error(
        StatusCode::NOT_FOUND,
        "Бронь отсутствует или вы не её автор.",
    ))?;
    let (mut values, revision) = form(&app, user.id, body, &current.participant_ids).await?;
    let revision = revision.ok_or(Error(StatusCode::BAD_REQUEST, "Обновите данные брони."))?;
    values["revision"] = json!(revision + 1);
    let mut rows = mutation(
        app.request(Method::PATCH, TABLE)
            .query(&filter)
            .query(&[
                ("revision", format!("eq.{revision}")),
                ("select", "id".into()),
            ])
            .json(&values),
        "Не удалось сохранить бронь.",
    )
    .await?;
    rows.pop().map(Json).ok_or(Error(
        StatusCode::CONFLICT,
        "Бронь уже изменилась. Откройте её заново.",
    ))
}
async fn remove(
    State(app): State<App>,
    user: Account,
    Path(value): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = id(&value)?;
    let mut rows = mutation(
        app.request(Method::DELETE, TABLE).query(&[
            ("id", format!("eq.{id}")),
            ("creator_id", format!("eq.{}", user.id)),
            ("select", "id".into()),
        ]),
        "Не удалось удалить бронь.",
    )
    .await?;
    rows.pop().map(Json).ok_or(Error(
        StatusCode::NOT_FOUND,
        "Бронь отсутствует или вы не её автор.",
    ))
}
async fn file(
    State(app): State<App>,
    _: Account,
    Path(value): Path<String>,
) -> ApiResult<Response> {
    let id = id(&value)?;
    let rows: Vec<Value> = read(app.request(Method::GET, TABLE).query(&[
        ("id", format!("eq.{id}")),
        ("select", "attachment_name,attachment".into()),
    ]))
    .await
    .map_err(|_| Error::unavailable("Не удалось загрузить файл."))?;
    let missing = || Error(StatusCode::NOT_FOUND, "Файл не найден.");
    let row = rows.first().ok_or_else(missing)?;
    let name = row["attachment_name"]
        .as_str()
        .filter(|name| !name.is_empty())
        .ok_or_else(missing)?;
    let hex = row["attachment"]
        .as_str()
        .and_then(|value| value.strip_prefix("\\x"))
        .ok_or_else(missing)?;
    let failure = || Error::unavailable("Не удалось загрузить файл.");
    if hex.len() % 2 != 0 || hex.len() > 2 * MAX_FILE || !hex.is_ascii() {
        return Err(failure());
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|pos| u8::from_str_radix(&hex[pos..pos + 2], 16).map_err(|_| failure()))
        .collect::<ApiResult<Vec<_>>>()?;
    let disposition = format!(
        "attachment; filename*=UTF-8''{}",
        percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC)
    );
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CONTENT_DISPOSITION, &disposition),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}
