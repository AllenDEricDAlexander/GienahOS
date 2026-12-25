pub mod auth;
pub mod config;
pub mod models;
pub mod mqtt_broker;
pub mod mqtt_codec;
pub mod routes;
pub mod services;

use auth::AuthService;
use config::ServerConfig;
use mqtt_broker::EmbeddedMqttBroker;
use services::{AppState, CommandPublisher};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::info;

pub struct RunningServer {
    pub http_addr: SocketAddr,
    pub mqtt_addr: SocketAddr,
    pub state: Arc<AppState>,
    shutdown_tx: watch::Sender<bool>,
    http_task: tokio::task::JoinHandle<()>,
    mqtt_task: tokio::task::JoinHandle<()>,
}

impl RunningServer {
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.http_task.await;
        let _ = self.mqtt_task.await;
    }
}

pub async fn start_server(config: ServerConfig) -> io::Result<RunningServer> {
    let auth = AuthService::new(
        config.admin_username,
        config.default_password,
        config.auth_store_path,
    );
    let state = AppState::new(auth);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // 1. Bind & start Embedded MQTT 3.1.1 Broker
    let (broker, mqtt_addr, mqtt_task) =
        EmbeddedMqttBroker::bind_and_start(config.mqtt_addr, Arc::clone(&state), shutdown_rx.clone())
            .await?;
    state.set_publisher(broker as Arc<dyn CommandPublisher>);

    // 2. Bind & start Axum HTTP API (+ optional static React dist fallback)
    let http_listener = TcpListener::bind(config.http_addr).await?;
    let http_addr = http_listener.local_addr()?;
    state.set_http_port(http_addr.port());

    let app = routes::build_router(Arc::clone(&state), config.frontend_dist_dir);
    info!("GienahOS Rust Axum Backend listening on http://{}", http_addr);

    let mut http_shutdown = shutdown_rx;
    let http_task = tokio::spawn(async move {
        let _ = axum::serve(http_listener, app)
            .with_graceful_shutdown(async move {
                while !*http_shutdown.borrow() {
                    if http_shutdown.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
    });

    Ok(RunningServer {
        http_addr,
        mqtt_addr,
        state,
        shutdown_tx,
        http_task,
        mqtt_task,
    })
}
