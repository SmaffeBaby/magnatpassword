use std::collections::{HashMap, HashSet};

use axum::{
    Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    routing::get,
};
use chrono::Utc;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    ApiResult, App, Error, auth::Account, brand::EMAIL, crypto::Encrypted, read, vault_data as vd,
};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/shared-vaults", get(list).post(create))
        .route(
            "/api/shared-vaults/{id}",
            axum::routing::patch(rename).put(save),
        )
        .route(
            "/api/shared-vaults/{id}/members",
            axum::routing::post(invite).put(permissions).delete(revoke),
        )
        .route("/api/workspace", get(workspace))
}

pub(crate) const GROUPS: &str = "/rest/v1/shared_vaults";
const MEMBERS: &str = "/rest/v1/shared_vault_members";

#[derive(Clone, Copy, PartialEq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Role {
    Viewer,
    Member,
    Manager,
}

#[derive(Deserialize)]
pub(crate) struct Grant {
    pub(crate) vault_id: String,
    pub(crate) category_ids: Option<Vec<String>>,
    pub(crate) access_token: String,
    pub(crate) member_role: Role,
}

#[derive(Deserialize)]
pub(crate) struct Group {
    pub(crate) id: String,
    pub(crate) name: String,
    owner_id: String,
    pub(crate) revision: i32,
    pub(crate) key_epoch: i64,
    encrypted_data: Encrypted,
}

impl Group {
    pub(crate) fn decode(&self, app: &App) -> ApiResult<Value> {
        let failure = || Error::unavailable("Не удалось расшифровать общее хранилище");
        let mut data = app
            .open(self.encrypted_data.clone(), &self.id, self.key_epoch)
            .map_err(|_| failure())?;
        if !vd::validate(&mut data) {
            return Err(failure());
        }
        vd::remove_defaults(&mut data);
        Ok(data)
    }
}

pub(crate) fn now() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub(crate) fn id(value: &str) -> ApiResult<&str> {
    if vd::uuid_text(value) {
        Ok(value)
    } else {
        Err(Error(StatusCode::BAD_REQUEST, "Некорректное хранилище"))
    }
}

pub(crate) fn in_list<I, S>(values: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let ids = values
        .into_iter()
        .map(|value| value.as_ref().to_owned())
        .collect::<Vec<_>>()
        .join(",");
    format!("in.({ids})")
}

pub(crate) async fn grants(app: &App, user: Uuid) -> ApiResult<Vec<Grant>> {
    read(app.request(Method::GET, MEMBERS).query(&[
        (
            "select",
            "vault_id,category_ids,access_token,member_role".into(),
        ),
        ("user_id", format!("eq.{user}")),
    ]))
    .await
    .map_err(|_| Error::unavailable("Не удалось проверить доступ к категориям"))
}

pub(crate) async fn groups(app: &App, grants: &[Grant], order: bool) -> ApiResult<Vec<Group>> {
    if grants.is_empty() {
        return Ok(vec![]);
    }
    let request = app
        .request(Method::GET, GROUPS)
        .query(&[("id", in_list(grants.iter().map(|grant| &grant.vault_id)))]);
    let request = if order {
        request.query(&[("order", "name.asc")])
    } else {
        request
    };
    read(request)
        .await
        .map_err(|_| Error::unavailable("Не удалось загрузить общие хранилища"))
}

