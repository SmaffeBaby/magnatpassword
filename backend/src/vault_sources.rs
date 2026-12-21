use crate::{ApiResult, App, Error, cards, personal_vault, vault_data as vd, vaults};
use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) struct Source {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) entries: Vec<Value>,
    pub(crate) payments: Vec<Value>,
}
impl Source {
    fn new(id: String, name: String, data: &Value) -> Self {
        Self {
            id,
            name,
            entries: vd::values(data, "entries").to_vec(),
            payments: vd::values(data, "subscriptionPayments").to_vec(),
        }
    }
}
pub(crate) async fn load(
    app: &App,
    user: Uuid,
    selected: Option<&[String]>,
) -> ApiResult<(Vec<Source>, Vec<String>)> {
    let access = vaults::load_access(app, user).await?;
    let ids: Vec<_> = access.iter().map(|g| g.vault_id.clone()).collect();
    let included = |id: &str| selected.is_none_or(|ids| ids.iter().any(|i| i == id));
    if selected.is_some_and(|s| s.iter().any(|id| id != "personal" && !ids.contains(id))) {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Одно из выбранных хранилищ больше недоступно",
        ));
    }
    let mut result = Vec::new();
    if included("personal") {
        match personal_vault::row(app, user).await? {
            Some(row) if row.encryption_mode == "server" => {
                let data = row.decode(app, user)?;
                let name = if selected.is_some() {
                    data["name"]
                        .as_str()
                        .filter(|n| !n.is_empty())
                        .unwrap_or("Личное")
                } else {
                    "Личное"
                };
                result.push(Source::new("personal".into(), name.into(), &data));
            }
            Some(_) if selected.is_some() => {
                return Err(Error(
                    StatusCode::CONFLICT,
                    "Сначала откройте личное хранилище",
                ));
            }
            None if selected.is_some() => {
                result.push(Source::new("personal".into(), "Личное".into(), &json!({})))
            }
            _ => {}
        }
    }
    for group in vaults::groups(app, &access, selected.is_some())
        .await?
        .into_iter()
        .filter(|g| included(&g.id))
    {
        let grant = access
            .iter()
            .find(|g| g.vault_id == group.id)
            .ok_or_else(Error::invalid)?;
        let data = vd::restrict(&group.decode(app)?, grant.category_ids.as_deref());
        result.push(Source::new(group.id, group.name, &data));
    }
    let cards = cards::visible(app, user, &access).await?;
    for source in &mut result {
        for card in cards.iter().filter(|card| {
            if card.vault_ids.is_empty() {
                source.id == "personal"
            } else {
                card.vault_ids.contains(&source.id)
            }
        }) {
            if !card.archived {
                let mut entry = card.entry.clone();
                entry["sharedCardId"] = json!(card.id);
                source.entries.push(entry);
            }
            source.payments.extend(card.payments.iter().map(|p| {
                let mut p = p.clone();
                p["sharedCardId"] = json!(card.id);
                p
            }));
        }
    }
    Ok((result, ids))
}
