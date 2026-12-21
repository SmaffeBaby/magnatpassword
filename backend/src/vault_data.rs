use std::{collections::HashSet, fmt::Write, sync::LazyLock};

use chrono::{DateTime, NaiveDate};
use regex::Regex;
use serde_json::{Value, json};

use crate::{ApiResult, Error};

pub(crate) type Rule = fn(&mut Value) -> bool;

pub(crate) fn object(
    value: &mut Value,
    required: &[(&str, Rule)],
    optional: &[(&str, Rule)],
) -> bool {
    let Some(fields) = value.as_object_mut() else {
        return false;
    };
    if required.iter().any(|(key, _)| !fields.contains_key(*key)) {
        return false;
    }
    fields.iter_mut().all(|(key, value)| {
        required
            .iter()
            .chain(optional)
            .find(|(allowed, _)| *allowed == key)
            .is_some_and(|(_, rule)| rule(value))
    })
}

pub(crate) fn array(value: &mut Value, min: usize, max: usize, rule: Rule) -> bool {
    value
        .as_array_mut()
        .is_some_and(|items| (min..=max).contains(&items.len()) && items.iter_mut().all(rule))
}

pub(crate) fn text(value: &Value, min: usize, max: usize) -> bool {
    value
        .as_str()
        .is_some_and(|text| (min..=max).contains(&text.encode_utf16().count()))
}

pub(crate) fn trimmed(value: &mut Value, min: usize, max: usize) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    let text =
        text.trim_matches(|ch: char| (ch.is_whitespace() && ch != '\u{0085}') || ch == '\u{feff}');
    if !(min..=max).contains(&text.encode_utf16().count()) {
        return false;
    }
    *value = Value::String(text.to_owned());
    true
}

pub(crate) fn one_of(value: &Value, options: &[&str]) -> bool {
    value.as_str().is_some_and(|name| options.contains(&name))
}

static UUID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?:[0-9a-f]{8}-[0-9a-f]{4}-[1-8][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}|00000000-0000-0000-0000-000000000000|ffffffff-ffff-ffff-ffff-ffffffffffff)$"
).unwrap()
});

pub(crate) fn uuid(value: &mut Value) -> bool {
    value.as_str().is_some_and(uuid_text)
}
pub(crate) fn uuid_text(value: &str) -> bool {
    UUID.is_match(value)
}
pub(crate) fn revision(value: &mut Value) -> bool {
    integer(value, 1, i32::MAX as u64)
}
fn vault_id(value: &mut Value) -> bool {
    *value == "personal" || uuid(value)
}
fn integer(value: &Value, min: u64, max: u64) -> bool {
    value
        .as_u64()
        .is_some_and(|number| (min..=max).contains(&number))
        || value.as_f64().is_some_and(|number| {
            number.fract() == 0.0 && number >= min as f64 && number <= max as f64
        })
}
fn amount(value: &mut Value) -> bool {
    value
        .as_f64()
        .is_some_and(|n| (0.0..=1_000_000_000.0).contains(&n))
}
fn boolean(value: &mut Value) -> bool {
    value.is_boolean()
}
fn date(value: &mut Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == 10
            && !s.starts_with("0000")
            && NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok_and(|d| d.to_string() == s)
    })
}
fn timestamp(value: &mut Value) -> bool {
    value.as_str().is_some_and(|s| {
        if !s.ends_with('Z') || s.as_bytes().get(10) != Some(&b'T') {
            return false;
        }
        if s.len() == 17 {
            return DateTime::parse_from_rfc3339(&format!("{}:00Z", &s[..16])).is_ok();
        }
        DateTime::parse_from_rfc3339(s).is_ok()
    })
}
fn currency(value: &mut Value) -> bool {
    one_of(value, &["RUB", "EUR", "USD", "CNY"])
}

