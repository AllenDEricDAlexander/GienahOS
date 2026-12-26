use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub http_addr: SocketAddr,
    pub mqtt_addr: SocketAddr,
    pub admin_username: String,
    pub default_password: String,
    pub auth_store_path: Option<PathBuf>,
    pub panel_store_path: Option<PathBuf>,
    pub frontend_dist_dir: Option<PathBuf>,
}

impl ServerConfig {
    pub fn from_env() -> Self {
        let http_addr = env::var("GIENAH_HTTP_ADDR")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| "0.0.0.0:8080".parse().expect("valid default http addr"));
        let mqtt_addr = env::var("GIENAH_MQTT_ADDR")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| "0.0.0.0:1883".parse().expect("valid default mqtt addr"));
        let admin_username =
            env::var("GIENAH_ADMIN_USER").unwrap_or_else(|_| "admin".to_string());
        let default_password =
            env::var("GIENAH_DEFAULT_PASSWORD").unwrap_or_else(|_| "123456".to_string());
        let auth_store_path = match env::var("GIENAH_AUTH_STORE") {
            Ok(val) if val.trim().is_empty() => None,
            Ok(val) => Some(PathBuf::from(val)),
            Err(_) => Some(PathBuf::from("./data/auth.json")),
        };
        let panel_store_path = match env::var("GIENAH_PANEL_STORE") {
            Ok(val) if val.trim().is_empty() => None,
            Ok(val) => Some(PathBuf::from(val)),
            Err(_) => Some(PathBuf::from("./data/panel.sqlite")),
        };
        let frontend_dist_dir = env::var("GIENAH_FRONTEND_DIST")
            .map(PathBuf::from)
            .ok()
            .or_else(|| Some(PathBuf::from("../frontend/dist")));

        Self {
            http_addr,
            mqtt_addr,
            admin_username,
            default_password,
            auth_store_path,
            panel_store_path,
            frontend_dist_dir,
        }
    }

    pub fn for_test() -> Self {
        Self {
            http_addr: "127.0.0.1:0".parse().unwrap(),
            mqtt_addr: "127.0.0.1:0".parse().unwrap(),
            admin_username: "admin".to_string(),
            default_password: "123456".to_string(),
            auth_store_path: None,
            panel_store_path: None,
            frontend_dist_dir: None,
        }
    }
}
