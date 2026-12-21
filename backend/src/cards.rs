use std::collections::{HashMap, HashSet};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::get,
};
use chrono::{Datelike, Days, Months, NaiveDate, TimeDelta, Utc};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    ApiResult, App, Error,
    auth::Account,
    crypto::Encrypted,
    personal_vault, read, vault_data as vd,
    vaults::{self, Body, Grant, Role, in_list, now, payload, rev},
};

const CARDS: &str = "/rest/v1/shared_cards";
const RELATIONS: &str = "/rest/v1/shared_card_vaults";

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/shared-cards", get(list).post(create))
        .route(
            "/api/shared-cards/{id}",
            axum::routing::put(save).delete(remove),
        )
        .route(
            "/api/shared-cards/{id}/payments",
            axum::routing::put(payments),
        )
        .route("/api/shared-cards/{id}/renew", axum::routing::post(renew))
}

#[derive(Deserialize)]
struct Row {
    id: String,
    owner_id: String,
    archived: bool,
    revision: i32,
    encrypted_data: Encrypted,
}
#[derive(Deserialize)]
struct Link {
    card_id: String,
    vault_id: String,
}
#[derive(Deserialize)]
struct Linked {
    card_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Card {
    pub(crate) id: String,
    owner_id: String,
    pub(crate) archived: bool,
    pub(crate) revision: i32,
    pub(crate) vault_ids: Vec<String>,
    pub(crate) can_edit: bool,
    can_manage_categories: bool,
    can_manage_sharing: bool,
    pub(crate) entry: Value,
    pub(crate) payments: Vec<Value>,
}

pub(crate) async fn visible(app: &App, user: Uuid, access: &[Grant]) -> ApiResult<Vec<Card>> {
    let owner = user.to_string();
    let failure = || Error::unavailable("Не удалось загрузить карточки");
    let own = read::<Vec<Row>>(app.request(Method::GET, CARDS).query(&[
        ("owner_id", format!("eq.{owner}")),
        ("is_personal", "eq.true".into()),
    ]));
    let shared = async {
        if access.is_empty() {
            return Ok(vec![]);
        }
        let links: Vec<Linked> = read(app.request(Method::GET, RELATIONS).query(&[
            ("select", "card_id".into()),
            ("vault_id", in_list(access.iter().map(|g| &g.vault_id))),
        ]))
        .await?;
        if links.is_empty() {
            return Ok(vec![]);
        }
        read::<Vec<Row>>(
            app.request(Method::GET, CARDS).query(&[(
                "id",
                in_list(
                    links
                        .iter()
                        .map(|link| link.card_id.as_str())
                        .collect::<HashSet<_>>(),
                ),
            )]),
        )
        .await
    };
    let (own, shared) = tokio::try_join!(own, shared).map_err(|_| failure())?;
    let rows: Vec<_> = own.into_iter().chain(shared).collect();
    if rows.is_empty() {
        return Ok(vec![]);
    }
    let links: Vec<Link> = read(app.request(Method::GET, RELATIONS).query(&[
        ("select", "card_id,vault_id".into()),
        ("card_id", in_list(rows.iter().map(|row| &row.id))),
    ]))
    .await
    .map_err(|_| failure())?;
    let mut relations: HashMap<String, Vec<String>> = HashMap::new();
    for link in links {
        relations
            .entry(link.card_id)
            .or_default()
            .push(link.vault_id);
    }
    let indexed: HashMap<_, _> = access.iter().map(|g| (g.vault_id.as_str(), g)).collect();
    let mut cards = Vec::new();
    for row in rows {
        let mut data = app.open(row.encrypted_data, &format!("card:{}", row.id), 1)?;
        if !vd::validate(&mut data) {
            return Err(failure());
        }
        let Some(entry) = data["entries"]
            .as_array_mut()
            .and_then(|entries| entries.first_mut())
            .map(Value::take)
        else {
            return Err(failure());
        };
        let mut all = relations.get(&row.id).cloned().unwrap_or_default();
        all.sort();
        let vault_ids: Vec<_> = all
            .iter()
            .filter(|id| {
                indexed
                    .get(id.as_str())
                    .is_some_and(|g| vd::can_read(&entry, g.category_ids.as_deref()))
            })
            .cloned()
            .collect();
        if !all.is_empty() && vault_ids.is_empty() {
            continue;
        }
        let can_edit = (all.is_empty() && row.owner_id == owner)
            || vault_ids
                .iter()
                .any(|id| indexed[id.as_str()].member_role != Role::Viewer);
        let full = can_edit
            && all.iter().all(|id| {
                indexed
                    .get(id.as_str())
                    .is_some_and(|g| g.category_ids.is_none() && g.member_role != Role::Viewer)
            });
        cards.push(Card {
            id: row.id,
            can_edit,
            owner_id: row.owner_id.clone(),
            archived: row.archived,
            revision: row.revision,
            vault_ids,
            can_manage_categories: full,
            can_manage_sharing: row.owner_id == owner && full,
            entry,
            payments: data["subscriptionPayments"]
                .take()
                .as_array_mut()
                .map(std::mem::take)
                .unwrap_or_default(),
        });
    }
    Ok(cards)
}

async fn list(State(app): State<App>, user: Account) -> ApiResult<Json<Vec<Card>>> {
    let access = vaults::load_access(&app, user.id).await?;
    Ok(Json(visible(&app, user.id, &access).await?))
}

async fn editable(
    app: &App,
    user: Uuid,
    id: &str,
    archived: bool,
) -> ApiResult<(Card, Vec<Grant>)> {
    let id = vaults::id(id)?;
    let access = vaults::load_access(app, user).await?;
    let card = visible(app, user, &access)
        .await?
        .into_iter()
        .find(|card| card.id == id)
        .ok_or(Error(StatusCode::FORBIDDEN, "Нет доступа к карточке"))?;
    if !card.can_edit {
        return Err(Error(StatusCode::FORBIDDEN, "Доступ только для просмотра"));
    }
    if card.archived && !archived {
        return Err(Error(StatusCode::FORBIDDEN, "Нет доступа к карточке"));
    }
    Ok((card, access))
}

pub(crate) fn seal(app: &App, id: &str, entry: &Value, payments: &[Value]) -> ApiResult<Encrypted> {
    app.seal(&json!({"version": 1, "categories": [], "entries": [entry], "subscriptionPayments": payments}), &format!("card:{id}"), 1)
}

async fn mutate(
    app: &App,
    user: Uuid,
    id: &str,
    revision: i64,
    mut input: Value,
    access: &[Grant],
) -> ApiResult<Json<Value>> {
    let tokens: HashMap<_, _> = access
        .iter()
        .map(|grant| (&grant.vault_id, &grant.access_token))
        .collect();
    input["accessTokens"] = json!(tokens);
    let unavailable = || Error::unavailable("Не удалось сохранить карточку");
    let response = app
        .request(Method::POST, "/rest/v1/rpc/shared_card_mutate")
        .json(&json!({"p_actor": user, "p_id": id, "p_revision": revision, "p_payload": input}))
        .send()
        .await
        .map_err(|_| unavailable())?;
    if response.status().is_success() {
        return Ok(Json(json!({"ok": true})));
    }
    let error = response.json::<Value>().await.unwrap_or_default();
    let message = error["message"].as_str().unwrap_or_default();
    if message.contains("REVISION_CONFLICT") {
        return Err(Error(
            StatusCode::CONFLICT,
            "Карточка изменилась. Обновите данные и повторите действие.",
        ));
    }
    if message.contains("ACCESS_DENIED") || message.contains("OWNER_REQUIRED") {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Нет прав на изменение доступа к карточке",
        ));
    }
    Err(unavailable())
}