pub(crate) async fn load_access(app: &App, user: Uuid) -> ApiResult<Vec<Grant>> {
    let mut access = grants(app, user).await?;
    let restricted: Vec<_> = access
        .iter()
        .filter(|grant| grant.category_ids.is_some())
        .map(|g| &g.vault_id)
        .collect();
    if restricted.is_empty() {
        return Ok(access);
    }
    let restricted: Vec<Group> = read(
        app.request(Method::GET, GROUPS)
            .query(&[("id", in_list(restricted))]),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось проверить категории хранилища"))?;
    let indexed: HashMap<_, _> = restricted
        .iter()
        .map(|row| (row.id.as_str(), row))
        .collect();
    for grant in &mut access {
        if let Some(categories) = &mut grant.category_ids {
            let data = indexed
                .get(grant.vault_id.as_str())
                .map(|group| group.decode(app))
                .transpose()?;
            categories.retain(|id| {
                data.as_ref().is_some_and(|data| {
                    vd::values(data, "categories")
                        .iter()
                        .any(|cat| cat["id"] == *id)
                })
            });
        }
    }
    Ok(access)
}

async fn member(app: &App, user: Uuid, vault: &str) -> ApiResult<(Grant, Group)> {
    let grant: Vec<Grant> = read(app.request(Method::GET, MEMBERS).query(&[
        (
            "select",
            "vault_id,category_ids,access_token,member_role".into(),
        ),
        ("user_id", format!("eq.{user}")),
        ("vault_id", format!("eq.{vault}")),
    ]))
    .await
    .map_err(|_| Error::unavailable("Не удалось проверить доступ"))?;
    let grant = grant
        .into_iter()
        .next()
        .ok_or(Error(StatusCode::FORBIDDEN, "Нет доступа к хранилищу"))?;
    let rows: Vec<Group> = read(
        app.request(Method::GET, GROUPS)
            .query(&[("id", format!("eq.{vault}"))]),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось загрузить хранилище"))?;
    let group = rows
        .into_iter()
        .next()
        .ok_or_else(|| Error::unavailable("Не удалось загрузить хранилище"))?;
    Ok((grant, group))
}

pub(crate) async fn mutate(
    app: &App,
    user: Uuid,
    action: &str,
    vault: &str,
    revision: i64,
    data: Value,
) -> ApiResult<Json<Value>> {
    let failure = || Error::unavailable("Не удалось сохранить общее хранилище");
    let response = app.request(Method::POST, "/rest/v1/rpc/shared_vault_mutate").json(&json!({
        "p_actor": user, "p_action": action, "p_id": vault, "p_revision": revision, "p_payload": data
    })).send().await.map_err(|_| failure())?;
    if response.status().is_success() {
        return Ok(Json(json!({"ok": true})));
    }
    let error = response.json::<Value>().await.unwrap_or_default();
    let message = error["message"].as_str().unwrap_or_default();
    let known = [
        (
            "ACCESS_DENIED",
            StatusCode::FORBIDDEN,
            "Нет доступа к хранилищу",
        ),
        (
            "REVISION_CONFLICT",
            StatusCode::CONFLICT,
            "Хранилище изменилось. Обновите данные и повторите действие.",
        ),
        (
            "USER_NOT_FOUND",
            StatusCode::NOT_FOUND,
            "Пользователь с таким email не зарегистрирован",
        ),
        (
            "ALREADY_MEMBER",
            StatusCode::CONFLICT,
            "Пользователь уже имеет доступ",
        ),
        (
            "OWNER_REQUIRED",
            StatusCode::BAD_REQUEST,
            "Нельзя удалить владельца хранилища",
        ),
    ];
    Err(known
        .into_iter()
        .find(|(code, _, _)| message.contains(code))
        .map(|(_, status, message)| Error(status, message))
        .unwrap_or_else(failure))
}

pub(crate) type Body = Result<Json<Value>, JsonRejection>;

pub(crate) fn payload(body: Body) -> ApiResult<Value> {
    body.map(|Json(value)| value).map_err(|_| Error::invalid())
}
pub(crate) fn rev(value: &Value) -> i64 {
    value.as_f64().unwrap() as i64
}

async fn create(State(app): State<App>, user: Account, body: Body) -> ApiResult<Json<Value>> {
    let input = vd::request(payload(body)?, &[("name", |v| vd::trimmed(v, 1, 80))], &[])?;
    let id = Uuid::new_v4().to_string();
    let data = app.seal(
        &json!({"version": 1, "entries": [], "categories": []}),
        &id,
        1,
    )?;
    let _ = mutate(
        &app,
        user.id,
        "create",
        &id,
        0,
        json!({"name": input["name"], "encryptedData": data}),
    )
    .await?;
    Ok(Json(json!({"id": id})))
}

async fn rename(
    State(app): State<App>,
    user: Account,
    Path(vault): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (_, group) = member(&app, user.id, id(&vault)?).await?;
    let input = vd::request(
        payload(body)?,
        &[
            ("revision", vd::revision),
            ("name", |v| vd::trimmed(v, 1, 80)),
        ],
        &[],
    )?;
    mutate(
        &app,
        user.id,
        "rename",
        &group.id,
        rev(&input["revision"]),
        json!({"name": input["name"]}),
    )
    .await
}

async fn save(
    State(app): State<App>,
    user: Account,
    Path(vault): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (grant, group) = member(&app, user.id, id(&vault)?).await?;
    if grant.member_role == Role::Viewer {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Наблюдатель не может изменять карточки",
        ));
    }
    let mut input = vd::request(
        payload(body)?,
        &[("revision", vd::revision), ("data", vd::validate)],
        &[],
    )?;
    let data = vd::merge(
        &group.decode(&app)?,
        input["data"].take(),
        grant.category_ids.as_deref(),
    )?;
    let sealed = app.seal(&data, &group.id, group.key_epoch)?;
    mutate(
        &app,
        user.id,
        "save",
        &group.id,
        rev(&input["revision"]),
        json!({"encryptedData": sealed, "accessToken": grant.access_token}),
    )
    .await
}

