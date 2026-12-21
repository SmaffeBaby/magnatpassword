use std::{collections::HashSet, sync::LazyLock};

use axum::{
    Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    routing::{get, post, put},
};
use chrono::NaiveDate;
use regex::Regex;
use reqwest::Method;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    ApiResult, App, Error,
    auth::{Account, Admin},
    read,
};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/projects", get(list).post(create))
        .route("/api/projects/folders", get(folders).post(create_folder))
        .route("/api/projects/{id}", put(rename))
        .route("/api/projects/{id}/workspace", post(workspace))
        .route(
            "/api/projects/{id}/members",
            put(put_member).delete(remove_member),
        )
        .route("/api/projects/{id}/roles", put(save_role))
        .route("/api/projects/{id}/ownership", post(transfer))
        .route(
            "/api/projects/{id}/dashboard",
            get(get_dashboard).put(save_dashboard),
        )
        .route(
            "/api/admin/projects/access",
            get(access_list).put(grant_access),
        )
}

pub(crate) fn project_error(message: &str) -> Error {
    let catalog = [
        (
            "ACCESS_DENIED",
            StatusCode::FORBIDDEN,
            "Недостаточно прав для этого действия",
        ),
        (
            "PROJECT_NOT_FOUND",
            StatusCode::NOT_FOUND,
            "Проект не найден или недоступен",
        ),
        (
            "REVISION_CONFLICT",
            StatusCode::CONFLICT,
            "Проект изменился. Обновите данные и повторите действие.",
        ),
        (
            "OWNER_REQUIRED",
            StatusCode::BAD_REQUEST,
            "Права текущего владельца проекта защищены",
        ),
        (
            "PROJECT_TRANSFER_MEMBER_REQUIRED",
            StatusCode::BAD_REQUEST,
            "Владение можно передать участнику с доступом к проекту",
        ),
        (
            "PROJECT_BOARD_BUSY",
            StatusCode::CONFLICT,
            "Доска задач обновляется. Повторите передачу владения.",
        ),
        (
            "USER_NOT_ELIGIBLE",
            StatusCode::BAD_REQUEST,
            "Пользователь недоступен для добавления в проект",
        ),
        (
            "INVALID_PERMISSION",
            StatusCode::BAD_REQUEST,
            "Некорректные права участника",
        ),
        (
            "PROJECT_ROLE_NOT_FOUND",
            StatusCode::NOT_FOUND,
            "Роль проекта не найдена",
        ),
        (
            "PROJECT_ROLE_NAME_EXISTS",
            StatusCode::CONFLICT,
            "В проекте уже есть роль с таким названием",
        ),
        (
            "PROJECT_ROLE_ASSIGNED",
            StatusCode::CONFLICT,
            "Права участника определяются назначенной ролью",
        ),
        (
            "USER_NOT_FOUND",
            StatusCode::NOT_FOUND,
            "Пользователь не найден",
        ),
    ];
    catalog
        .iter()
        .find(|(code, _, _)| message.contains(code))
        .map_or_else(
            || Error::unavailable("Не удалось сохранить проект"),
            |(_, status, message)| Error(*status, message),
        )
}

#[derive(Deserialize)]
struct DatabaseError {
    message: String,
}

async fn result(request: reqwest::RequestBuilder) -> ApiResult<reqwest::Response> {
    let response = request.send().await.map_err(|_| project_error(""))?;
    if response.status().is_success() {
        return Ok(response);
    }
    let body = response.json::<DatabaseError>().await.ok();
    Err(project_error(
        body.as_ref().map_or("", |row| row.message.as_str()),
    ))
}

async fn rpc(app: &App, path: &str, body: Value) -> ApiResult<Value> {
    let response = result(app.request(Method::POST, path).json(&body)).await?;
    if response.status() == StatusCode::NO_CONTENT {
        return Ok(Value::Null);
    }
    response.json().await.map_err(|_| project_error(""))
}

fn project_id(value: &str) -> ApiResult<Uuid> {
    Uuid::parse_str(value)
        .ok()
        .filter(|id| id.to_string().eq_ignore_ascii_case(value))
        .ok_or(Error(StatusCode::BAD_REQUEST, "Некорректный проект"))
}

