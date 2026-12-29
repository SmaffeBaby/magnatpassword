mod admin;
mod assistant;
mod assistant_chat;
mod auth;
mod brand;
mod card_migrations;
mod cards;
mod chat_forward;
mod chat_messages;
mod chats;
mod contract_files;
mod crypto;
mod devices;
mod document_exports;
mod document_templates;
mod finance_reports;
mod kaban;
mod kaban_files;
mod kaban_history;
mod meeting_room;
mod notifications;
mod office_files;
mod office_templates;
mod password_reset;
mod personal_vault;
mod postgrest;
mod profile;
mod project_closing;
mod project_companies;
mod project_contracts;
mod project_document_archive;
mod project_documents;
mod project_estimates;
mod project_execution;
mod project_inputs;
mod project_passwords;
mod project_process;
mod projects;
mod qr;
mod registry_contracts;
mod releases;
mod renderers;
mod spaces;
mod team;
mod updates;
mod vault_data;
mod vault_sources;
mod vaults;

use std::{env, io, net::SocketAddr, path::PathBuf, time::Duration};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderValue, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use reqwest::{Client, Method, RequestBuilder, Url};
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::{net::TcpListener, signal};

#[derive(Clone)]
struct App {
    http: Client,
    supabase: Url,
    service_key: String,
    redis: ConnectionManager,
    releases: PathBuf,
    release_token: String,
    room_display_token: String,
    vault_key: Option<[u8; 32]>,
    server_origin: Option<String>,
}

impl App {
    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.http
            .request(
                method,
                self.supabase.join(path).expect("fixed Supabase path"),
            )
            .header("apikey", &self.service_key)
            .bearer_auth(&self.service_key)
    }
}

struct Error(StatusCode, &'static str);

impl Error {
    fn unavailable(message: &'static str) -> Self {
        Self(StatusCode::SERVICE_UNAVAILABLE, message)
    }

    fn invalid() -> Self {
        Self(StatusCode::BAD_REQUEST, "Некорректные данные запроса")
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (
            self.0,
            Json(json!({
                "statusCode": self.0.as_u16(),
                "statusMessage": self.0.canonical_reason(),
                "message": self.1
            })),
        )
            .into_response()
    }
}

type ApiResult<T> = Result<T, Error>;

async fn read<T: DeserializeOwned>(request: RequestBuilder) -> reqwest::Result<T> {
    request.send().await?.error_for_status()?.json().await
}

async fn app_version(headers: axum::http::HeaderMap) -> ApiResult<Json<serde_json::Value>> {
    let version = headers
        .get("x-magnat-web-build-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty() && value.len() <= 256)
        .ok_or_else(|| Error::unavailable("Версия веб-приложения недоступна"))?;
    Ok(Json(json!({"version": version})))
}

async fn health(State(app): State<App>) -> impl IntoResponse {
    let ok = app
        .request(Method::HEAD, "/rest/v1/site_admins")
        .query(&[("select", "user_id"), ("limit", "1")])
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success());
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(json!({
            "ok": ok,
            "service": "magnat-password",
            "database": if ok { "reachable" } else { "unavailable" }
        })),
    )
}

