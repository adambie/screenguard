#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // The database holds the admin password hash: files the server creates are
    // its own only (#44).
    common::private_files::private_umask();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    server::run().await
}