fn check_targets(entry: &Value, vaults: &[String], access: &[Grant]) -> ApiResult<()> {
    for id in vaults {
        let grant = access
            .iter()
            .find(|g| g.vault_id == *id && g.member_role != Role::Viewer)
            .ok_or(Error(
                StatusCode::FORBIDDEN,
                "Нет доступа к выбранному хранилищу",
            ))?;
        if let Some(categories) = &grant.category_ids
            && (vaults.len() != 1
                || !vd::can_read(entry, Some(categories))
                || vd::entry_categories(entry)
                    .iter()
                    .any(|id| !categories.iter().any(|cat| cat == id)))
        {
            return Err(Error(
                StatusCode::FORBIDDEN,
                "Выберите одно хранилище и только разрешённые вам категории",
            ));
        }
    }
    Ok(())
}

fn vault_ids(value: &Value) -> Vec<String> {
    let mut seen = HashSet::new();
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| seen.insert(*id))
        .map(str::to_owned)
        .collect()
}

fn validate_targets(value: &mut Value) -> bool {
    vd::array(value, 0, 20, vd::uuid)
}

struct Origin {
    id: String,
    revision: i64,
    epoch: i64,
    context: String,
    original: Value,
}

async fn origin(
    app: &App,
    user: Uuid,
    id: &str,
    entry: &Value,
    requested: &[Value],
    access: &[Grant],
) -> ApiResult<Origin> {
    if id == "personal" {
        let row = personal_vault::row(app, user)
            .await?
            .filter(|row| row.encryption_mode == "server")
            .ok_or(Error(StatusCode::FORBIDDEN, "Личное хранилище недоступно"))?;
        let original = row.decode(app, user)?;
        if !vd::values(&original, "entries")
            .iter()
            .any(|previous| previous["id"] == entry["id"])
        {
            return Err(Error(StatusCode::NOT_FOUND, "Карточка не найдена"));
        }
        return Ok(Origin {
            id: id.into(),
            revision: row.revision,
            epoch: 1,
            context: personal_vault::context(user),
            original,
        });
    }
    let forbidden = || Error(StatusCode::FORBIDDEN, "Нет доступа к исходному хранилищу");
    let grant = access
        .iter()
        .find(|g| g.vault_id == id)
        .ok_or_else(forbidden)?;
    let rows: Vec<vaults::Group> = read(
        app.request(Method::GET, vaults::GROUPS)
            .query(&[("id", format!("eq.{id}"))]),
    )
    .await
    .map_err(|_| forbidden())?;
    let row = rows.first().ok_or_else(forbidden)?;
    let original = row.decode(app)?;
    let previous = vd::values(&original, "entries")
        .iter()
        .find(|previous| previous["id"] == entry["id"])
        .filter(|previous| vd::can_read(previous, grant.category_ids.as_deref()))
        .ok_or(Error(
            StatusCode::FORBIDDEN,
            "Нет доступа к исходной карточке",
        ))?;
    if grant.category_ids.is_some()
        && (requested.len() != 1
            || requested[0] != id
            || vd::entry_categories(previous) != vd::entry_categories(entry))
    {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Нет прав на изменение категорий и хранилищ карточки",
        ));
    }
    Ok(Origin {
        id: id.into(),
        revision: i64::from(row.revision),
        epoch: row.key_epoch,
        context: row.id.clone(),
        original,
    })
}