fn reminder(value: &mut Value) -> bool {
    object(
        value,
        &[
            ("leadDays", |v| array(v, 0, 12, |v| integer(v, 0, 3650))),
            ("repeatEveryDays", |v| integer(v, 0, 365)),
            ("customDates", |v| array(v, 0, 12, date)),
        ],
        &[],
    )
}
fn subscription_card(value: &mut Value) -> bool {
    object(
        value,
        &[("vaultId", vault_id), ("entryId", uuid)],
        &[("sharedCardId", uuid)],
    )
}
fn subscription(value: &mut Value) -> bool {
    object(
        value,
        &[
            ("price", amount),
            ("currency", currency),
            ("periodCount", |v| integer(v, 1, 1000)),
            ("periodUnit", |v| one_of(v, &["day", "month", "year"])),
            ("startsOn", date),
            ("paidUntil", date),
            ("autoRenew", boolean),
        ],
        &[
            ("paidFrom", date),
            ("endsOn", date),
            ("primaryCard", subscription_card),
            ("linkedCards", |v| array(v, 0, 100, subscription_card)),
            ("reminders", reminder),
        ],
    ) && value["paidUntil"].as_str() >= value["startsOn"].as_str()
        && (!value["paidFrom"].is_string()
            || value["paidUntil"].as_str() >= value["paidFrom"].as_str())
        && (!value["endsOn"].is_string() || value["endsOn"].as_str() >= value["startsOn"].as_str())
}

pub(crate) fn payment(value: &mut Value) -> bool {
    object(
        value,
        &[
            ("id", uuid),
            ("entryId", uuid),
            ("fieldId", uuid),
            ("service", |v| text(v, 1, 120)),
            ("label", |v| text(v, 1, 60)),
            ("amount", amount),
            ("currency", currency),
            ("paidAt", timestamp),
            ("periodFrom", date),
            ("periodUntil", date),
        ],
        &[],
    ) && value["periodUntil"].as_str() > value["periodFrom"].as_str()
}

pub(crate) fn accounts(value: &mut Value) -> bool {
    array(value, 0, 30, |v| {
        object(
            v,
            &[
                ("id", uuid),
                ("label", |v| trimmed(v, 1, 80)),
                ("username", |v| text(v, 0, 300)),
                ("password", |v| text(v, 0, 1024)),
            ],
            &[],
        )
    })
}

pub(crate) fn raster(value: &mut Value) -> bool {
    static DATA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^data:image/(?:png|jpeg);base64,[A-Za-z0-9+/]+={0,2}$").unwrap()
    });
    value.as_str().is_some_and(|s| {
        s.len() < 360000
            && (s.starts_with("data:image/png;base64,iVBORw0KGgo")
                || s.starts_with("data:image/jpeg;base64,/9j/"))
            && DATA.is_match(s)
    })
}

fn custom_field(value: &mut Value) -> bool {
    object(
        value,
        &[
            ("id", uuid),
            ("label", |v| trimmed(v, 1, 60)),
            ("value", |v| text(v, 0, 4000)),
            ("type", |v| {
                one_of(v, &["text", "secret", "url", "subscription"])
            }),
        ],
        &[("subscription", subscription)],
    ) && (value["type"] != "subscription" || value["subscription"].is_object())
}

fn finance_subscription(value: &mut Value) -> bool {
    object(
        value,
        &[
            ("id", uuid),
            ("label", |v| trimmed(v, 1, 60)),
            ("value", |v| *v == ""),
            ("type", |v| *v == "subscription"),
            ("subscription", subscription),
        ],
        &[],
    )
}

fn field_id(value: &mut Value) -> bool {
    one_of(
        value,
        &["card", "title", "url", "username", "password", "notes"],
    ) || uuid(value)
}

fn link(value: &mut Value) -> bool {
    object(
        value,
        &[
            ("id", uuid),
            ("targetVaultId", vault_id),
            ("targetEntryId", uuid),
        ],
        &[
            ("sourceFieldId", field_id),
            ("targetFieldId", field_id),
            ("label", |v| text(v, 0, 100)),
        ],
    )
}

