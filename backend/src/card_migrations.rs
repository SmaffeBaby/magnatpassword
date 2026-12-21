use crate::{
    ApiResult, App, Error,
    auth::Account,
    cards, personal_vault, postgrest, vault_data as vd,
    vaults::{self, Grant, Role},
};
use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/finance-subscriptions/migrate", post(finance))
        .route("/api/relationship-cards/migrate", post(relationships))
}
struct Child {
    id: String,
    entry: Value,
    payments: Vec<Value>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Finance,
    Relationship,
}
impl Mode {
    fn message(self) -> &'static str {
        match self {
            Self::Finance => "Не удалось перенести подписки. Обновите страницу и повторите.",
            Self::Relationship => {
                "Не удалось перенести взаимосвязи. Обновите страницу и повторите."
            }
        }
    }
}
fn child(entry: &Value, id: &str, kind: &str) -> Value {
    let mut child = json!({"id":id,"kind":kind,"title":entry["title"],"url":"","username":"","password":"","notes":"","categoryId":entry["categoryId"],"favorite":false,"createdAt":entry["createdAt"],"updatedAt":entry["updatedAt"]});
    if let Some(ids) = entry.get("categoryIds") {
        child["categoryIds"] = ids.clone();
    }
    child
}
fn owner(vault: &str, entry: &Value, shared: Option<&str>) -> Value {
    let mut owner = json!({"vaultId":vault,"entryId":entry["id"]});
    if let Some(id) = shared {
        owner["sharedCardId"] = json!(id);
    }
    owner
}
fn card_key(card: &Value) -> String {
    card["sharedCardId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map_or_else(
            || {
                format!(
                    "{}/{}",
                    card["vaultId"].as_str().unwrap_or(""),
                    card["entryId"].as_str().unwrap_or("")
                )
            },
            |id| format!("shared:{id}"),
        )
}
fn extract_finance(
    entry: &mut Value,
    payments: &mut Vec<Value>,
    vault: &str,
    shared: Option<&str>,
) -> Vec<Child> {
    if entry["kind"] == "subscription" {
        return vec![];
    }
    let reference = owner(vault, entry, shared);
    let mut children = Vec::new();
    let mut fields = HashSet::new();
    for field in vd::values(entry, "customFields") {
        if field["type"] != "subscription" || field["subscription"].is_null() {
            continue;
        }
        let id = Uuid::new_v4().to_string();
        let mut subscription = field["subscription"].clone();
        if subscription["primaryCard"].is_null() {
            subscription["primaryCard"] = reference.clone();
        }
        if card_key(&subscription["primaryCard"]) != card_key(&reference)
            && !vd::values(&subscription, "linkedCards")
                .iter()
                .any(|card| card_key(card) == card_key(&reference))
        {
            let mut linked = vd::values(&subscription, "linkedCards").to_vec();
            linked.push(reference.clone());
            subscription["linkedCards"] = json!(linked);
        }
        let mut data = child(entry, &id, "subscription");
        data["financeSubscription"] = json!({"id":field["id"],"label":field["label"],"type":"subscription","value":"","subscription":subscription});
        let moved = payments
            .iter()
            .filter(|payment| {
                payment["entryId"] == entry["id"] && payment["fieldId"] == field["id"]
            })
            .cloned()
            .map(|mut payment| {
                payment["entryId"] = json!(id);
                payment
            })
            .collect();
        fields.insert(field["id"].as_str().unwrap_or("").to_owned());
        children.push(Child {
            id,
            entry: data,
            payments: moved,
        });
    }
    if !children.is_empty() {
        let id = entry["id"].clone();
        payments.retain(|payment| {
            payment["entryId"] != id
                || !payment["fieldId"]
                    .as_str()
                    .is_some_and(|id| fields.contains(id))
        });
        if let Some(custom) = entry["customFields"].as_array_mut() {
            custom.retain(|field| !field["id"].as_str().is_some_and(|id| fields.contains(id)));
        }
    }
    children
}
struct Finance {
    entry: Value,
    vault: String,
    vaults: Vec<String>,
}
fn finances(cards: &[cards::Card], access: &[Grant]) -> Vec<Finance> {
    cards
        .iter()
        .filter(|card| !card.archived && card.entry["kind"] == "subscription")
        .filter_map(|card| {
            let vaults = if card.vault_ids.is_empty() {
                vec!["personal".into()]
            } else {
                access
                    .iter()
                    .filter(|grant| card.vault_ids.contains(&grant.vault_id))
                    .map(|grant| grant.vault_id.clone())
                    .collect()
            };
            let mut entry = card.entry.clone();
            entry["sharedCardId"] = json!(card.id);
            Some(Finance {
                entry,
                vault: vaults.first()?.clone(),
                vaults,
            })
        })
        .collect()
}
fn link(vault: &str, entry: &Value, label: &str) -> Value {
    json!({"id":Uuid::new_v4(),"targetVaultId":vault,"targetEntryId":entry["id"],"sourceFieldId":"card","targetFieldId":"card","label":label})
}
fn extract_relationship(
    entry: &mut Value,
    vault: &str,
    shared: Option<&str>,
    finances: &[Finance],
) -> Vec<Child> {
    if !entry["kind"].is_null() || !entry["relationshipCardId"].is_null() {
        return vec![];
    }
    let id = Uuid::new_v4().to_string();
    let mut links = vec![link(vault, entry, "Пароли сервиса")];
    links.extend(vd::values(entry, "links").iter().cloned());
    for finance in finances {
        let subscription = &finance.entry["financeSubscription"]["subscription"];
        let matches = std::iter::once(&subscription["primaryCard"])
            .chain(vd::values(subscription, "linkedCards"))
            .any(|reference| {
                if let Some(shared_ref) = reference["sharedCardId"].as_str() {
                    shared == Some(shared_ref)
                } else {
                    reference["entryId"] == entry["id"] && reference["vaultId"] == vault
                }
            });
        if matches
            && !links.iter().any(|link| {
                link["targetEntryId"] == finance.entry["id"]
                    && link["targetVaultId"]
                        .as_str()
                        .is_some_and(|vault| finance.vaults.iter().any(|id| id == vault))
            })
        {
            links.push(link(&finance.vault, &finance.entry, "Подписка сервиса"));
        }
    }
    let mut data = child(entry, &id, "relationship");
    data["url"] = entry["url"].clone();
    data["links"] = json!(links);
    entry["links"] = json!([]);
    entry["relationshipCardId"] = json!(id);
    vec![Child {
        id,
        entry: data,
        payments: vec![],
    }]
}
struct Migration<'a> {
    app: &'a App,
    actor: Uuid,
    mode: Mode,
    access: Vec<Grant>,
    finances: Vec<Finance>,
}
impl Migration<'_> {
    fn extract(
        &self,
        entry: &mut Value,
        payments: &mut Vec<Value>,
        vault: &str,
        shared: Option<&str>,
    ) -> Vec<Child> {
        match self.mode {
            Mode::Finance => extract_finance(entry, payments, vault, shared),
            Mode::Relationship => extract_relationship(entry, vault, shared, &self.finances),
        }
    }
    fn extract_vault(
        &self,
        data: &mut Value,
        vault: &str,
        categories: Option<&[String]>,
    ) -> Vec<Child> {
        let mut payments = vd::values(data, "subscriptionPayments").to_vec();
        let mut children = Vec::new();
        if let Some(entries) = data["entries"].as_array_mut() {
            for entry in entries
                .iter_mut()
                .filter(|entry| vd::can_read(entry, categories))
            {
                children.extend(self.extract(entry, &mut payments, vault, None));
            }
        }
        if self.mode == Mode::Finance {
            data["subscriptionPayments"] = json!(payments);
        }
        children
    }
    async fn persist(
        &self,
        source: &str,
        id: &str,
        revision: i64,
        encrypted: crate::crypto::Encrypted,
        children: Vec<Child>,
    ) -> ApiResult<usize> {
        if children.is_empty() {
            return Ok(0);
        }
        let total = children.len();
        let children=children.iter().map(|child|Ok(json!({"id":child.id,"encryptedData":cards::seal(self.app,&child.id,&child.entry,&child.payments)?}))).collect::<ApiResult<Vec<_>>>()?;
        let tokens: HashMap<_, _> = self
            .access
            .iter()
            .map(|grant| (&grant.vault_id, &grant.access_token))
            .collect();
        postgrest::rpc(self.app,"finance_extract_subscriptions",json!({"p_actor":self.actor,"p_source":source,"p_id":id,"p_revision":revision,"p_payload":{"encryptedData":encrypted,"accessTokens":tokens,"children":children}})).await
           .map_err(|failure|Error(if failure.message.contains("REVISION_CONFLICT"){StatusCode::CONFLICT}else{StatusCode::SERVICE_UNAVAILABLE},self.mode.message()))?;
        Ok(total)
    }
}
async fn migrate(app: &App, actor: Uuid, mode: Mode) -> ApiResult<Json<Value>> {
    let access = vaults::load_access(app, actor).await?;
    let cards = cards::visible(app, actor, &access).await?;
    let finances = if mode == Mode::Relationship {
        finances(&cards, &access)
    } else {
        vec![]
    };
    let migration = Migration {
        app,
        actor,
        mode,
        access,
        finances,
    };
    let mut count = 0usize;
    for mut card in cards
        .into_iter()
        .filter(|card| !card.archived && card.can_edit)
    {
        let vault = card.vault_ids.first().map_or("personal", String::as_str);
        let children =
            migration.extract(&mut card.entry, &mut card.payments, vault, Some(&card.id));
        if !children.is_empty() {
            count += migration
                .persist(
                    "card",
                    &card.id,
                    card.revision.into(),
                    cards::seal(app, &card.id, &card.entry, &card.payments)?,
                    children,
                )
                .await?;
        }
    }
    if let Some(row) = personal_vault::row(app, actor)
        .await?
        .filter(|row| row.encryption_mode == "server")
    {
        let mut data = row.decode(app, actor)?;
        let children = migration.extract_vault(&mut data, "personal", None);
        if !children.is_empty() {
            count += migration
                .persist(
                    "personal",
                    &actor.to_string(),
                    row.revision,
                    app.seal(&data, &personal_vault::context(actor), 1)?,
                    children,
                )
                .await?;
        }
    }
    for group in vaults::groups(app, &migration.access, false).await? {
        let grant = migration
            .access
            .iter()
            .find(|grant| grant.vault_id == group.id && grant.member_role != Role::Viewer);
        if let Some(grant) = grant {
            let mut data = group.decode(app)?;
            let children =
                migration.extract_vault(&mut data, &group.id, grant.category_ids.as_deref());
            if !children.is_empty() {
                count += migration
                    .persist(
                        "vault",
                        &group.id,
                        group.revision.into(),
                        app.seal(&data, &group.id, group.key_epoch)?,
                        children,
                    )
                    .await?;
            }
        }
    }
    Ok(Json(json!({"migrated":count})))
}
async fn finance(State(app): State<App>, user: Account) -> ApiResult<Json<Value>> {
    migrate(&app, user.id, Mode::Finance).await
}
async fn relationships(State(app): State<App>, user: Account) -> ApiResult<Json<Value>> {
    migrate(&app, user.id, Mode::Relationship).await
}
