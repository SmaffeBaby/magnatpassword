use reqwest::Method;
use serde_json::Value;

use crate::App;

pub(crate) struct Failure {
    pub(crate) message: String,
    pub(crate) code: String,
    pub(crate) rejected: bool,
}

impl Failure {
    fn uncertain() -> Self {
        Self {
            message: String::new(),
            code: String::new(),
            rejected: false,
        }
    }
}

pub(crate) async fn rpc(app: &App, function: &str, data: Value) -> Result<Value, Failure> {
    let path = format!("/rest/v1/rpc/{function}");
    let response = app
        .request(Method::POST, &path)
        .json(&data)
        .send()
        .await
        .map_err(|_| Failure::uncertain())?;
    let status = response.status();
    if status.is_success() {
        if status == reqwest::StatusCode::NO_CONTENT {
            return Ok(Value::Null);
        }
        return response.json().await.map_err(|_| Failure::uncertain());
    }
    let body = response.json::<Value>().await.unwrap_or_default();
    Err(Failure {
        message: body["message"].as_str().unwrap_or_default().into(),
        code: body["code"].as_str().unwrap_or_default().into(),
        rejected: status.is_client_error() && body.get("code").is_some(),
    })
}