pub(crate) fn entry(value: &mut Value) -> bool {
    object(
        value,
        &[
            ("id", uuid),
            ("title", |v| trimmed(v, 1, 120)),
            ("url", |v| text(v, 0, 2000)),
            ("username", |v| text(v, 0, 300)),
            ("password", |v| text(v, 0, 1024)),
            ("notes", |v| text(v, 0, 10000)),
            ("categoryId", |v| text(v, 0, 128)),
            ("favorite", boolean),
            ("createdAt", timestamp),
            ("updatedAt", timestamp),
        ],
        &[
            ("categoryIds", |v| array(v, 0, 50, |v| text(v, 1, 128))),
            ("kind", |v| one_of(v, &["subscription", "relationship"])),
            ("relationshipCardId", uuid),
            ("financeSubscription", finance_subscription),
            ("accounts", accounts),
            ("images", |v| {
                array(v, 0, 5, |v| {
                    object(
                        v,
                        &[
                            ("id", uuid),
                            ("name", |v| text(v, 1, 160)),
                            ("data", raster),
                        ],
                        &[],
                    )
                })
            }),
            ("customFields", |v| array(v, 0, 24, custom_field)),
            ("links", |v| array(v, 0, 500, link)),
        ],
    ) && (value["kind"] == "subscription") == value["financeSubscription"].is_object()
}

fn icon(value: &mut Value) -> bool {
    static ICON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^i-lucide-[a-z0-9-]+$").unwrap());
    value.as_str().is_some_and(|v| ICON.is_match(v))
}
fn color(value: &mut Value) -> bool {
    static COLOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^#[0-9a-fA-F]{6}$").unwrap());
    value.as_str().is_some_and(|v| COLOR.is_match(v))
}

fn category(value: &mut Value) -> bool {
    object(
        value,
        &[
            ("id", |v| text(v, 1, 128)),
            ("name", |v| trimmed(v, 1, 60)),
            ("icon", icon),
            ("color", color),
        ],
        &[("folderId", uuid), ("svg", svg)],
    )
}
fn folder(value: &mut Value) -> bool {
    object(
        value,
        &[
            ("id", uuid),
            ("name", |v| trimmed(v, 1, 60)),
            ("icon", icon),
            ("color", color),
        ],
        &[
            ("categoryLinks", |v| {
                array(v, 0, 500, |v| {
                    object(
                        v,
                        &[("vaultId", vault_id), ("categoryId", |v| text(v, 1, 128))],
                        &[],
                    )
                })
            }),
            ("svg", svg),
        ],
    )
}

pub(crate) fn validate(value: &mut Value) -> bool {
    object(
        value,
        &[
            ("version", |v| v.as_f64() == Some(1.0)),
            ("entries", |v| array(v, 0, 5000, entry)),
            ("categories", |v| array(v, 0, 500, category)),
        ],
        &[
            ("name", |v| trimmed(v, 1, 80)),
            ("svg", svg),
            ("categoryFolders", |v| array(v, 0, 500, folder)),
            ("subscriptionPayments", |v| array(v, 0, 20000, payment)),
        ],
    )
}

pub(crate) fn category_ids(value: &mut Value) -> bool {
    value.is_null() || array(value, 0, 500, |v| text(v, 1, 128))
}

pub(crate) fn values<'a>(vault: &'a Value, key: &str) -> &'a [Value] {
    vault[key].as_array().map_or(&[], Vec::as_slice)
}

pub(crate) fn entry_categories(entry: &Value) -> HashSet<&str> {
    values(entry, "categoryIds")
        .iter()
        .filter_map(Value::as_str)
        .chain(entry["categoryId"].as_str())
        .filter(|id| !id.is_empty())
        .collect()
}