async fn create(State(app): State<App>, user: Account, body: Body) -> ApiResult<Json<Value>> {
    let access = vaults::load_access(&app, user.id).await?;
    let input = vd::request(
        payload(body)?,
        &[("entry", vd::entry)],
        &[
            ("vaultIds", validate_targets),
            ("origin", |v| {
                vd::object(
                    v,
                    &[
                        ("vaultId", |v| *v == "personal" || vd::uuid(v)),
                        ("revision", vd::revision),
                    ],
                    &[],
                )
            }),
        ],
    )?;
    let entry = &input["entry"];
    let targets = vault_ids(&input["vaultIds"]);
    let id = Uuid::new_v4().to_string();
    let from = input["origin"]["vaultId"].as_str();
    if from.is_none_or(|id| id == "personal")
        || from.is_some_and(|id| {
            access
                .iter()
                .any(|g| g.vault_id == id && g.category_ids.is_none())
        })
    {
        check_targets(entry, &targets, &access)?;
    }
    let mut input_data = json!({"vaultIds": targets});
    let payments = if let Some(from) = from {
        let mut original = origin(
            &app,
            user.id,
            from,
            entry,
            vd::values(&input, "vaultIds"),
            &access,
        )
        .await?;
        if original.revision != rev(&input["origin"]["revision"]) {
            return Err(Error(
                StatusCode::CONFLICT,
                "Хранилище изменилось. Обновите страницу.",
            ));
        }
        let mut linked = Vec::new();
        if let Some(payments) = original
            .original
            .get_mut("subscriptionPayments")
            .and_then(Value::as_array_mut)
        {
            payments.retain(|payment| {
                let current = payment["entryId"] == entry["id"];
                if current {
                    linked.push(payment.clone());
                }
                !current
            });
        }
        original.original["entries"]
            .as_array_mut()
            .unwrap()
            .retain(|record| record["id"] != entry["id"]);
        input_data["originVault"] = json!(original.id);
        input_data["originRevision"] = json!(original.revision);
        input_data["originEncrypted"] =
            json!(app.seal(&original.original, &original.context, original.epoch)?);
        linked
    } else {
        seed_payment(entry).into_iter().collect()
    };
    input_data["encryptedData"] = json!(seal(&app, &id, entry, &payments)?);
    let _ = mutate(&app, user.id, &id, 0, input_data, &access).await?;
    Ok(Json(json!({"id": id})))
}

