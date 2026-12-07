pub mod auth;
pub mod chatbot;
pub mod config;
pub mod db;
pub mod drive;
pub mod messaging;
pub mod sqlx;
pub mod views;
pub mod web;
pub mod whatsapp;

use config::Config;
use sqlx::PgPool;
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct AppState(pub Arc<Inner>);
#[derive(Clone)]
pub struct ServiceEndpoints {
    pub oauth_authorize: String,
    pub oauth_token: String,
    pub oauth_userinfo: String,
    pub drive_files: String,
    pub drive_upload: String,
    pub gemini_models: String,
}
impl Default for ServiceEndpoints {
    fn default() -> Self {
        Self {
            oauth_authorize: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            oauth_token: "https://oauth2.googleapis.com/token".into(),
            oauth_userinfo: "https://www.googleapis.com/oauth2/v2/userinfo".into(),
            drive_files: "https://www.googleapis.com/drive/v3/files".into(),
            drive_upload: "https://www.googleapis.com/upload/drive/v3/files".into(),
            gemini_models: "https://generativelanguage.googleapis.com/v1beta/models".into(),
        }
    }
}
pub struct Inner {
    pub services: ServiceEndpoints,
    pub config: Config,
    pub pool: PgPool,
    pub templates: minijinja::Environment<'static>,
    pub http: reqwest::Client,
    pub wa: Mutex<messaging::Sessions>,
    pub whatsapp: whatsapp::WhatsApp,
    pub drive_token: Mutex<Option<(String, i64)>>,
}
impl std::ops::Deref for AppState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}
impl AppState {
    pub fn new(config: Config, pool: PgPool) -> anyhow::Result<Self> {
        Self::with_services(config, pool, ServiceEndpoints::default())
    }
    pub fn with_services(
        config: Config,
        pool: PgPool,
        services: ServiceEndpoints,
    ) -> anyhow::Result<Self> {
        let templates = views::environment(&config)?;
        Ok(Self(Arc::new(Inner {
            services,
            config,
            pool,
            templates,
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()?,
            wa: Mutex::new(Default::default()),
            whatsapp: Default::default(),
            drive_token: Mutex::new(None),
        })))
    }
}

pub fn router(state: AppState) -> axum::Router {
    use axum::{Router, extract::DefaultBodyLimit, routing::any};
    let base = Router::new()
        .route("/", any(web::dispatch))
        .route("/{*path}", any(web::dispatch))
        .nest_service("/static", tower_http::services::ServeDir::new("static"))
        .layer(DefaultBodyLimit::max(50 * 1024 * 1024));
    // Both proxy modes are supported: prefix retained or stripped upstream.
    let app = if state.config.root_path.is_empty() {
        base
    } else {
        Router::new()
            .nest(&state.config.root_path, base.clone())
            .merge(base)
    };
    app.layer(tower_http::trace::TraceLayer::new_for_http())
        .with_state(state)
}
