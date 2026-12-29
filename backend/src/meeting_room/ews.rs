// Read-only Exchange Web Services subset for the single Beseda room.
use super::{App, TABLE, read};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use reqwest::Method;
use roxmltree::{Document, Node};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

const ROOM: &str = "room@magnat.local";
const SOAP: &str = "http://schemas.xmlsoap.org/soap/envelope/";
const M: &str = "http://schemas.microsoft.com/exchange/services/2006/messages";
const T: &str = "http://schemas.microsoft.com/exchange/services/2006/types";
const FOLDER: &str = "TWFnbmF0Um9vbQ==";

fn authorized(token: &str, headers: &HeaderMap) -> bool {
    let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
        .and_then(|v| STANDARD.decode(v).ok())
    else {
        return false;
    };
    let Some(password) = value.strip_prefix(b"room@magnat.local:") else {
        return false;
    };
    token.len() == 64
        && token.bytes().all(|c| c.is_ascii_hexdigit())
        && bool::from(Sha256::digest(token).ct_eq(&Sha256::digest(password)))
}

#[derive(Deserialize)]
struct Meeting {
    id: Uuid,
    revision: i32,
    booking_date: NaiveDate,
    starts_at: NaiveTime,
    ends_at: NaiveTime,
    title: String,
}

fn escape(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\t' | '\r' | '\n'))
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn appointment(entry: &Meeting) -> String {
    let date = entry.booking_date;
    let utc = |time| {
        (date.and_time(time) - Duration::hours(3))
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string()
    };
    let start = utc(entry.starts_at);
    let end = utc(entry.ends_at);
    let id = STANDARD.encode(entry.id.as_bytes());
    let change = STANDARD.encode(entry.revision.to_be_bytes());
    let title = escape(&entry.title);
    let uid = entry.id;
    format!(
        r#"<t:CalendarItem>
        <t:ItemId Id="{id}" ChangeKey="{change}"/>
        <t:ParentFolderId Id="{FOLDER}"/>
        <t:ItemClass>IPM.Appointment</t:ItemClass>
        <t:Subject>{title}</t:Subject><t:Sensitivity>Normal</t:Sensitivity>
        <t:UID>{uid}</t:UID><t:Start>{start}</t:Start><t:End>{end}</t:End>
        <t:IsAllDayEvent>false</t:IsAllDayEvent><t:LegacyFreeBusyStatus>Busy</t:LegacyFreeBusyStatus>
        <t:Location>Переговорная</t:Location><t:IsMeeting>true</t:IsMeeting>
        <t:IsCancelled>false</t:IsCancelled><t:IsRecurring>false</t:IsRecurring>
        <t:CalendarItemType>Single</t:CalendarItemType>
        <t:Organizer><t:Mailbox><t:Name>Переговорная</t:Name><t:EmailAddress>{ROOM}</t:EmailAddress></t:Mailbox></t:Organizer>
    </t:CalendarItem>"#
    )
}

fn response(operation: &str, messages: String) -> Response {
    let xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
        <s:Envelope xmlns:s="{SOAP}" xmlns:m="{M}" xmlns:t="{T}">
        <s:Header><t:ServerVersionInfo MajorVersion="15" MinorVersion="1" MajorBuildNumber="2507" MinorBuildNumber="0" Version="Exchange2016"/></s:Header>
        <s:Body><m:{operation}Response><m:ResponseMessages>{messages}</m:ResponseMessages>
        </m:{operation}Response></s:Body></s:Envelope>"#
    );
    (
        [
            (header::CONTENT_TYPE, "text/xml; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        xml,
    )
        .into_response()
}

fn message(op: &str, code: &str, payload: &str) -> String {
    let class = if code == "NoError" {
        "Success"
    } else {
        "Error"
    };
    format!(
        r#"<m:{op}ResponseMessage ResponseClass="{class}"><m:ResponseCode>{code}</m:ResponseCode>{payload}</m:{op}ResponseMessage>"#
    )
}

fn room_folder(request: Node) -> bool {
    request.descendants().any(|node| {
        (node.has_tag_name((T, "DistinguishedFolderId"))
            && node.attribute("Id") == Some("calendar"))
            || (node.has_tag_name((T, "FolderId")) && node.attribute("Id") == Some(FOLDER))
    }) && request
        .descendants()
        .filter(|node| node.has_tag_name((T, "EmailAddress")))
        .all(|node| node.text().unwrap_or_default().eq_ignore_ascii_case(ROOM))
}

// CalendarView times are UTC or have an explicit offset. Convert to Magnat's Moscow wall clock.
fn moscow(value: &str) -> Option<NaiveDateTime> {
    DateTime::parse_from_rfc3339(value)
        .ok()?
        .naive_utc()
        .checked_add_signed(Duration::hours(3))
}

// Beseda probes the room mailbox separately from its regular CalendarView poll.
fn resolve_room(request: Node) -> Response {
    let op = "ResolveNames";
    let address = request
        .children()
        .find(|node| node.has_tag_name((M, "UnresolvedEntry")))
        .and_then(|node| node.text())
        .unwrap_or_default()
        .trim();
    let email = address
        .split_once(':')
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("smtp"))
        .map_or(address, |(_, email)| email);
    if !email.eq_ignore_ascii_case(ROOM) {
        return response(op, message(op, "ErrorNameResolutionNoResults", ""));
    }
    let result = format!(
        r#"<m:ResolutionSet TotalItemsInView="1" IncludesLastItemInRange="true">
            <t:Resolution><t:Mailbox>
                <t:Name>Переговорная</t:Name><t:EmailAddress>{ROOM}</t:EmailAddress>
                <t:RoutingType>SMTP</t:RoutingType><t:MailboxType>Mailbox</t:MailboxType>
            </t:Mailbox></t:Resolution>
        </m:ResolutionSet>"#
    );
    response(op, message(op, "NoError", &result))
}

fn render(request: Node, rows: &[Meeting]) -> Response {
    let op = request.tag_name().name();
    match op {
        "ResolveNames" => resolve_room(request),
        "GetFolder" if room_folder(request) => response(
            op,
            message(
                op,
                "NoError",
                &format!(
                    r#"<m:Folders><t:CalendarFolder>
                    <t:FolderId Id="{FOLDER}" ChangeKey="AQ=="/>
                    <t:FolderClass>IPF.Appointment</t:FolderClass>
                    <t:DisplayName>Переговорная</t:DisplayName>
                    <t:EffectiveRights>
                        <t:CreateAssociated>false</t:CreateAssociated>
                        <t:CreateContents>false</t:CreateContents>
                        <t:CreateHierarchy>false</t:CreateHierarchy>
                        <t:Delete>false</t:Delete><t:Modify>false</t:Modify><t:Read>true</t:Read>
                    </t:EffectiveRights>
                </t:CalendarFolder></m:Folders>"#
                ),
            ),
        ),
        "FindItem" if room_folder(request) => {
            let Some(view) = request
                .children()
                .find(|n| n.has_tag_name((M, "CalendarView")))
            else {
                return response(op, message(op, "ErrorInvalidRequest", ""));
            };
            let (Some(from), Some(to)) = (
                view.attribute("StartDate").and_then(moscow),
                view.attribute("EndDate").and_then(moscow),
            ) else {
                return response(op, message(op, "ErrorInvalidRequest", ""));
            };
            if from >= to {
                return response(op, message(op, "ErrorInvalidRequest", ""));
            }
            let mut items = rows.iter().filter(|row| {
                row.booking_date.and_time(row.starts_at) < to
                    && row.booking_date.and_time(row.ends_at) > from
            });
            let limit = view
                .attribute("MaxEntriesReturned")
                .and_then(|v| v.parse().ok())
                .unwrap_or(rows.len());
            let found: Vec<_> = items.by_ref().take(limit).map(appointment).collect();
            let complete = items.next().is_none();
            let count = found.len();
            let body = found.concat();
            response(
                op,
                message(
                    op,
                    "NoError",
                    &format!(
                        r#"<m:RootFolder TotalItemsInView="{count}" IncludesLastItemInRange="{complete}"><t:Items>{body}</t:Items></m:RootFolder>"#
                    ),
                ),
            )
        }
        "GetItem" => {
            let mut messages = String::new();
            for node in request
                .descendants()
                .filter(|n| n.has_tag_name((T, "ItemId")))
            {
                let id = node
                    .attribute("Id")
                    .and_then(|v| STANDARD.decode(v).ok())
                    .and_then(|bytes| Uuid::from_slice(&bytes).ok());
                if let Some(row) = rows.iter().find(|row| Some(row.id) == id) {
                    messages.push_str(&message(
                        op,
                        "NoError",
                        &format!("<m:Items>{}</m:Items>", appointment(row)),
                    ));
                } else {
                    messages.push_str(&message(op, "ErrorItemNotFound", ""));
                }
            }
            response(op, messages)
        }
        "GetFolder" | "FindItem" => response(op, message(op, "ErrorFolderNotFound", "")),
        _ => StatusCode::FORBIDDEN.into_response(),
    }
}

pub(super) async fn calendar(State(app): State<App>, headers: HeaderMap, body: String) -> Response {
    if !authorized(&app.room_display_token, &headers) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, r#"Basic realm="Magnat Room""#)],
        )
            .into_response();
    }
    let options = roxmltree::ParsingOptions {
        nodes_limit: 4096,
        ..Default::default()
    };
    let Ok(doc) = Document::parse_with_options(&body, options) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(request) = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name((SOAP, "Body")))
        .and_then(|body| body.children().find(Node::is_element))
        .filter(|node| node.tag_name().namespace() == Some(M))
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !matches!(request.tag_name().name(), "FindItem" | "GetItem") {
        return render(request, &[]);
    }
    // 15 days at a minimum of one minute per booking can exceed PostgREST's page size.
    let today = (Utc::now() + Duration::hours(3)).date_naive();
    let until = today + Duration::days(14);
    let mut rows = Vec::new();
    loop {
        let query = app.request(Method::GET, TABLE).query(&[
            ("select", "id,revision,booking_date,starts_at,ends_at,title"),
            ("booking_date", &format!("gte.{today}")),
            ("booking_date", &format!("lte.{until}")),
            ("order", "booking_date.asc,starts_at.asc"),
            ("limit", "500"),
            ("offset", &rows.len().to_string()),
        ]);
        let Ok(page) = read::<Vec<Meeting>>(query).await else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let last = page.len() < 500;
        rows.extend(page);
        if last {
            return render(request, &rows);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[test]
    fn only_accepts_the_room_account_and_a_configured_secret() {
        let token = "ab".repeat(32);
        let mut headers = HeaderMap::new();
        assert!(!authorized(&token, &headers));
        for user in ["other", ROOM] {
            let value = STANDARD.encode(format!("{user}:{token}"));
            headers.insert(
                header::AUTHORIZATION,
                format!("Basic {value}").parse().unwrap(),
            );
            assert!(!authorized("", &headers));
            assert!(!authorized(&"cd".repeat(32), &headers));
            assert_eq!(authorized(&token, &headers), user == ROOM);
        }
    }

    async fn call(request: &str, bookings: &[Meeting]) -> String {
        let xml = format!(
            r#"<s:Envelope xmlns:s="{SOAP}" xmlns:m="{M}" xmlns:t="{T}"><s:Body>{request}</s:Body></s:Envelope>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let operation = doc
            .root_element()
            .first_element_child()
            .unwrap()
            .first_element_child()
            .unwrap();
        let result = render(operation, bookings);
        let bytes = to_bytes(result.into_body(), 65536).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn calendar_view_is_half_open_and_get_item_uses_the_same_id() {
        let rows = [Meeting {
            id: Uuid::new_v4(),
            revision: 1,
            booking_date: NaiveDate::from_ymd_opt(2026, 12, 29).unwrap(),
            starts_at: NaiveTime::from_hms_opt(11, 0, 0).unwrap(),
            ends_at: NaiveTime::from_hms_opt(12, 0, 0).unwrap(),
            title: "План & <обзор>".into(),
        }];
        let view = |start: &str, end: &str| {
            format!(
                r#"<m:FindItem><m:CalendarView StartDate="2026-12-29T{start}" EndDate="2026-12-29T{end}"/><m:ParentFolderIds><t:DistinguishedFolderId Id="calendar"/></m:ParentFolderIds></m:FindItem>"#
            )
        };
        let result = call(&view("11:00:00+03:00", "09:00:00Z"), &rows).await;
        let doc = Document::parse(&result).unwrap();
        let field = |name| {
            doc.descendants()
                .find(|n| n.has_tag_name((T, name)))
                .unwrap()
        };
        assert_eq!(field("Subject").text(), Some("План & <обзор>"));
        assert_eq!(field("Start").text(), Some("2026-12-29T08:00:00Z"));
        assert_eq!(field("End").text(), Some("2026-12-29T09:00:00Z"));
        let id = field("ItemId").attribute("Id").unwrap();
        let detail = call(
            &format!(r#"<m:GetItem><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#),
            &rows,
        )
        .await;
        assert!(detail.contains("План &amp; &lt;обзор&gt;"));
        for window in [
            view("07:00:00Z", "08:00:00Z"),
            view("09:00:00Z", "10:00:00Z"),
        ] {
            assert!(
                call(&window, &rows)
                    .await
                    .contains("TotalItemsInView=\"0\"")
            );
        }
    }

    #[tokio::test]
    async fn resolves_only_the_configured_room() {
        for address in [
            ROOM,
            "SMTP:ROOM@magnat.local",
            "other@magnat.local",
            "room",
            "",
        ] {
            let xml = call(&format!(
                r#"<m:ResolveNames SearchScope="ActiveDirectory"><m:UnresolvedEntry>{address}</m:UnresolvedEntry></m:ResolveNames>"#
            ), &[]).await;
            let doc = Document::parse(&xml).unwrap();
            let email = doc
                .descendants()
                .find(|node| node.has_tag_name((T, "EmailAddress")));
            if address == ROOM || address.starts_with("SMTP:") {
                assert_eq!(email.and_then(|node| node.text()), Some(ROOM));
                assert!(xml.contains("NoError"));
            } else {
                assert!(email.is_none());
                assert!(xml.contains("ErrorNameResolutionNoResults"));
            }
        }
    }

    #[tokio::test]
    async fn rejects_mutations_and_other_rooms() {
        assert!(call("<m:DeleteItem/>", &[]).await.is_empty());
        let other = r#"<m:GetFolder><m:FolderIds><t:DistinguishedFolderId Id="calendar"><t:Mailbox><t:EmailAddress>other@magnat.local</t:EmailAddress></t:Mailbox></t:DistinguishedFolderId></m:FolderIds></m:GetFolder>"#;
        assert!(call(other, &[]).await.contains("ErrorFolderNotFound"));
    }
}