pub(crate) fn remove_defaults(data: &mut Value) {
    let defaults = [
        ("work", "работа"),
        ("personal", "личное"),
        ("finance", "финансы"),
        ("apps", "приложения"),
    ];
    let removed: HashSet<_> = values(data, "categories")
        .iter()
        .filter_map(|category| {
            let id = category["id"].as_str()?;
            let name = category["name"].as_str()?.trim().to_lowercase();
            defaults
                .iter()
                .any(|(key, original)| *key == id && *original == name)
                .then(|| id.to_owned())
        })
        .collect();
    if removed.is_empty() {
        return;
    }
    data["categories"]
        .as_array_mut()
        .unwrap()
        .retain(|v| !removed.contains(v["id"].as_str().unwrap()));
    for entry in data["entries"].as_array_mut().unwrap() {
        let current = entry["categoryId"].as_str().unwrap();
        let ids = values(entry, "categoryIds");
        if !removed.contains(current) && !ids.iter().any(|v| removed.contains(v.as_str().unwrap()))
        {
            continue;
        }
        let mut seen = HashSet::new();
        let ids: Vec<_> = ids
            .iter()
            .filter_map(Value::as_str)
            .chain(Some(current))
            .filter(|id| !id.is_empty() && !removed.contains(*id) && seen.insert(*id))
            .map(str::to_owned)
            .collect();
        entry["categoryId"] = json!(ids.first().map_or("", String::as_str));
        if entry["categoryIds"].is_array() {
            entry["categoryIds"] = json!(ids);
        }
    }
}

pub(crate) fn can_read(entry: &Value, categories: Option<&[String]>) -> bool {
    categories.is_none_or(|allowed| {
        entry_categories(entry)
            .iter()
            .any(|id| allowed.iter().any(|category| category == id))
    })
}

pub(crate) fn restrict(data: &Value, categories: Option<&[String]>) -> Value {
    let Some(categories) = categories else {
        return data.clone();
    };
    let mut scoped = data.clone();
    scoped["categories"]
        .as_array_mut()
        .unwrap()
        .retain(|cat| categories.iter().any(|id| cat["id"] == *id));
    let existing: Vec<_> = values(&scoped, "categories")
        .iter()
        .filter_map(|cat| cat["id"].as_str().map(str::to_owned))
        .collect();
    let folders: HashSet<_> = values(&scoped, "categories")
        .iter()
        .filter_map(|cat| cat["folderId"].as_str().map(str::to_owned))
        .collect();
    if let Some(items) = scoped
        .get_mut("categoryFolders")
        .and_then(Value::as_array_mut)
    {
        items.retain(|folder| folders.contains(folder["id"].as_str().unwrap()));
    }
    scoped["entries"]
        .as_array_mut()
        .unwrap()
        .retain(|entry| can_read(entry, Some(&existing)));
    let ids: HashSet<_> = values(&scoped, "entries")
        .iter()
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .collect();
    if let Some(items) = scoped
        .get_mut("subscriptionPayments")
        .and_then(Value::as_array_mut)
    {
        items.retain(|payment| ids.contains(payment["entryId"].as_str().unwrap()));
    }
    scoped
}

pub(crate) fn merge(
    original: &Value,
    mut candidate: Value,
    categories: Option<&[String]>,
) -> ApiResult<Value> {
    if categories.is_none() {
        return Ok(candidate);
    }
    let visible = restrict(original, categories);
    if ["name", "svg", "categories"]
        .iter()
        .any(|key| visible[key] != candidate[key])
        || values(&visible, "categoryFolders") != values(&candidate, "categoryFolders")
    {
        return Err(Error(
            axum::http::StatusCode::FORBIDDEN,
            "Категории и папки меняет участник с полным доступом к хранилищу",
        ));
    }
    let known: std::collections::HashMap<_, _> = values(&visible, "entries")
        .iter()
        .map(|entry| (entry["id"].as_str().unwrap(), entry))
        .collect();
    for updated in values(&candidate, "entries") {
        let previous = known.get(updated["id"].as_str().unwrap());
        if !can_read(updated, categories)
            || previous.is_none_or(|entry| entry_categories(entry) != entry_categories(updated))
        {
            return Err(Error(
                axum::http::StatusCode::FORBIDDEN,
                "Нет прав на изменение категорий карточки",
            ));
        }
    }
    if values(&candidate, "subscriptionPayments")
        .iter()
        .any(|payment| !known.contains_key(payment["entryId"].as_str().unwrap()))
    {
        return Err(Error(
            axum::http::StatusCode::FORBIDDEN,
            "Нет доступа к истории этой карточки",
        ));
    }
    let mut result = original.clone();
    let entries = result["entries"].as_array_mut().unwrap();
    entries.retain(|entry| !known.contains_key(entry["id"].as_str().unwrap()));
    entries.append(candidate["entries"].as_array_mut().unwrap());
    let payments: Vec<_> = values(original, "subscriptionPayments")
        .iter()
        .filter(|payment| !known.contains_key(payment["entryId"].as_str().unwrap()))
        .chain(values(&candidate, "subscriptionPayments"))
        .cloned()
        .collect();
    result["subscriptionPayments"] = json!(payments);
    Ok(result)
}