fn seed_payment(entry: &Value) -> Option<Value> {
    let field = entry.get("financeSubscription")?;
    let sub = &field["subscription"];
    let from = sub["paidFrom"]
        .as_str()
        .unwrap_or(sub["startsOn"].as_str()?);
    if from < sub["startsOn"].as_str()? || sub["paidUntil"].as_str()? <= from {
        return None;
    }
    Some(json!({
        "id": Uuid::new_v4(), "entryId": entry["id"], "fieldId": field["id"], "service": entry["title"],
        "label": field["label"], "amount": sub["price"], "currency": sub["currency"],
        "paidAt": format!("{from}T09:00:00.000Z"), "periodFrom": from, "periodUntil": sub["paidUntil"]
    }))
}

async fn save(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (card, access) = editable(&app, user.id, &id, false).await?;
    let input = vd::request(
        payload(body)?,
        &[("entry", vd::entry), ("revision", vd::revision)],
        &[("vaultIds", validate_targets)],
    )?;
    let entry = &input["entry"];
    if entry["kind"] != card.entry["kind"] {
        return Err(Error(StatusCode::BAD_REQUEST, "Нельзя изменить тип записи"));
    }
    if entry["id"] != card.entry["id"] {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Нельзя изменить идентификатор карточки",
        ));
    }
    if !card.can_manage_categories
        && vd::entry_categories(entry) != vd::entry_categories(&card.entry)
    {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Категории карточки меняет участник с полным доступом",
        ));
    }
    let mut data = json!({"encryptedData": seal(&app, &card.id, entry, &card.payments)?});
    if input.get("vaultIds").is_some() {
        let ids = vault_ids(&input["vaultIds"]);
        check_targets(entry, &ids, &access)?;
        if !card.can_manage_sharing {
            return Err(Error(
                StatusCode::FORBIDDEN,
                "Только создатель карточки с доступом ко всем её хранилищам может изменить состав хранилищ",
            ));
        }
        data["vaultIds"] = json!(ids);
    }
    mutate(
        &app,
        user.id,
        &card.id,
        rev(&input["revision"]),
        data,
        &access,
    )
    .await
}

async fn remove(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (card, access) = editable(&app, user.id, &id, false).await?;
    let input = vd::request(payload(body)?, &[("revision", vd::revision)], &[])?;
    let mut data = json!({"action": "delete"});
    if !card.payments.is_empty() {
        let mut blank = json!({
            "id": card.entry["id"], "title": "Удалённая карточка", "url": "", "username": "", "password": "",
            "notes": "", "categoryId": card.entry["categoryId"], "favorite": false, "createdAt": card.entry["createdAt"],
            "updatedAt": now()
        });
        if let Some(categories) = card.entry.get("categoryIds") {
            blank["categoryIds"] = categories.clone();
        }
        data["encryptedData"] = json!(seal(&app, &card.id, &blank, &card.payments)?);
    }
    mutate(
        &app,
        user.id,
        &card.id,
        rev(&input["revision"]),
        data,
        &access,
    )
    .await
}

fn field_mut<'a>(entry: &'a mut Value, id: &Value) -> Option<&'a mut Value> {
    if entry["financeSubscription"]["id"] == *id {
        return entry.get_mut("financeSubscription");
    }
    entry
        .get_mut("customFields")?
        .as_array_mut()?
        .iter_mut()
        .find(|field| field["id"] == *id)
}

fn next_period(sub: &Value) -> Option<NaiveDate> {
    let start = sub["startsOn"].as_str()?.parse::<NaiveDate>().ok()?;
    let end = sub["paidUntil"].as_str()?.parse::<NaiveDate>().ok()?;
    let period = sub["periodCount"].as_f64()? as i64;
    let unit = sub["periodUnit"].as_str()?;
    let add = |date: NaiveDate, amount: i64| {
        if unit == "day" {
            date.checked_add_days(Days::new(u64::try_from(amount).ok()?))
        } else {
            date.checked_add_months(Months::new(
                u32::try_from(amount.checked_mul(if unit == "year" { 12 } else { 1 })?).ok()?,
            ))
        }
    };
    let months =
        i64::from((end.year() - start.year()) * 12 + end.month() as i32 - start.month() as i32);
    let elapsed = if unit == "day" {
        (end - start).num_days()
    } else {
        months
    };
    let interval = period * if unit == "year" { 12 } else { 1 };
    let from_anchor = elapsed >= 0
        && interval > 0
        && elapsed % interval == 0
        && add(start, elapsed / interval * period) == Some(end);
    let next = if from_anchor {
        add(start, (elapsed / interval + 1) * period)
    } else {
        add(end, period)
    }?;
    (1..=9999).contains(&next.year()).then_some(next)
}

