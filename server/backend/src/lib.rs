pub mod auth;
pub mod config;
pub mod models;
pub mod mqtt_broker;
pub mod mqtt_codec;
pub mod panel;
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
    panel_task: tokio::task::JoinHandle<()>,
}

impl RunningServer {
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.http_task.await;
        let _ = self.mqtt_task.await;
        let _ = self.panel_task.await;
    }
}

pub async fn start_server(config: ServerConfig) -> io::Result<RunningServer> {
    let auth = AuthService::new(
        config.admin_username,
        config.default_password,
        config.auth_store_path,
    );
    let panel = panel::PanelService::open(config.panel_store_path.as_deref())?;
    let state = AppState::new(auth, panel);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Bind HTTP before spawning the broker. Failure does not leave an
    // MQTT listener running after a failed server startup.
    let http_listener = TcpListener::bind(config.http_addr).await?;
    let http_addr = http_listener.local_addr()?;
    state.set_http_port(http_addr.port());
    let (broker, mqtt_addr, mqtt_task) =
        EmbeddedMqttBroker::bind_and_start(config.mqtt_addr, Arc::clone(&state), shutdown_rx.clone())
            .await?;
    state.set_publisher(broker as Arc<dyn CommandPublisher>);

    let app = routes::build_router(Arc::clone(&state), config.frontend_dist_dir);
    info!("GienahOS Rust Axum Backend listening on http://{}", http_addr);

    // Detect stale serial/telemetry sessions and finish uncertain commands
    // even when no MQTT packet or HTTP request arrives.
    let panel_state = Arc::clone(&state);
    let mut panel_shutdown = shutdown_rx.clone();
    let panel_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(250));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = interval.tick() => panel_state.notify_panel(panel_state.panel.maintain()),
                result = panel_shutdown.changed() => {
                    if result.is_err() || *panel_shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    });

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
        panel_task,
    })
}
