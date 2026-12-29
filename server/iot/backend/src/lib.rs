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
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use mqtt_broker::EmbeddedMqttBroker;
use services::{AppState, CommandPublisher};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

const CONNECTION_GRACE: Duration = Duration::from_secs(2);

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
        let (http, mqtt, panel) = tokio::join!(self.http_task, self.mqtt_task, self.panel_task);
        for result in [http, mqtt, panel] {
            if let Err(error) = result {
                warn!("[Server] Task failed during shutdown: {error}");
            }
        }
        // Drop the publisher's Arc<AppState> and release the SQLite store.
        self.state.publisher.write().take();
    }
}

pub async fn start_server(config: ServerConfig) -> io::Result<RunningServer> {
    let auth = AuthService::new(
        config.admin_username,
        config.default_password,
        config.auth_store_path,
    )?;
    let panel = panel::PanelService::open(config.panel_store_path.as_deref())?;
    let state = AppState::new(auth, panel);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Bind HTTP before spawning the broker. Failure does not leave an
    // MQTT listener running after a failed server startup.
    let http_listener = TcpListener::bind(config.http_addr).await?;
    let http_addr = http_listener.local_addr()?;
    state.set_http_port(http_addr.port());
    let (broker, mqtt_addr, mqtt_task) = EmbeddedMqttBroker::bind_and_start(
        config.mqtt_addr,
        Arc::clone(&state),
        shutdown_rx.clone(),
    )
    .await?;
    state.set_publisher(broker as Arc<dyn CommandPublisher>);

    let app = routes::build_router(
        Arc::clone(&state),
        config.frontend_dist_dir,
        shutdown_rx.clone(),
    );
    info!(
        "GienahOS Rust Axum Backend listening on http://{}",
        http_addr
    );

    // Detect stale serial/telemetry sessions and finish uncertain commands
    // even when no MQTT packet or HTTP request arrives.
    let panel_state = Arc::clone(&state);
    let mut panel_shutdown = shutdown_rx.clone();
    let panel_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(250));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = wait_for_shutdown(&mut panel_shutdown) => break,
                _ = interval.tick() => panel_state.notify_panel(panel_state.panel.maintain()),
            }
        }
    });

    let http_task = tokio::spawn(serve_http(http_listener, app, shutdown_rx));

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

/// A receiver created after shutdown began also observes the stop signal.
pub(crate) async fn wait_for_shutdown(shutdown: &mut watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|stopping| *stopping).await;
}

async fn serve_http(
    listener: TcpListener,
    router: axum::Router,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = wait_for_shutdown(&mut shutdown) => break,
            result = connections.join_next(), if !connections.is_empty() => {
                if let Some(Err(error)) = result {
                    warn!("[HTTP] Connection task failed: {error}");
                }
            }
            result = listener.accept() => match result {
                Ok((stream, _)) => {
                    let mut stop = shutdown.clone();
                    let service = TowerToHyperService::new(router.clone());
                    connections.spawn(async move {
                        let connection = hyper::server::conn::http1::Builder::new()
                            .serve_connection(TokioIo::new(stream), service);
                        tokio::pin!(connection);
                        tokio::select! {
                            biased;
                            _ = wait_for_shutdown(&mut stop) => {
                                connection.as_mut().graceful_shutdown();
                                if tokio::time::timeout(CONNECTION_GRACE, connection).await.is_err() {
                                    debug!("[HTTP] Closing connection after shutdown grace period");
                                }
                            }
                            result = connection.as_mut() => {
                                if let Err(error) = result {
                                    debug!("[HTTP] Connection error: {error}");
                                }
                            }
                        }
                    });
                }
                Err(error) => {
                    warn!("[HTTP] Accept failed: {error}");
                    tokio::select! {
                        _ = wait_for_shutdown(&mut shutdown) => break,
                        _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                    }
                }
            }
        }
    }
    drop(listener);
    while let Some(result) = connections.join_next().await {
        if let Err(error) = result {
            warn!("[HTTP] Connection task failed during shutdown: {error}");
        }
    }
}