async fn manager(
    app: &App,
    user: Uuid,
    group: &Group,
    grant: &Grant,
    target: Option<&str>,
    next: Option<&str>,
) -> ApiResult<()> {
    let actor = user.to_string();
    if group.owner_id == actor {
        return Ok(());
    }
    if grant.member_role != Role::Manager
        || next == Some("manager")
        || target == Some(&group.owner_id)
        || target == Some(&actor)
    {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Недостаточно прав для управления участниками",
        ));
    }
    if let Some(target) = target {
        #[derive(Deserialize)]
        struct Target {
            member_role: Role,
        }
        let rows: Vec<Target> = read(app.request(Method::GET, MEMBERS).query(&[
            ("select", "member_role".into()),
            ("vault_id", format!("eq.{}", group.id)),
            ("user_id", format!("eq.{target}")),
        ]))
        .await
        .map_err(|_| {
            Error(
                StatusCode::FORBIDDEN,
                "Права администратора меняет владелец",
            )
        })?;
        if rows
            .first()
            .is_none_or(|row| row.member_role == Role::Manager)
        {
            return Err(Error(
                StatusCode::FORBIDDEN,
                "Права администратора меняет владелец",
            ));
        }
    }
    Ok(())
}

fn role(value: &mut Value) -> bool {
    vd::one_of(value, &["viewer", "member", "manager"])
}

fn verify_categories(categories: &Value, data: &Value) -> ApiResult<()> {
    if categories.as_array().is_some_and(|ids| {
        ids.iter().any(|id| {
            !vd::values(data, "categories")
                .iter()
                .any(|cat| cat["id"] == *id)
        })
    }) {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Выберите существующие категории",
        ));
    }
    Ok(())
}

async fn invite(
    State(app): State<App>,
    user: Account,
    Path(vault): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (grant, group) = member(&app, user.id, id(&vault)?).await?;
    let input = vd::request(
        payload(body)?,
        &[("revision", vd::revision)],
        &[
            ("email", |v| {
                v.as_str()
                    .is_some_and(|s| s.len() <= 254 && EMAIL.is_match(s))
            }),
            ("userId", vd::uuid),
            ("role", role),
            ("categoryIds", vd::category_ids),
        ],
    )?;
    let role = input["role"].as_str().unwrap_or("member");
    manager(&app, user.id, &group, &grant, None, Some(role)).await?;
    let email = if let Some(target) = input["userId"].as_str() {
        #[derive(Deserialize)]
        struct Profile {
            account_email: String,
        }
        let rows: Vec<Profile> = read(app.request(Method::GET, "/rest/v1/team_profiles").query(&[
            ("select", "account_email".into()),
            ("user_id", format!("eq.{target}")),
        ]))
        .await
        .map_err(|_| Error(StatusCode::NOT_FOUND, "Участник не найден"))?;
        rows.into_iter()
            .next()
            .ok_or(Error(StatusCode::NOT_FOUND, "Участник не найден"))?
            .account_email
    } else {
        input["email"]
            .as_str()
            .ok_or(Error(StatusCode::BAD_REQUEST, "Выберите участника"))?
            .to_owned()
    };
    let categories = if role == "manager" {
        Value::Null
    } else {
        input["categoryIds"].clone()
    };
    if categories
        .as_array()
        .is_some_and(|values| !values.is_empty())
    {
        verify_categories(&categories, &group.decode(&app)?)?;
    }
    mutate(
        &app,
        user.id,
        "invite",
        &group.id,
        rev(&input["revision"]),
        json!({"email": email, "role": role, "categoryIds": categories}),
    )
    .await
}