fn svg(value: &mut Value) -> bool {
    let Some(source) = value.as_str().filter(|s| s.encode_utf16().count() <= 65000) else {
        return false;
    };
    let Ok(document) = roxmltree::Document::parse_with_options(
        source,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: 12000,
            ..Default::default()
        },
    ) else {
        return false;
    };
    let root = document.root_element();
    if root.tag_name().name() != "svg" {
        return false;
    }
    let mut output = String::new();
    if !write_svg(root, &mut output, 0) {
        return false;
    }
    *value = json!(output);
    true
}

fn write_svg(node: roxmltree::Node<'_, '_>, out: &mut String, depth: usize) -> bool {
    const TAGS: &[&str] = &[
        "svg",
        "g",
        "path",
        "rect",
        "circle",
        "ellipse",
        "line",
        "polyline",
        "polygon",
        "defs",
        "linearGradient",
        "radialGradient",
        "stop",
        "clipPath",
        "mask",
        "title",
        "desc",
        "use",
    ];
    const ATTRS: &[&str] = &[
        "id",
        "viewBox",
        "width",
        "height",
        "x",
        "y",
        "x1",
        "x2",
        "y1",
        "y2",
        "cx",
        "cy",
        "r",
        "rx",
        "ry",
        "d",
        "points",
        "fill",
        "fill-rule",
        "fill-opacity",
        "stroke",
        "stroke-width",
        "stroke-linecap",
        "stroke-linejoin",
        "stroke-miterlimit",
        "stroke-dasharray",
        "stroke-dashoffset",
        "stroke-opacity",
        "opacity",
        "transform",
        "gradientTransform",
        "gradientUnits",
        "offset",
        "stop-color",
        "stop-opacity",
        "clip-path",
        "clip-rule",
        "mask",
        "maskUnits",
        "maskContentUnits",
        "preserveAspectRatio",
        "vector-effect",
        "color",
        "href",
        "style",
    ];
    const STYLES: &[&str] = &[
        "fill",
        "fill-rule",
        "fill-opacity",
        "stroke",
        "stroke-width",
        "stroke-linecap",
        "stroke-linejoin",
        "stroke-opacity",
        "opacity",
        "stop-color",
        "stop-opacity",
    ];
    const SVG_NS: &str = "http://www.w3.org/2000/svg";
    const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
    static REF: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^#[a-zA-Z_][a-zA-Z0-9_:.-]*$").unwrap());
    let tag = node.tag_name().name();
    if !TAGS.contains(&tag) || node.tag_name().namespace().is_some_and(|ns| ns != SVG_NS) {
        return depth > 0;
    }
    if depth > 256 {
        return false;
    }
    write!(out, "<{tag}").unwrap();
    for attribute in node.attributes() {
        let name = attribute.name();
        let value = attribute.value().trim();
        if !ATTRS.contains(&name) || !safe_svg_value(value) {
            continue;
        }
        let qualified = match attribute.namespace() {
            None => name,
            Some(XLINK_NS) if name == "href" => "xlink:href",
            _ => continue,
        };
        if name == "href" && !REF.is_match(value) {
            continue;
        }
        let style;
        let value = if name == "style" {
            style = value
                .split(';')
                .filter_map(|item| {
                    let (property, value) = item.trim().split_once(':')?;
                    (STYLES.contains(&property.trim())
                        && !value.trim().is_empty()
                        && safe_svg_value(value.trim()))
                    .then_some(item.trim())
                })
                .collect::<Vec<_>>()
                .join(";");
            if style.is_empty() {
                continue;
            }
            &style
        } else {
            value
        };
        write!(out, " {qualified}=\"").unwrap();
        escape_xml(value, out);
        out.push('"');
    }
    if tag == "svg" {
        write!(out, " xmlns=\"{SVG_NS}\" xmlns:xlink=\"{XLINK_NS}\"").unwrap();
    }
    out.push('>');
    for child in node.children() {
        if child.is_element() && !write_svg(child, out, depth + 1) {
            return false;
        }
        if child.is_text() && matches!(tag, "title" | "desc") {
            let text: String = child
                .text()
                .unwrap_or("")
                .trim()
                .chars()
                .take(200)
                .collect();
            escape_xml(&text, out);
        }
    }
    write!(out, "</{tag}>").unwrap();
    true
}