async fn renew(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (mut card, access) = editable(&app, user.id, &id, false).await?;
    let mut input = vd::request(
        payload(body)?,
        &[("revision", vd::revision), ("fieldId", vd::uuid)],
        &[("payment", vd::payment)],
    )?;
    let entry_id = card.entry["id"].clone();
    let title = card.entry["title"].clone();
    let standalone = card.entry["kind"] == "subscription";
    let finance_id = card.entry["financeSubscription"]["id"].clone();
    let field = field_mut(&mut card.entry, &input["fieldId"])
        .filter(|f| {
            f["type"] == "subscription"
                && f["subscription"].is_object()
                && (!standalone || f["id"] == finance_id)
        })
        .ok_or(Error(StatusCode::NOT_FOUND, "Подписка не найдена"))?;
    let label = field["label"].clone();
    let sub = &mut field["subscription"];
    let today = (Utc::now() + TimeDelta::hours(3)).date_naive().to_string();
    let from = sub["paidUntil"].as_str().unwrap();
    if sub["endsOn"]
        .as_str()
        .is_some_and(|end| today.as_str() >= end || from >= end)
    {
        return Err(Error(
            StatusCode::CONFLICT,
            "Восстановите подписку, чтобы продлить её.",
        ));
    }
    let mut payment = input["payment"].take();
    if payment.is_null() {
        let until = next_period(sub).ok_or(Error(
            StatusCode::BAD_REQUEST,
            "Не удалось рассчитать срок подписки",
        ))?;
        payment = json!({
            "id": Uuid::new_v4(), "entryId": entry_id, "fieldId": input["fieldId"], "service": title, "label": label,
            "amount": sub["price"], "currency": sub["currency"], "paidAt": now(), "periodFrom": from, "periodUntil": until.to_string()
        });
    }
    if payment["entryId"] != entry_id
        || payment["fieldId"] != input["fieldId"]
        || payment["periodFrom"] != from
        || payment["periodUntil"].as_str().unwrap() <= from
    {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "Проверьте оплаченный период. Продление должно начинаться с текущего срока подписки.",
        ));
    }
    if card.payments.iter().any(|row| row["id"] == payment["id"]) {
        return Err(Error(
            StatusCode::CONFLICT,
            "Эта оплата уже записана. Обновите историю.",
        ));
    }
    ensure_payment_capacity(&card.payments)?;
    sub["paidFrom"] = json!(from);
    sub["paidUntil"] = payment["periodUntil"].clone();
    payment["service"] = title;
    payment["label"] = label;
    card.payments.push(payment);
    card.entry["updatedAt"] = json!(now());
    write_card(&app, user.id, card, rev(&input["revision"]), &access).await
}

fn ensure_payment_capacity(payments: &[Value]) -> ApiResult<()> {
    if payments.len() >= 20000 {
        Err(Error(
            StatusCode::BAD_REQUEST,
            "Достигнут предел записей истории",
        ))
    } else {
        Ok(())
    }
}

async fn write_card(
    app: &App,
    user: Uuid,
    card: Card,
    revision: i64,
    access: &[Grant],
) -> ApiResult<Json<Value>> {
    let data = seal(app, &card.id, &card.entry, &card.payments)?;
    mutate(
        app,
        user,
        &card.id,
        revision,
        json!({"encryptedData": data}),
        access,
    )
    .await
}

fn same_subscription(other: &Value, payment: &Value) -> bool {
    other["id"] != payment["id"]
        && other["entryId"] == payment["entryId"]
        && other["fieldId"] == payment["fieldId"]
}