fn name(value: &str, limit: usize) -> ApiResult<&str> {
    let value = value.trim();
    if (1..=limit).contains(&value.encode_utf16().count()) {
        Ok(value)
    } else {
        Err(Error::invalid())
    }
}

fn positive(value: i32) -> ApiResult<i32> {
    if value > 0 {
        Ok(value)
    } else {
        Err(Error::invalid())
    }
}

fn body<T>(value: Result<Json<T>, JsonRejection>) -> ApiResult<T> {
    value.map(|Json(body)| body).map_err(|_| Error::invalid())
}

fn ok() -> Json<Value> {
    Json(json!({"ok": true}))
}

async fn mutate(
    app: &App,
    user: Account,
    action: &str,
    id: Uuid,
    revision: i32,
    payload: impl Serialize,
) -> ApiResult<()> {
    rpc(app, "/rest/v1/rpc/project_mutate", json!({
        "p_actor": user.id, "p_action": action, "p_id": id, "p_revision": revision, "p_payload": payload
    })).await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Name {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rename {
    name: String,
    revision: i32,
}

async fn list(State(app): State<App>, user: Account) -> ApiResult<Json<Vec<Value>>> {
    let rows: Option<Vec<Value>> = read(
        app.request(Method::POST, "/rest/v1/rpc/list_projects")
            .json(&json!({"p_actor": user.id})),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось загрузить проекты"))?;
    Ok(Json(rows.unwrap_or_default()))
}

async fn create(
    State(app): State<App>,
    user: Account,
    input: Result<Json<Name>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let input = body(input)?;
    let id = Uuid::new_v4();
    mutate(
        &app,
        user,
        "create",
        id,
        0,
        json!({"name": name(&input.name, 120)?}),
    )
    .await?;
    Ok(Json(json!({"id": id})))
}

async fn rename(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    input: Result<Json<Rename>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let id = project_id(&id)?;
    let input = body(input)?;
    mutate(
        &app,
        user,
        "rename",
        id,
        positive(input.revision)?,
        json!({"name": name(&input.name, 120)?}),
    )
    .await?;
    Ok(ok())
}

async fn workspace_rpc(
    app: &App,
    user: Account,
    id: Option<Uuid>,
    revision: i32,
    action: &str,
    data: Value,
) -> ApiResult<Json<Value>> {
    rpc(app, "/rest/v1/rpc/project_workspace_action", json!({
        "p_actor": user.id, "p_id": id, "p_revision": revision, "p_action": action, "p_data": data
    })).await.map(Json)
}

async fn folders(State(app): State<App>, user: Account) -> ApiResult<Json<Vec<Value>>> {
    let response = result(
        app.request(Method::GET, "/rest/v1/project_folders")
            .query(&[
                ("select", "id,name".into()),
                ("order", "name.asc".into()),
                ("user_id", format!("eq.{}", user.id)),
            ]),
    )
    .await?;
    Ok(Json(response.json().await.map_err(|_| project_error(""))?))
}

async fn create_folder(
    State(app): State<App>,
    user: Account,
    input: Result<Json<Name>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let input = body(input)?;
    workspace_rpc(
        &app,
        user,
        None,
        0,
        "folder",
        json!({"name": name(&input.name, 120)?}),
    )
    .await
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Executor,
    Observer,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Permission {
    Viewer,
    Editor,
    Hidden,
}

fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Sections {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    documents: Option<Permission>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    economy: Option<Permission>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    tasks: Option<Permission>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Member {
    Assign(AssignRole),
    Permission(MemberPermission),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AssignRole {
    user_id: Uuid,
    revision: i32,
    role_id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct MemberPermission {
    user_id: Uuid,
    #[serde(skip_serializing)]
    revision: i32,
    permission: Permission,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    sections: Option<Sections>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    kind: Option<Kind>,
}

async fn put_member(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    input: Result<Json<Member>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let id = project_id(&id)?;
    match body(input)? {
        Member::Assign(input) => {
            if !matches!(
                input.role_id.as_str(),
                "executor" | "observer" | "administrator"
            ) && project_id(&input.role_id).is_err()
            {
                return Err(Error::invalid());
            }
            mutate(
                &app,
                user,
                "assign_role",
                id,
                positive(input.revision)?,
                json!({"userId": input.user_id, "roleId": input.role_id}),
            )
            .await?;
        }
        Member::Permission(input) => {
            mutate(&app, user, "member", id, positive(input.revision)?, &input).await?
        }
    }
    Ok(ok())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Role {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    id: Option<Uuid>,
    name: String,
    permission: Permission,
    sections: Sections,
    #[serde(skip_serializing)]
    revision: i32,
}

async fn save_role(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    input: Result<Json<Role>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let id = project_id(&id)?;
    let mut role = body(input)?;
    role.name = name(&role.name, 80)?.to_owned();
    mutate(&app, user, "save_role", id, positive(role.revision)?, role).await?;
    Ok(ok())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Target {
    user_id: Uuid,
    revision: i32,
}

async fn remove_member(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    input: Result<Json<Target>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let id = project_id(&id)?;
    let input = body(input)?;
    mutate(
        &app,
        user,
        "remove_member",
        id,
        positive(input.revision)?,
        json!({"userId": input.user_id}),
    )
    .await?;
    Ok(ok())
}

async fn transfer(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    input: Result<Json<Target>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let id = project_id(&id)?;
    let input = body(input)?;
    rpc(&app, "/rest/v1/rpc/transfer_project_ownership", json!({
        "p_actor": user.id, "p_id": id, "p_revision": positive(input.revision)?, "p_target": input.user_id
    })).await?;
    Ok(ok())
}

#[derive(Deserialize)]
#[serde(tag = "action", deny_unknown_fields, rename_all = "lowercase")]
enum Workspace {
    Profile { revision: i32, data: ProjectProfile },
    Favorite { data: Favorite },
    Move { data: Move },
    Archive { revision: i32, data: Archive },
    Duplicate { revision: i32 },
    Delete { revision: i32 },
    Kind { revision: i32, data: MemberKind },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Favorite {
    favorite: bool,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Move {
    #[serde(deserialize_with = "Option::deserialize")]
    folder_id: Option<Uuid>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    archived: bool,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct MemberKind {
    user_id: Uuid,
    kind: Kind,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ProjectProfile {
    name: String,
    status: ProjectStatus,
    start_on: String,
    end_on: String,
    description: String,
    manager_id: String,
    avatar: String,
    #[serde(default)]
    archived: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum ProjectStatus {
    Planned,
    Active,
    Paused,
    Completed,
    Cancelled,
}

static AVATAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^data:image/(png|jpeg|webp);base64,[A-Za-z0-9+/=]+$").unwrap());

pub(crate) fn avatar(value: &mut Value) -> bool {
    value.as_str().is_some_and(|avatar| {
        avatar.len() <= 700000 && (avatar.is_empty() || AVATAR.is_match(avatar))
    })
}

fn date(value: &str) -> bool {
    value.is_empty()
        || (value.len() == 10
            && !value.starts_with("0000")
            && NaiveDate::parse_from_str(value, "%Y-%m-%d")
                .is_ok_and(|date| date.to_string() == value))
}

async fn workspace(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    input: Result<Json<Workspace>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let id = project_id(&id)?;
    let (action, revision, data) = match body(input)? {
        Workspace::Profile { revision, mut data } => {
            data.name = name(&data.name, 120)?.to_owned();
            if !date(&data.start_on)
                || !date(&data.end_on)
                || (!data.start_on.is_empty()
                    && !data.end_on.is_empty()
                    && data.start_on > data.end_on)
                || data.description.encode_utf16().count() > 20000
                || (!data.manager_id.is_empty() && project_id(&data.manager_id).is_err())
                || data.avatar.len() > 700000
                || (!data.avatar.is_empty() && !AVATAR.is_match(&data.avatar))
            {
                return Err(Error::invalid());
            }
            ("profile", positive(revision)?, json!(data))
        }
        Workspace::Favorite { data } => ("favorite", 0, json!(data)),
        Workspace::Move { data } => ("move", 0, json!(data)),
        Workspace::Archive { revision, data } => ("archive", positive(revision)?, json!(data)),
        Workspace::Duplicate { revision } => ("duplicate", positive(revision)?, json!({})),
        Workspace::Delete { revision } => ("delete", positive(revision)?, json!({})),
        Workspace::Kind { revision, data } => ("kind", positive(revision)?, json!(data)),
    };
    workspace_rpc(&app, user, Some(id), revision, action, data).await
}

#[derive(Deserialize, Serialize, Eq, PartialEq, Hash, Copy, Clone)]
#[serde(rename_all = "kebab-case")]
enum BlockKey {
    Info,
    Metrics,
    Stages,
    Relationships,
    Timeline,
    Counterparties,
    LegalEntities,
    Members,
}

const BLOCKS: [BlockKey; 8] = [
    BlockKey::Info,
    BlockKey::Metrics,
    BlockKey::Stages,
    BlockKey::Relationships,
    BlockKey::Timeline,
    BlockKey::Counterparties,
    BlockKey::LegalEntities,
    BlockKey::Members,
];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Block {
    key: BlockKey,
    visible: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Layout {
    blocks: Vec<Block>,
}

impl Layout {
    fn valid(&self) -> bool {
        self.blocks.len() == BLOCKS.len()
            && self
                .blocks
                .iter()
                .map(|block| block.key)
                .collect::<HashSet<_>>()
                .len()
                == BLOCKS.len()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DashboardInput {
    revision: i32,
    blocks: Vec<Block>,
}

#[derive(Deserialize)]
struct StoredDashboard {
    revision: i32,
    layout: Option<Layout>,
}

async fn dashboard(
    app: &App,
    user: Account,
    id: Uuid,
    revision: Option<i32>,
    layout: Option<Layout>,
) -> ApiResult<Json<Value>> {
    let result = rpc(
        app,
        "/rest/v1/rpc/project_dashboard",
        json!({
            "p_actor": user.id, "p_id": id, "p_revision": revision, "p_layout": layout
        }),
    )
    .await?;
    let stored: StoredDashboard = serde_json::from_value(result).map_err(|_| project_error(""))?;
    let layout = stored.layout.unwrap_or_else(|| Layout {
        blocks: BLOCKS.map(|key| Block { key, visible: true }).into(),
    });
    if !layout.valid() {
        return Err(project_error(""));
    }
    Ok(Json(
        json!({"revision": stored.revision, "blocks": layout.blocks}),
    ))
}

async fn get_dashboard(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    dashboard(&app, user, project_id(&id)?, None, None).await
}

async fn save_dashboard(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    input: Result<Json<DashboardInput>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let id = project_id(&id)?;
    let input = body(input)?;
    let layout = Layout {
        blocks: input.blocks,
    };
    if input.revision < 0 || !layout.valid() {
        return Err(Error::invalid());
    }
    dashboard(&app, user, id, Some(input.revision), Some(layout)).await
}

#[derive(Deserialize)]
struct ProfileFields {
    full_name: String,
    account_email: String,
}
#[derive(Deserialize)]
struct ProjectAccess {
    user_id: Uuid,
    granted_at: String,
    team_profiles: ProfileFields,
}

async fn access_list(State(app): State<App>, _: Admin) -> ApiResult<Json<Vec<Value>>> {
    let rows: Vec<ProjectAccess> =
        read(app.request(Method::GET, "/rest/v1/project_access").query(&[
            (
                "select",
                "user_id,granted_at,team_profiles!inner(full_name,account_email)",
            ),
            ("order", "granted_at.asc"),
            ("limit", "1000"),
        ]))
        .await
        .map_err(|_| Error::unavailable("Не удалось загрузить доступы к проектам"))?;
    Ok(Json(
        rows.into_iter()
            .map(|row| {
                json!({
                    "id": row.user_id, "fullName": row.team_profiles.full_name,
                    "email": row.team_profiles.account_email, "grantedAt": row.granted_at
                })
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Access {
    user_id: Uuid,
    enabled: bool,
}

async fn grant_access(
    State(app): State<App>,
    Admin(user): Admin,
    input: Result<Json<Access>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let input = body(input)?;
    if !input.enabled {
        return Err(Error(
            StatusCode::CONFLICT,
            "Раздел «Проекты» доступен всем. Права участников настраивает владелец внутри проекта.",
        ));
    }
    rpc(
        &app,
        "/rest/v1/rpc/set_project_access",
        json!({
            "p_actor": user.id, "p_user": input.user_id, "p_enabled": input.enabled
        }),
    )
    .await?;
    Ok(ok())
}