fn safe_svg_value(value: &str) -> bool {
    static URL_CALL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)url\s*\(").unwrap());
    static LOCAL_URL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^url\(#[a-zA-Z_][a-zA-Z0-9_:.-]*\)$").unwrap());
    let lower = value.to_ascii_lowercase();
    value.encode_utf16().count() <= 60000
        && !value.contains(['<', '>', '\\'])
        && !["javascript", "data:", "http:", "https:", "//"]
            .iter()
            .any(|entry| lower.contains(entry))
        && (!URL_CALL.is_match(value) || LOCAL_URL.is_match(value))
}

fn escape_xml(value: &str, out: &mut String) {
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
}

pub(crate) fn request(
    mut value: Value,
    required: &[(&str, Rule)],
    optional: &[(&str, Rule)],
) -> ApiResult<Value> {
    if object(&mut value, required, optional) {
        Ok(value)
    } else {
        Err(Error::invalid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn card(id: &str, categories: Value) -> Value {
        json!({"id": id, "title": "Сохранённая карточка", "url": "", "username": "", "password": "",
            "notes": "", "categoryId": "", "categoryIds": categories, "favorite": false,
            "createdAt": "2026-01-01T10:00:00Z", "updatedAt": "2026-01-01T10:00:00Z"})
    }

    #[test]
    fn restricted_save_preserves_hidden_cards_and_blocks_scope_changes() {
        let visible = card("10101010-1010-4010-8010-101010101010", json!(["view"]));
        let hidden = card("20202020-2020-4020-8020-202020202020", json!(["secret"]));
        let original = json!({"version":1,"categories":[{"id":"view"}, {"id":"secret"}],"entries":[visible,hidden]});
        let allowed = vec!["view".into()];
        let mut candidate = restrict(&original, Some(&allowed));
        assert_eq!(candidate["entries"].as_array().unwrap().len(), 1);
        assert!(candidate.get("subscriptionPayments").is_none());
        candidate["entries"][0]["title"] = json!("Новое название");
        let merged = merge(&original, candidate.clone(), Some(&allowed))
            .ok()
            .unwrap();
        assert_eq!(merged["entries"][0], hidden);
        assert_eq!(merged["entries"][1]["title"], "Новое название");
        candidate["entries"][0]["categoryIds"] = json!(["view", "secret"]);
        assert!(merge(&original, candidate, Some(&allowed)).is_err());
    }

    #[test]
    fn svg_drops_script_handlers_and_external_links_but_keeps_local_paint() {
        let mut input = json!(
            r##"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script><path onclick="alert(1)" fill="url(#gradient)"/><use href="https://invalid/p.svg#id"/><title>&lt;label&gt;</title></svg>"##
        );
        assert!(svg(&mut input));
        let output = input.as_str().unwrap();
        assert!(!output.contains("script"));
        assert!(!output.contains("onclick"));
        assert!(!output.contains("invalid"));
        assert!(output.contains("url(#gradient)"));
        assert!(output.contains("&lt;label&gt;"));
        let mut external = json!(
            r#"<!DOCTYPE svg [<!ENTITY x SYSTEM 'file:///etc/hosts'>]><svg><title>&x;</title></svg>"#
        );
        assert!(!svg(&mut external));
    }
}
