#[tokio::main]
async fn main() -> anyhow::Result<()> {
    use simetri_rust::{AppState, config::Config, db, sqlx};
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "simetri_rust=info,tower_http=info".into()),
        )
        .init();
    let config = Config::load()?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect(&config.database_url)
        .await?;
    if std::env::args().any(|a| a == "--init-db") {
        sqlx::raw_sql(include_str!("../migrations/001_schema.sql"))
            .execute(&pool)
            .await?;
        db::seed(&pool, &config.initial_admin).await?;
        tracing::info!("Skema dan master data telah diinisialisasi");
        return Ok(());
    }
    let address = format!("{}:{}", config.host, config.port);
    let state = AppState::new(config, pool)?;
    let listener = tokio::net::TcpListener::bind(&address).await?;
    if state.config.wa_mode == "native"
        && let Err(error) = state.whatsapp.start(&state).await
    {
        tracing::error!(%error, "WhatsApp belum dapat dimulai; coba melalui halaman admin");
    }
    tracing::info!(%address, "SIMETRI Rust siap");
    let result = axum::serve(
        listener,
        simetri_rust::router(state.clone())
            .into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await;
    if let Err(error) = state.whatsapp.stop().await {
        tracing::warn!(%error, "Shutdown WhatsApp belum selesai");
    }
    result?;
    Ok(())
}

async fn shutdown_signal() {
    let interrupt = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = interrupt => {}, _ = terminate => {} }
}