async fn ready(State(app): State<App>) -> StatusCode {
    let mut redis = app.redis.clone();
    let ping = redis::cmd("PING");
    let (database, cache) = tokio::join!(
        health(State(app)),
        tokio::time::timeout(
            Duration::from_secs(1),
            ping.query_async::<String>(&mut redis)
        ),
    );
    if database.into_response().status().is_success() && matches!(cache, Ok(Ok(_))) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

fn router(app: App) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/app-version", get(app_version))
        .route("/_ready", get(ready))
        .route("/api/releases/latest", get(releases::latest))
        .route("/api/releases/files/{version}/{asset}", get(releases::file))
        .route("/api/releases/plan", get(releases::plan))
        .route(
            "/api/profile/home-layout",
            get(profile::get_layout).put(profile::save_layout),
        )
        .route(
            "/api/profile/access",
            get(profile::get_access).put(profile::save_access),
        )
        .route(
            "/api/profile/devices",
            get(devices::list).post(devices::touch),
        )
        .route(
            "/api/profile/devices/others",
            delete(devices::revoke_others),
        )
        .route("/api/profile/devices/{id}", delete(devices::revoke))
        .route("/api/auth/brand", post(brand::login))
        .merge(qr::routes())
        .merge(projects::routes())
        .merge(assistant::routes())
        .merge(assistant_chat::routes())
        .merge(finance_reports::routes())
        .merge(card_migrations::routes())
        .merge(project_companies::routes())
        .merge(contract_files::routes())
        .merge(registry_contracts::routes())
        .merge(document_templates::routes())
        .merge(document_exports::routes())
        .merge(project_passwords::routes())
        .merge(project_inputs::routes())
        .merge(project_estimates::routes())
        .merge(project_execution::routes())
        .merge(project_closing::routes())
        .merge(project_process::routes())
        .merge(project_contracts::routes())
        .merge(project_documents::routes())
        .merge(project_document_archive::routes())
        .merge(team::routes())
        .merge(spaces::routes())
        .merge(admin::routes())
        .merge(notifications::routes())
        .merge(meeting_room::routes())
        .merge(office_templates::routes())
        .merge(office_files::routes())
        .merge(vaults::routes())
        .merge(personal_vault::routes())
        .merge(cards::routes())
        .merge(chats::routes())
        .merge(kaban::routes())
        .merge(kaban_history::routes())
        .merge(kaban_files::routes())
        .merge(password_reset::routes())
        .route("/api/admin/me", get(auth::admin_me))
        .route("/api/assistant/updates", get(updates::list))
        .route(
            "/api/admin/assistant/updates",
            axum::routing::put(updates::save),
        )
        .route(
            "/api/admin/releases",
            get(releases::admin_plan).put(releases::save_plan),
        )
        .route("/api/projects/access", get(profile::projects_access))
        .layer(middleware::map_response(
            |mut response: Response| async move {
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, no-store"),
                );
                response
            },
        ))
        .with_state(app)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address: SocketAddr = env::var("MAGNAT_BACKEND_BIND")
        .unwrap_or_else(|_| "127.0.0.1:3100".into())
        .parse()?;
    if env::args().nth(1).as_deref() == Some("--healthcheck") {
        let local = if address.is_ipv6() {
            "[::1]"
        } else {
            "127.0.0.1"
        };
        Client::builder()
            .timeout(Duration::from_secs(7))
            .no_proxy()
            .build()?
            .get(format!("http://{local}:{}/_ready", address.port()))
            .send()
            .await?
            .error_for_status()?;
        return Ok(());
    }
    let redis = redis::Client::open(
        env::var("MAGNAT_REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into()),
    )?;
    let service_key = env::var("NUXT_SUPABASE_SERVICE_ROLE_KEY")?;
    if service_key.is_empty() {
        return Err(io::Error::other("NUXT_SUPABASE_SERVICE_ROLE_KEY is empty").into());
    }
    let app = App {
        http: Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()?,
        supabase: env::var("NUXT_SUPABASE_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:8003".into())
            .parse()?,
        service_key,
        redis: ConnectionManager::new_lazy_with_config(
            redis,
            ConnectionManagerConfig::new()
                .set_connection_timeout(Some(Duration::from_millis(500)))
                .set_response_timeout(Some(Duration::from_millis(500))),
        )?,
        releases: env::var_os("NUXT_RELEASES_DIRECTORY")
            .unwrap_or_default()
            .into(),
        release_token: env::var("NUXT_RELEASES_BUILD_TOKEN").unwrap_or_default(),
        room_display_token: env::var("MAGNAT_ROOM_DISPLAY_TOKEN").unwrap_or_default(),
        vault_key: env::var("NUXT_SHARED_VAULT_KEY")
            .ok()
            .and_then(|value| crypto::master_key(&value)),
        server_origin: env::var("MAGNAT_SERVER_URL")
            .ok()
            .filter(|value| !value.is_empty()),
    };
    let listener = TcpListener::bind(address).await?;
    eprintln!("Magnat backend listening on {}", listener.local_addr()?);
    axum::serve(
        listener,
        router(app).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown())
    .await?;
    Ok(())
}

async fn shutdown() {
    #[cfg(unix)]
    if let Ok(mut terminate) = signal::unix::signal(signal::unix::SignalKind::terminate()) {
        tokio::select! {
            _ = signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
        return;
    }
    let _ = signal::ctrl_c().await;
}
