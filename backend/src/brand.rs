use std::sync::LazyLock;

use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
};
use regex::Regex;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ApiResult, App, Error, read};

pub(crate) static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[A-Za-z0-9_'+-]+\.)*[A-Za-z0-9_'+-]*[A-Za-z0-9_+-]@(?:[A-Za-z0-9][A-Za-z0-9-]*\.)+[A-Za-z]{2,}$").unwrap()
});
static DOMAIN_LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$").unwrap());

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoginEmail {
    email: String,
}

pub(crate) async fn login(
    State(app): State<App>,
    body: Result<Json<LoginEmail>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let invalid = || Error(StatusCode::BAD_REQUEST, "Некорректный email");
    let Json(body) = body.map_err(|_| invalid())?;
    if body.email.len() > 254 || !EMAIL.is_match(&body.email) {
        return Err(invalid());
    }
    let email = body.email.to_ascii_lowercase();
    let value: Option<String> = read(
        app.request(Method::POST, "/rest/v1/rpc/login_brand")
            .json(&json!({ "p_email": email })),
    )
    .await
    .map_err(|_| Error::unavailable("Не удалось определить оформление"))?;
    let domain = email.split_once('@').unwrap().1;
    let brand = match value.as_deref() {
        Some(brand @ ("light" | "magnat")) => brand,
        _ if (domain == "lightdigital.ru" || domain.ends_with(".lightdigital.ru"))
            && domain.split('.').all(|label| DOMAIN_LABEL.is_match(label)) =>
        {
            "light"
        }
        _ => "magnat",
    };
    Ok(Json(json!({ "brand": brand })))
}
