use gienah_iot_server::config::ServerConfig;
use gienah_iot_server::start_server;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("gienah_iot_server=info,tower_http=info")),
        )
        .init();

    let config = ServerConfig::from_env();
    let server = start_server(config).await?;
    info!(
        "Ready | HTTP API: http://{} | MQTT 3.1.1 Broker: tcp://{}",
        server.http_addr, server.mqtt_addr
    );

    tokio::signal::ctrl_c().await?;
    info!("Received Ctrl+C, shutting down gracefully...");
    server.shutdown().await;
    Ok(())
}