fn sync_payment(entry: &mut Value, payments: &[Value], previous: &Value, payment: &Value) -> bool {
    let Some(field) = field_mut(entry, &previous["fieldId"]) else {
        return false;
    };
    let Some(sub) = field.get_mut("subscription") else {
        return false;
    };
    let from = sub["paidFrom"].as_str().or(sub["startsOn"].as_str());
    if from != previous["periodFrom"].as_str()
        || sub["paidUntil"].as_str() <= previous["periodFrom"].as_str()
        || sub["paidUntil"].as_str() > previous["periodUntil"].as_str()
        || payment["periodFrom"].as_str() < sub["startsOn"].as_str()
        || payments.iter().any(|item| {
            same_subscription(item, previous)
                && item["periodUntil"].as_str() >= previous["periodUntil"].as_str()
        })
    {
        return false;
    }
    let changed =
        sub["paidFrom"] != payment["periodFrom"] || sub["paidUntil"] != payment["periodUntil"];
    sub["paidFrom"] = payment["periodFrom"].clone();
    sub["paidUntil"] = payment["periodUntil"].clone();
    changed
}

fn rollback(card: &mut Card, index: usize) -> bool {
    if card.archived {
        return false;
    }
    let payment = &card.payments[index];
    if payment["entryId"] != card.entry["id"] {
        return false;
    }
    let Some(field) = field_mut(&mut card.entry, &payment["fieldId"]) else {
        return false;
    };
    let Some(sub) = field.get_mut("subscription") else {
        return false;
    };
    if sub["paidUntil"] != payment["periodUntil"]
        || sub["paidFrom"] != payment["periodFrom"]
        || payment["periodFrom"].as_str() < sub["startsOn"].as_str()
        || card.payments.iter().any(|item| {
            same_subscription(item, payment)
                && item["periodUntil"].as_str() > payment["periodFrom"].as_str()
        })
    {
        return false;
    }
    let previous = card
        .payments
        .iter()
        .filter(|item| {
            same_subscription(item, payment) && item["periodUntil"] == payment["periodFrom"]
        })
        .max_by_key(|item| item["periodFrom"].as_str())
        .map(|item| item["periodFrom"].clone());
    sub["paidFrom"] = previous.unwrap_or_else(|| sub["startsOn"].clone());
    sub["paidUntil"] = payment["periodFrom"].clone();
    true
}

async fn payments(
    State(app): State<App>,
    user: Account,
    Path(id): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (mut card, access) = editable(&app, user.id, &id, true).await?;
    let input = payload(body)?;
    let revision;
    match input["action"].as_str() {
        Some("save") => {
            let mut input = vd::request(
                input,
                &[
                    ("action", |v| *v == "save"),
                    ("revision", vd::revision),
                    ("payment", vd::payment),
                ],
                &[],
            )?;
            revision = rev(&input["revision"]);
            let payment = input["payment"].take();
            if payment["entryId"] != card.entry["id"] {
                return Err(Error(
                    StatusCode::BAD_REQUEST,
                    "Оплата относится к другой карточке",
                ));
            }
            if let Some(index) = card
                .payments
                .iter()
                .position(|row| row["id"] == payment["id"])
            {
                let previous = &card.payments[index];
                if previous["fieldId"] != payment["fieldId"] {
                    return Err(Error(
                        StatusCode::BAD_REQUEST,
                        "Нельзя перенести оплату в другую подписку",
                    ));
                }
                if !card.archived
                    && previous["entryId"] == payment["entryId"]
                    && sync_payment(&mut card.entry, &card.payments, previous, &payment)
                {
                    card.entry["updatedAt"] = json!(now());
                }
                card.payments[index] = payment;
            } else {
                if !field_mut(&mut card.entry, &payment["fieldId"])
                    .is_some_and(|field| field["type"] == "subscription")
                {
                    return Err(Error(StatusCode::NOT_FOUND, "Подписка не найдена"));
                }
                ensure_payment_capacity(&card.payments)?;
                card.payments.push(payment);
            }
        }
        Some("delete") => {
            let input = vd::request(
                input,
                &[
                    ("action", |v| *v == "delete"),
                    ("revision", vd::revision),
                    ("paymentId", vd::uuid),
                ],
                &[("undoRenewal", |v| v.is_boolean())],
            )?;
            revision = rev(&input["revision"]);
            let index = card
                .payments
                .iter()
                .position(|row| row["id"] == input["paymentId"])
                .ok_or(Error(StatusCode::NOT_FOUND, "Оплата не найдена"))?;
            if input["undoRenewal"] == true {
                if !rollback(&mut card, index) {
                    return Err(Error(
                        StatusCode::CONFLICT,
                        "Срок подписки изменился. Обновите историю и повторите удаление.",
                    ));
                }
                card.entry["updatedAt"] = json!(now());
            }
            card.payments.remove(index);
        }
        _ => return Err(Error::invalid()),
    }
    write_card(&app, user.id, card, revision, &access).await
}
