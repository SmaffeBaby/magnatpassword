use crate::{
    ApiResult, App, Error,
    auth::Account,
    project_closing::s,
    project_documents as docs, project_estimates as est, vault_data as vd,
    vaults::{Body, payload},
};
use axum::{
    Json, Router,
    body::{Body as AxumBody, to_bytes},
    extract::{DefaultBodyLimit, Multipart, Query, State, multipart::MultipartRejection},
    http::{HeaderMap, Method, Request, StatusCode, header},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use tower::ServiceExt;
use uuid::Uuid;

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/assistant/context", get(context))
        .route("/api/assistant/action", post(action))
        .route("/api/assistant/edit-targets", get(edit_targets))
        .route("/api/assistant/edit", post(edit))
        .route(
            "/api/assistant/upload",
            post(upload).layer(DefaultBodyLimit::max(21_135_360)),
        )
}
pub(super) struct Api {
    router: Router,
    headers: HeaderMap,
}
impl Api {
    pub(super) fn new(app: &App, headers: HeaderMap) -> Self {
        let router = Router::new()
            .merge(crate::projects::routes())
            .merge(crate::project_estimates::routes())
            .merge(crate::project_inputs::routes())
            .merge(crate::project_process::routes())
            .merge(crate::project_closing::routes())
            .merge(crate::project_execution::routes())
            .merge(crate::team::routes())
            .merge(crate::registry_contracts::routes())
            .merge(crate::kaban::routes())
            .merge(crate::kaban_files::routes())
            .merge(crate::contract_files::routes())
            .merge(crate::vaults::routes())
            .merge(crate::personal_vault::routes())
            .merge(crate::cards::routes())
            .with_state(app.clone());
        Self { router, headers }
    }
    async fn request(
        &self,
        method: Method,
        path: &str,
        data: AxumBody,
        media: &str,
    ) -> ApiResult<Value> {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, media);
        for key in ["authorization", "x-magnat-peer-ip"] {
            if let Some(value) = self.headers.get(key) {
                builder = builder.header(key, value);
            }
        }
        let res = self
            .router
            .clone()
            .oneshot(builder.body(data).map_err(|_| Error::invalid())?)
            .await
            .map_err(|e| match e {})?;
        let status = res.status();
        if !status.is_success() {
            return Err(Error(
                status,
                match status {
                    StatusCode::CONFLICT => "Запись изменилась. Загрузите черновик заново.",
                    StatusCode::FORBIDDEN => "Запись недоступна.",
                    StatusCode::NOT_FOUND => "Запись не найдена.",
                    _ => "Не удалось выполнить запрос.",
                },
            ));
        }
        let bytes = to_bytes(res.into_body(), 32 * 1024 * 1024)
            .await
            .map_err(|_| Error::unavailable("Ответ слишком большой"))?;
        serde_json::from_slice(&bytes).map_err(|_| Error::unavailable("Некорректный ответ"))
    }
    async fn json(&self, method: Method, path: &str, value: Value) -> ApiResult<Value> {
        self.request(
            method,
            path,
            AxumBody::from(value.to_string()),
            "application/json",
        )
        .await
    }
    pub(super) async fn get(&self, path: &str) -> ApiResult<Value> {
        self.request(Method::GET, path, AxumBody::empty(), "application/json")
            .await
    }
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Selection {
    pub(super) project_id: Option<Uuid>,
    pub(super) vault_id: Option<String>,
}
impl Selection {
    pub(super) fn validate(&self) -> ApiResult<()> {
        if self
            .vault_id
            .as_ref()
            .is_some_and(|id| id != "personal" && !vd::uuid_text(id))
        {
            return Err(Error::invalid());
        }
        Ok(())
    }
}
fn arr(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn can_economy(project: &Value) -> bool {
    project["permission"] == "owner"
        || project["sectionPermissions"]["economy"]
            .as_str()
            .unwrap_or_else(|| s(project, "permission"))
            == "editor"
}
fn site(url: &str) -> String {
    let url = if url.contains("://") {
        url.to_owned()
    } else {
        format!("https://{url}")
    };
    reqwest::Url::parse(&url)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| h.trim_start_matches("www.").to_owned())
        })
        .unwrap_or_default()
}
fn optional(result: ApiResult<Value>, warnings: &mut Vec<String>, label: &str) -> ApiResult<Value> {
    match result {
        Ok(v) => Ok(v),
        Err(e)
            if matches!(
                e.0,
                StatusCode::UNAUTHORIZED | StatusCode::TOO_MANY_REQUESTS
            ) =>
        {
            Err(e)
        }
        Err(e) => {
            warnings.push(format!("{label}: {}", e.1));
            Ok(Value::Null)
        }
    }
}
fn relations(personal: &Value, workspace: &Value) -> Vec<Value> {
    let mut groups = vec![
        json!({"id":"personal","name":personal["data"]["name"].as_str().filter(|n|!n.is_empty()).unwrap_or("Личное"),"data":personal["data"]}),
    ];
    groups.extend(vd::values(workspace, "groups").iter().cloned());
    let mut entries: Vec<(String, String, Value)> = Vec::new();
    let mut by_key = HashMap::<String, usize>::new();
    let mut by_shared = HashMap::<String, usize>::new();
    for group in &groups {
        let vault = s(group, "id");
        let name = s(group, "name");
        for entry in vd::values(&group["data"], "entries") {
            by_key.insert(format!("{vault}/{}", s(entry, "id")), entries.len());
            entries.push((vault.into(), name.into(), entry.clone()));
        }
        for card in vd::values(workspace, "cards").iter().filter(|c| {
            c["archived"] != true
                && (if vd::values(c, "vaultIds").is_empty() {
                    vault == "personal"
                } else {
                    vd::values(c, "vaultIds").contains(&json!(vault))
                })
        }) {
            let id = s(card, "id");
            let index = *by_shared.entry(id.to_owned()).or_insert_with(|| {
                entries.push((vault.into(), name.into(), card["entry"].clone()));
                entries.len() - 1
            });
            by_key.insert(format!("{vault}/{}", s(&card["entry"], "id")), index);
        }
    }
    let mut linked: HashMap<usize, HashSet<usize>> = HashMap::new();
    let mut rows: HashMap<usize, Value> = HashMap::new();
    for (i, (vault, name, entry)) in entries.iter().enumerate() {
        if entry["kind"].is_null() {
            rows.insert(i,json!({"key":format!("{vault}/{}",s(entry,"id")),"title":entry["title"],"site":site(s(entry,"url")),"vault":name,"subscriptions":[]}));
        }
        for link in vd::values(entry, "links") {
            if let Some(&j) = by_key.get(&format!(
                "{}/{}",
                s(link, "targetVaultId"),
                s(link, "targetEntryId")
            )) {
                linked.entry(i).or_default().insert(j);
                linked.entry(j).or_default().insert(i);
            }
        }
    }
    for (i, (_, _, entry)) in entries.iter().enumerate() {
        for field in entry
            .get("financeSubscription")
            .into_iter()
            .chain(vd::values(entry, "customFields"))
        {
            let sub = &field["subscription"];
            if sub.is_null() {
                continue;
            }
            let mut targets = HashMap::<usize, String>::new();
            if rows.contains_key(&i) {
                targets.insert(i, "Подписка в полях этой карточки".into());
            }
            for &j in linked.get(&i).into_iter().flatten() {
                targets.insert(j, "Ручная связь карточек".into());
                if entries[j].2["kind"] == "relationship" {
                    for &member in linked.get(&j).into_iter().flatten().filter(|&&m| m != i) {
                        targets.entry(member).or_insert_with(|| {
                            format!("Через карточку взаимосвязи «{}»", s(&entries[j].2, "title"))
                        });
                    }
                }
            }
            for reference in sub
                .get("primaryCard")
                .into_iter()
                .chain(vd::values(sub, "linkedCards"))
            {
                let index = if let Some(id) = reference["sharedCardId"].as_str() {
                    by_shared.get(id)
                } else {
                    by_key.get(&format!(
                        "{}/{}",
                        s(reference, "vaultId"),
                        s(reference, "entryId")
                    ))
                };
                if let Some(&j) = index {
                    targets.insert(j, "Пароль явно выбран в подписке".into());
                }
            }
            for (j, relation) in targets {
                if let Some(row) = rows.get_mut(&j) {
                    let title = format!("{} · {}", s(entry, "title"), s(field, "label"));
                    let subs = row["subscriptions"].as_array_mut().unwrap();
                    if !subs
                        .iter()
                        .any(|v| v["title"] == title && v["paidUntil"] == sub["paidUntil"])
                    {
                        subs.push(json!({"title":title,"relation":relation,"paidUntil":sub["paidUntil"],"price":sub["price"],"currency":sub["currency"]}));
                    }
                }
            }
        }
    }
    (0..entries.len()).filter_map(|i| rows.remove(&i)).collect()
}
async fn context(
    State(app): State<App>,
    _user: Account,
    headers: HeaderMap,
    Query(selected): Query<Selection>,
) -> ApiResult<Json<Value>> {
    selected.validate()?;
    build_context(&Api::new(&app, headers), &selected)
        .await
        .map(Json)
}
pub(super) async fn build_context(api: &Api, selected: &Selection) -> ApiResult<Value> {
    let board_path = selected
        .project_id
        .map(|id| format!("/api/kaban?project={id}"))
        .unwrap_or_else(|| {
            format!(
                "/api/kaban?vault={}",
                selected.vault_id.as_deref().unwrap_or("personal")
            )
        });
    let (projects, workspace, personal, board) = tokio::join!(
        api.get("/api/projects"),
        api.get("/api/workspace"),
        api.get("/api/personal-vault"),
        api.get(&board_path)
    );
    let mut warnings = Vec::new();
    let projects = optional(projects, &mut warnings, "Проекты")?;
    let workspace = optional(workspace, &mut warnings, "Хранилища")?;
    let personal = optional(personal, &mut warnings, "Личное хранилище")?;
    let board = optional(board, &mut warnings, "Кабан")?;
    let project_options: Vec<_> = arr(&projects)
        .iter()
        .map(|p| json!({"id":p["id"],"name":p["name"],"permission":p["permission"]}))
        .collect();
    let mut vaults = vec![
        json!({"id":"personal","name":personal["data"]["name"].as_str().filter(|n|!n.is_empty()).unwrap_or("Личное"),"canEdit":true}),
    ];
    vaults.extend(
        vd::values(&workspace, "groups")
            .iter()
            .map(|g| json!({"id":g["id"],"name":g["name"],"canEdit":g["canEdit"]!=false})),
    );
    let mut uploads = Vec::new();
    for task in vd::values(&board, "tasks")
        .iter()
        .filter(|t| t["canEdit"] == true && t["archived"] != true)
    {
        let blocks: Vec<_> = vd::values(task, "blocks")
            .iter()
            .filter(|b| b["type"] == "files")
            .collect();
        let id = s(task, "id");
        let title = s(task, "title");
        if blocks.is_empty() {
            uploads.push(json!({"id":format!("task:{id}"),"kind":"task","recordId":id,"label":format!("Кабан · {title}")}));
        } else {
            for block in blocks {
                uploads.push(json!({"id":format!("task:{id}:{}",s(block,"id")),"kind":"task","recordId":id,"blockId":block["id"],"label":format!("Кабан · {title} · {}",s(block,"title"))}));
            }
        }
    }
    let mut project = Value::Null;
    let mut project_data = Value::Null;
    if let Some(id) = selected.project_id {
        let full = arr(&projects)
            .iter()
            .find(|p| p["id"] == json!(id))
            .ok_or(Error(StatusCode::FORBIDDEN, "Проект недоступен."))?;
        project = project_options
            .iter()
            .find(|p| p["id"] == json!(id))
            .unwrap()
            .clone();
        let prefix = format!("/api/projects/{id}");
        let ep = format!("{prefix}/estimate");
        let ip = format!("{prefix}/input-data");
        let pp = format!("{prefix}/process-map");
        let (estimate, inputs, process) = tokio::join!(api.get(&ep), api.get(&ip), api.get(&pp));
        let mut estimate = optional(estimate, &mut warnings, "Смета")?;
        let inputs = optional(inputs, &mut warnings, "Входные данные")?;
        let process = optional(process, &mut warnings, "Ход проекта")?;
        let finances = (!estimate.is_null()).then(|| est::financials(&estimate));
        let item_count = vd::values(&estimate, "items").len();
        if let Some(items) = estimate.get_mut("items").and_then(Value::as_array_mut) {
            let amounts = est::amounts(items);
            for (item, amount) in items.iter_mut().zip(amounts) {
                item.as_object_mut().unwrap().remove("image");
                item["total"] = json!(amount.total);
                item["vat"] = json!(amount.vat);
                item["net"] = json!(est::round(amount.total - amount.vat));
            }
        }
        project_data = json!({"project":full,"summary":{"projectId":id,"financials":finances,"finishDate":estimate["details"]["finishDate"],"itemCount":item_count},"estimate":estimate,"contracts":process["contracts"],"inputs":vd::values(&inputs,"cards").iter().map(|c|json!({"title":c["title"],"description":c["description"],"fields":c["fields"],"attachments":vd::values(c,"attachments").iter().map(|f|json!({"name":f["name"],"size":f["size"]})).collect::<Vec<_>>()})).collect::<Vec<_>>(),"progress":if process.is_null(){Value::Null}else{json!({"today":process["today"],"stages":process["stages"],"contracts":vd::values(&process,"contracts").iter().map(|c|json!({"id":c["id"],"number":c["number"],"deadline":c["deadline"],"done":c["done"],"total":c["total"],"status":c["status"]})).collect::<Vec<_>>()})}});
        if can_economy(full) {
            for contract in vd::values(&process, "contracts") {
                uploads.push(json!({"id":format!("contract:{}",s(contract,"id")),"kind":"contract","projectId":id,"recordId":contract["id"],"label":format!("{} · Договор {}",s(full,"name"),if s(contract,"number").is_empty(){s(contract,"code")}else{s(contract,"number")})}));
            }
            for card in vd::values(&inputs, "cards") {
                uploads.push(json!({"id":format!("input:{}",s(card,"id")),"kind":"input","projectId":id,"recordId":card["id"],"revision":inputs["revision"],"label":format!("{} · Входные данные · {}",s(full,"name"),s(card,"title"))}));
            }
        }
    }
    Ok(
        json!({"projects":project_options,"vaults":vaults,"kaban":board,"project":project,"projectData":project_data,"uploadTargets":uploads,"relations":relations(&personal,&workspace),"warnings":warnings}),
    )
}
async fn action(
    State(app): State<App>,
    user: Account,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Json<Value>> {
    let mut body = payload(body)?;
    let object = body.as_object_mut().ok_or_else(Error::invalid)?;
    let operation = object
        .remove("operation")
        .and_then(|v| v.as_str().map(str::to_owned))
        .ok_or_else(Error::invalid)?;
    let task = object
        .remove("taskId")
        .map(|v| serde_json::from_value::<Uuid>(v).map_err(|_| Error::invalid()))
        .transpose()?;
    if !matches!(
        operation.as_str(),
        "create_task" | "edit_task" | "move_task"
    ) {
        return Err(Error::invalid());
    }
    if operation == "create_task" && body["revision"] != 0 {
        return Err(Error::invalid());
    }
    if operation != "create_task" && task.is_none() {
        return Err(Error::invalid());
    }
    if operation == "move_task" {
        let current = crate::kaban::rpc(
            &app,
            user.id,
            "kaban_task_access",
            json!({"p_task":task,"p_write":true,"p_board":body["boardId"]}),
        )
        .await?;
        body["data"] = crate::kaban::task_data(&app, &current)?;
        for (a, b) in [
            ("participantIds", "participant_ids"),
            ("closerIds", "closer_ids"),
            ("categoryIds", "category_ids"),
        ] {
            body[a] = current[b].clone();
        }
    }
    let api = Api::new(&app, headers);
    let mut result = if operation == "create_task" {
        api.json(Method::POST, "/api/kaban/tasks", body).await?
    } else {
        api.json(
            Method::PUT,
            &format!("/api/kaban/tasks/{}", task.unwrap()),
            body,
        )
        .await?
    };
    result["message"] = json!(match operation.as_str() {
        "create_task" => "Задача создана.",
        "move_task" => "Задача перемещена.",
        _ => "Задача обновлена.",
    });
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditQuery {
    kind: Option<String>,
    project_id: Option<Uuid>,
}
struct Record {
    id: String,
    label: String,
    entry: Value,
    writable: bool,
    revision: Value,
    source: Value,
    vault_ids: Vec<Value>,
}
async fn edit_records(api: &Api) -> ApiResult<Vec<Record>> {
    let (personal, workspace) =
        tokio::try_join!(api.get("/api/personal-vault"), api.get("/api/workspace"))?;
    let mut groups = vec![
        json!({"id":"personal","name":personal["data"]["name"].as_str().filter(|n|!n.is_empty()).unwrap_or("Личное"),"data":personal["data"],"revision":personal["revision"],"canEdit":true}),
    ];
    groups.extend(vd::values(&workspace, "groups").iter().cloned());
    let mut records = Vec::new();
    for group in groups {
        for entry in vd::values(&group["data"], "entries")
            .iter()
            .filter(|e| e["sharedCardId"].is_null())
        {
            records.push(Record {
                id: format!("{}/{}", s(&group, "id"), s(entry, "id")),
                label: format!("{} · {}", s(entry, "title"), s(&group, "name")),
                entry: entry.clone(),
                writable: group["canEdit"] != false,
                revision: group["revision"].clone(),
                source: group["data"].clone(),
                vault_ids: vec![],
            });
        }
    }
    for card in vd::values(&workspace, "cards")
        .iter()
        .filter(|c| c["archived"] != true)
    {
        records.push(Record {
            id: format!("card/{}", s(card, "id")),
            label: s(&card["entry"], "title").into(),
            entry: card["entry"].clone(),
            writable: card["canEdit"] != false,
            revision: card["revision"].clone(),
            source: Value::Null,
            vault_ids: vd::values(card, "vaultIds").to_vec(),
        });
    }
    Ok(records)
}
fn credentials(record: &Record) -> Value {
    let mut fields = Vec::new();
    if record.entry["kind"].is_null() {
        for (id, label) in [
            ("title", "Название"),
            ("url", "Сайт"),
            ("username", "Логин"),
            ("password", "Пароль"),
            ("notes", "Заметки"),
        ] {
            fields.push(json!({"id":id,"label":label,"value":if id=="password"{""}else{s(&record.entry,id)},"secret":id=="password"}));
        }
    }
    for field in vd::values(&record.entry, "customFields")
        .iter()
        .filter(|f| f["type"] != "subscription")
    {
        let secret = field["type"] == "secret";
        fields.push(json!({"id":format!("custom/{}",s(field,"id")),"label":field["label"],"value":if secret{""}else{s(field,"value")},"secret":secret}));
    }
    json!({"id":record.id,"label":record.label,"revision":record.revision,"fields":fields})
}
fn field_value(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string())
}
const DETAILS: [(&str, &str); 9] = [
    ("title", "Название"),
    ("code", "Код"),
    ("description", "Описание"),
    ("finishDate", "Дата завершения"),
    ("batchQuantity", "Тираж"),
    ("clientUnitPrice", "Цена клиенту"),
    ("revenueAmount", "Выручка"),
    ("markupPercent", "Наценка, %"),
    ("revenueVatRate", "НДС, %"),
];
const ITEMS: [(&str, &str); 7] = [
    ("name", "Название"),
    ("quantity", "Количество"),
    ("price", "Цена"),
    ("deadline", "Срок"),
    ("link", "Ссылка"),
    ("unit", "Единица"),
    ("vatRate", "НДС, %"),
];
async fn project_targets(api: &Api, project_id: Option<Uuid>) -> ApiResult<Vec<Value>> {
    let projects = api.get("/api/projects").await?;
    let mut targets:Vec<_>=arr(&projects).iter().filter(|p|p["permission"]!="viewer").map(|p|json!({"id":p["id"],"label":p["name"],"revision":p["revision"],"fields":[{"id":"name","label":"Название проекта","value":p["name"]}]})).collect();
    if let Some(id) = project_id.filter(|id| {
        arr(&projects)
            .iter()
            .any(|p| p["id"] == json!(id) && can_economy(p))
    }) {
        let estimate_path = format!("/api/projects/{id}/estimate");
        let input_path = format!("/api/projects/{id}/input-data");
        let (estimate, inputs) = tokio::try_join!(api.get(&estimate_path), api.get(&input_path))?;
        let fields = |record: &Value, keys: &[(&str, &str)]| {
            keys.iter()
                .map(|(id, label)| json!({"id":id,"label":label,"value":field_value(&record[*id])}))
                .collect::<Vec<_>>()
        };
        targets.push(json!({"id":format!("{id}/details"),"label":"Смета · реквизиты","revision":estimate["revision"],"fields":fields(&estimate["details"],&DETAILS)}));
        for card in vd::values(&inputs, "cards") {
            let mut f = fields(card, &[("title", "Название"), ("description", "Описание")]);
            f.extend(vd::values(card,"fields").iter().map(|f|json!({"id":format!("custom/{}",s(f,"id")),"label":f["label"],"value":f["value"]})));
            targets.push(json!({"id":format!("{id}/input/{}",s(card,"id")),"label":format!("Входные данные · {}",s(card,"title")),"revision":inputs["revision"],"fields":f}));
        }
        for item in vd::values(&estimate, "items") {
            targets.push(json!({"id":format!("{id}/item/{}",s(item,"id")),"label":format!("Смета · {}",s(item,"name")),"revision":estimate["revision"],"fields":fields(item,&ITEMS)}));
        }
    }
    Ok(targets)
}
async fn edit_targets(
    State(app): State<App>,
    _user: Account,
    headers: HeaderMap,
    Query(query): Query<EditQuery>,
) -> ApiResult<Json<Value>> {
    let api = Api::new(&app, headers);
    if query.kind.as_deref() == Some("project") {
        return Ok(Json(
            json!({"targets":project_targets(&api,query.project_id).await?,"subscriptions":[]}),
        ));
    }
    let records = edit_records(&api).await?;
    let targets: Vec<_> = records
        .iter()
        .filter(|r| {
            if query.kind.as_deref() == Some("relation") {
                r.entry["kind"].is_null()
            } else {
                r.writable
            }
        })
        .map(credentials)
        .filter(|r| !vd::values(r, "fields").is_empty())
        .collect();
    let subscriptions:Vec<_>=records.iter().filter(|r|r.writable).flat_map(|r|r.entry.get("financeSubscription").into_iter().chain(vd::values(&r.entry,"customFields")).filter(|f|!f["subscription"].is_null()).map(|f|json!({"id":format!("{}/{}",r.id,s(f,"id")),"label":format!("{} · {}",r.label,s(f,"label")),"revision":r.revision,"fields":[]}))).collect();
    Ok(Json(
        json!({"targets":targets,"subscriptions":subscriptions}),
    ))
}
fn conflict() -> Error {
    Error(
        StatusCode::CONFLICT,
        "Запись изменилась. Загрузите черновик заново.",
    )
}
fn forbidden() -> Error {
    Error(
        StatusCode::FORBIDDEN,
        "Поле или карточка недоступны для изменения.",
    )
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Edit {
    kind: String,
    target_id: String,
    field: String,
    value: String,
    revision: u64,
    operation: Option<String>,
}
async fn edit(
    State(app): State<App>,
    _user: Account,
    headers: HeaderMap,
    body: Result<Json<Edit>, axum::extract::rejection::JsonRejection>,
) -> ApiResult<Json<Value>> {
    let Json(body) = body.map_err(|_| Error::invalid())?;
    if !matches!(body.kind.as_str(), "project" | "credential" | "relation")
        || !vd::text(&json!(body.target_id), 0, 160)
        || !vd::text(&json!(body.field), 0, 160)
        || !vd::text(&json!(body.value), 0, 10000)
        || body
            .operation
            .as_deref()
            .is_some_and(|o| !matches!(o, "primary" | "add" | "remove"))
    {
        return Err(Error::invalid());
    }
    let api = Api::new(&app, headers);
    if body.kind == "project" {
        edit_project(&api, &body).await?;
    } else {
        edit_record(&api, &body).await?;
    }
    Ok(Json(
        json!({"message":if body.kind=="relation"{"Связь подписки с паролем сохранена."}else{"Изменение сохранено."}}),
    ))
}
async fn edit_project(api: &Api, body: &Edit) -> ApiResult<()> {
    let parts: Vec<_> = body.target_id.split('/').collect();
    let project = Uuid::parse_str(parts[0]).map_err(|_| Error::invalid())?;
    let targets = project_targets(api, Some(project)).await?;
    let target = targets
        .iter()
        .find(|t| {
            t["id"] == body.target_id
                && vd::values(t, "fields")
                    .iter()
                    .any(|f| f["id"] == body.field)
        })
        .ok_or_else(forbidden)?;
    if target["revision"] != body.revision {
        return Err(conflict());
    };
    let base = format!("/api/projects/{project}");
    if parts.len() == 1 {
        api.json(
            Method::PUT,
            &base,
            json!({"revision":body.revision,"name":body.value}),
        )
        .await?;
    } else if parts.get(1) == Some(&"input") {
        let path = format!("{base}/input-data");
        let mut inputs = api.get(&path).await?;
        if inputs["revision"] != body.revision {
            return Err(conflict());
        };
        let card = inputs["cards"]
            .as_array_mut()
            .and_then(|a| a.iter_mut().find(|c| c["id"] == parts[2]))
            .ok_or_else(forbidden)?;
        if let Some(id) = body.field.strip_prefix("custom/") {
            let field = card["fields"]
                .as_array_mut()
                .and_then(|a| a.iter_mut().find(|c| c["id"] == id))
                .ok_or_else(forbidden)?;
            field["value"] = json!(body.value);
        } else {
            card[&body.field] = json!(body.value);
        }
        api.json(Method::PUT,&path,json!({"revision":body.revision,"id":card["id"],"title":card["title"],"description":card["description"],"fields":card["fields"]})).await?;
    } else {
        let path = format!("{base}/estimate");
        let mut estimate = api.get(&path).await?;
        if estimate["revision"] != body.revision {
            return Err(conflict());
        };
        let item_id = parts.get(2);
        let record = if let Some(id) = item_id {
            estimate["items"]
                .as_array_mut()
                .and_then(|a| a.iter_mut().find(|c| c["id"] == *id))
                .ok_or_else(forbidden)?
        } else {
            &mut estimate["details"]
        };
        let value = if record[&body.field].is_number() {
            let value = body
                .value
                .replace(',', ".")
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .ok_or(Error(StatusCode::BAD_REQUEST, "Введите число."))?;
            json!(value)
        } else {
            json!(body.value)
        };
        record[&body.field] = value;
        let key = if item_id.is_some() {
            "items"
        } else {
            "details"
        };
        api.json(
            Method::PUT,
            &path,
            json!({"revision":body.revision,key:estimate[key]}),
        )
        .await?;
    }
    Ok(())
}
async fn edit_record(api: &Api, body: &Edit) -> ApiResult<()> {
    let records = edit_records(api).await?;
    let record = records
        .iter()
        .find(|r| r.id == body.target_id && r.writable)
        .ok_or_else(forbidden)?;
    if record.revision != body.revision {
        return Err(conflict());
    };
    let mut entry = record.entry.clone();
    if body.kind == "credential" {
        if !vd::values(&credentials(record), "fields")
            .iter()
            .any(|f| f["id"] == body.field)
        {
            return Err(forbidden());
        }
        if let Some(id) = body.field.strip_prefix("custom/") {
            let field = entry["customFields"]
                .as_array_mut()
                .and_then(|a| a.iter_mut().find(|c| c["id"] == id))
                .ok_or_else(forbidden)?;
            field["value"] = json!(body.value);
        } else {
            entry[&body.field] = json!(body.value);
        }
    } else {
        let target = records
            .iter()
            .find(|r| r.id == body.value && r.entry["kind"].is_null())
            .ok_or_else(forbidden)?;
        let mut parts = target.id.split('/');
        let vault = parts.next().unwrap();
        let shared = (vault == "card").then(|| parts.next().unwrap());
        let mut reference = json!({"vaultId":if shared.is_some(){target.vault_ids.first().and_then(Value::as_str).unwrap_or("personal")}else{vault},"entryId":target.entry["id"]});
        if let Some(id) = shared {
            reference["sharedCardId"] = json!(id);
        }
        let field = if entry["financeSubscription"]["id"] == body.field {
            &mut entry["financeSubscription"]
        } else {
            entry["customFields"]
                .as_array_mut()
                .and_then(|a| a.iter_mut().find(|c| c["id"] == body.field))
                .ok_or_else(forbidden)?
        };
        let sub = &mut field["subscription"];
        if !sub.is_object() {
            return Err(forbidden());
        }
        let same = |r: &Value| {
            shared.is_some_and(|id| r["sharedCardId"] == id)
                || (r["entryId"] == reference["entryId"] && r["vaultId"] == reference["vaultId"])
        };
        let mut linked: Vec<_> = vd::values(sub, "linkedCards")
            .iter()
            .filter(|r| !same(r))
            .cloned()
            .collect();
        match body.operation.as_deref() {
            Some("remove") => {
                if same(&sub["primaryCard"]) {
                    sub.as_object_mut().unwrap().remove("primaryCard");
                }
            }
            Some("add") => linked.push(reference),
            _ => {
                sub["primaryCard"] = reference;
            }
        }
        sub["linkedCards"] = json!(linked);
    }
    entry["updatedAt"] = json!(crate::vaults::now());
    let (vault, id) = record.id.split_once('/').ok_or_else(Error::invalid)?;
    if vault == "card" {
        api.json(
            Method::PUT,
            &format!("/api/shared-cards/{id}"),
            json!({"entry":entry,"revision":record.revision}),
        )
        .await?;
    } else {
        let mut data = record.source.clone();
        let entries = data["entries"].as_array_mut().ok_or_else(forbidden)?;
        let old = entries
            .iter_mut()
            .find(|e| e["id"] == entry["id"])
            .ok_or_else(forbidden)?;
        *old = entry;
        let path = if vault == "personal" {
            "/api/personal-vault".into()
        } else {
            format!("/api/shared-vaults/{vault}")
        };
        api.json(
            Method::PUT,
            &path,
            json!({"revision":record.revision,"data":data}),
        )
        .await?;
    }
    Ok(())
}
async fn upload(
    State(app): State<App>,
    _user: Account,
    headers: HeaderMap,
    body: Result<Multipart, MultipartRejection>,
) -> ApiResult<Json<Value>> {
    let form = docs::form(body).await?;
    let selected = Selection {
        project_id: form
            .fields
            .get("projectId")
            .filter(|p| !p.is_empty())
            .map(|p| Uuid::parse_str(p).map_err(|_| Error::invalid()))
            .transpose()?,
        vault_id: form
            .fields
            .get("vaultId")
            .cloned()
            .filter(|v| !v.is_empty()),
    };
    selected.validate()?;
    let target_id = form
        .fields
        .get("targetId")
        .filter(|t| !t.is_empty() && t.len() <= 256)
        .ok_or_else(Error::invalid)?;
    let api = Api::new(&app, headers);
    let context = build_context(&api, &selected).await?;
    let target = vd::values(&context, "uploadTargets")
        .iter()
        .find(|t| t["id"] == *target_id)
        .ok_or_else(forbidden)?;
    let record = s(target, "recordId");
    let project = s(target, "projectId");
    let mut fields = Vec::new();
    let path = match s(target, "kind") {
        "task" => {
            if let Some(id) = target["blockId"].as_str() {
                fields.push(("blockId", id.to_owned()));
            }
            format!("/api/kaban/tasks/{record}/files")
        }
        "contract" => format!("/api/projects/{project}/contracts/{record}/files"),
        _ => {
            let revision = target["revision"].as_i64().ok_or_else(Error::invalid)?;
            if form
                .fields
                .get("revision")
                .and_then(|s| s.parse::<i64>().ok())
                != Some(revision)
            {
                return Err(conflict());
            }
            fields.push(("cardId", record.to_owned()));
            fields.push(("revision", revision.to_string()));
            format!("/api/projects/{project}/input-data/upload")
        }
    };
    let boundary = format!("magnat-{}", Uuid::new_v4());
    let mut data = Vec::new();
    for (key, value) in fields {
        data.extend(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{value}\r\n"
            )
            .bytes(),
        );
    }
    let filename = form.file_name.replace('"', "_");
    let media = form.media_type.replace(['\r', '\n'], "");
    data.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {media}\r\n\r\n").bytes());
    data.extend(&form.bytes);
    data.extend(format!("\r\n--{boundary}--\r\n").bytes());
    let result = api
        .request(
            Method::POST,
            &path,
            AxumBody::from(data),
            &format!("multipart/form-data; boundary={boundary}"),
        )
        .await?;
    let mut response =
        json!({"message":format!("Файл «{}» прикреплён: {}",form.file_name,s(target,"label"))});
    if let Some(revision) = result.get("revision") {
        response["revision"] = revision.clone();
    }
    Ok(Json(response))
}