async fn permissions(
    State(app): State<App>,
    user: Account,
    Path(vault): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (grant, group) = member(&app, user.id, id(&vault)?).await?;
    let input = vd::request(
        payload(body)?,
        &[
            ("revision", vd::revision),
            ("userId", vd::uuid),
            ("categoryIds", vd::category_ids),
        ],
        &[("role", role)],
    )?;
    let target = input["userId"].as_str().unwrap();
    let role = input["role"].as_str().unwrap_or("member");
    manager(&app, user.id, &group, &grant, Some(target), Some(role)).await?;
    if target == group.owner_id {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Владелец всегда имеет доступ ко всем категориям",
        ));
    }
    verify_categories(&input["categoryIds"], &group.decode(&app)?)?;
    let categories = if role == "manager" {
        None
    } else {
        input["categoryIds"].as_array().map(|ids| {
            let mut seen = HashSet::new();
            ids.iter()
                .filter_map(Value::as_str)
                .filter(|id| seen.insert(*id))
                .collect::<Vec<_>>()
        })
    };
    mutate(
        &app,
        user.id,
        "permissions",
        &group.id,
        rev(&input["revision"]),
        json!({"userId": target, "role": role, "categoryIds": categories}),
    )
    .await
}

async fn revoke(
    State(app): State<App>,
    user: Account,
    Path(vault): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (grant, group) = member(&app, user.id, id(&vault)?).await?;
    let input = vd::request(
        payload(body)?,
        &[("revision", vd::revision), ("userId", vd::uuid)],
        &[],
    )?;
    manager(
        &app,
        user.id,
        &group,
        &grant,
        input["userId"].as_str(),
        None,
    )
    .await?;
    if input["userId"]
        .as_str()
        .is_some_and(|id| id.eq_ignore_ascii_case(&group.owner_id))
    {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Нельзя удалить владельца хранилища",
        ));
    }
    let encrypted = app.seal(&group.decode(&app)?, &group.id, group.key_epoch + 1)?;
    mutate(
        &app,
        user.id,
        "revoke",
        &group.id,
        rev(&input["revision"]),
        json!({"userId": input["userId"], "encryptedData": encrypted}),
    )
    .await
}

#[derive(Deserialize)]
struct Member {
    vault_id: String,
    user_id: String,
    member_role: Role,
    full_name: String,
    category_ids: Option<Vec<String>>,
    email: String,
    brand: String,
}

async fn memberships(
    app: &App,
    user: Uuid,
    restrict_stale: bool,
) -> ApiResult<(Vec<Value>, Vec<Grant>)> {
    let mut access = grants(app, user)
        .await
        .map_err(|_| Error::unavailable("Не удалось загрузить общие хранилища"))?;
    if access.is_empty() {
        return Ok((vec![], access));
    }
    let directory = read::<Vec<Member>>(
        app.request(Method::POST, "/rest/v1/rpc/shared_vault_directory")
            .json(&json!({"p_actor": user})),
    );
    let (rows, directory) = tokio::join!(groups(app, &access, true), directory);
    let members =
        directory.map_err(|_| Error::unavailable("Не удалось загрузить участников хранилищ"))?;
    let mut output = Vec::new();
    for group in rows? {
        let Some(grant) = access.iter_mut().find(|grant| grant.vault_id == group.id) else {
            continue;
        };
        let data = group.decode(app)?;
        if restrict_stale && let Some(categories) = &mut grant.category_ids {
            categories.retain(|id| {
                vd::values(&data, "categories")
                    .iter()
                    .any(|cat| cat["id"] == *id)
            });
        }
        let people: Vec<_> = members.iter().filter(|row| row.vault_id == group.id).map(|row| json!({
            "userId": row.user_id, "role": row.member_role, "fullName": row.full_name, "categoryIds": row.category_ids, "email": row.email, "brand": row.brand
        })).collect();
        output.push(json!({
            "id": group.id, "name": group.name, "ownerId": group.owner_id, "revision": group.revision,
            "categoryIds": grant.category_ids, "role": grant.member_role,
            "canEdit": grant.member_role != Role::Viewer,
            "canManageMembers": group.owner_id == user.to_string() || grant.member_role == Role::Manager,
            "canManageStructure": grant.category_ids.is_none() && grant.member_role != Role::Viewer,
            "data": vd::restrict(&data, grant.category_ids.as_deref()), "members": people
        }));
    }
    Ok((output, access))
}

async fn list(State(app): State<App>, user: Account) -> ApiResult<Json<Vec<Value>>> {
    Ok(Json(memberships(&app, user.id, false).await?.0))
}

async fn workspace(State(app): State<App>, user: Account) -> ApiResult<Json<Value>> {
    let (groups, mut access) = memberships(&app, user.id, true).await?;
    // Membership may outlive a concurrently deleted group. Never use unmatched grants for cards.
    access.retain(|grant| groups.iter().any(|group| group["id"] == grant.vault_id));
    let cards = crate::cards::visible(&app, user.id, &access).await?;
    Ok(Json(json!({"groups": groups, "cards": cards})))
}
