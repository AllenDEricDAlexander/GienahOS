use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use parking_lot::Mutex;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tracing::{info, warn};

pub const SESSION_COOKIE: &str = "IOTSESSID";
const SESSION_TTL: Duration = Duration::from_secs(3600);
const LOCK_DURATION: Duration = Duration::from_secs(60);
const KDF_ITERATIONS: usize = 4096;

#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub session_id: String,
    pub csrf_token: String,
    pub expires_at: Instant,
}

#[derive(Debug, Clone)]
pub enum LoginOutcome {
    Success {
        session_id: String,
        csrf_token: String,
        password_changed: bool,
    },
    InvalidCredentials,
    Locked,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAuth {
    salt: String,
    digest: String,
    password_changed: bool,
}

struct AuthInner {
    salt: [u8; 16],
    password_digest: [u8; 32],
    password_changed: bool,
    failed_attempts: u32,
    locked_until: Option<Instant>,
    sessions: HashMap<String, SessionInfo>,
}

pub struct AuthService {
    admin_username: String,
    default_password: String,
    store_path: Option<PathBuf>,
    inner: Mutex<AuthInner>,
}

impl AuthService {
    pub fn new(
        admin_username: String,
        default_password: String,
        store_path: Option<PathBuf>,
    ) -> Self {
        if let Some(ref path) = store_path {
            if path.exists() {
                if let Ok(loaded) = Self::load_from_disk(path) {
                    info!("[Auth] Loaded admin credentials from {}", path.display());
                    return Self {
                        admin_username,
                        default_password,
                        store_path,
                        inner: Mutex::new(loaded),
                    };
                }
            }
        }

        let mut salt = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut salt);
        let password_digest = derive_password(&default_password, &salt);
        let initial = AuthInner {
            salt,
            password_digest,
            password_changed: false,
            failed_attempts: 0,
            locked_until: None,
            sessions: HashMap::new(),
        };
        if let Some(ref path) = store_path {
            Self::persist_to_disk(path, &initial.salt, &initial.password_digest, false);
        }
        info!("[Auth] Initialized default admin account (first-login password change required)");
        Self {
            admin_username,
            default_password,
            store_path,
            inner: Mutex::new(initial),
        }
    }

    pub fn is_password_changed(&self) -> bool {
        self.inner.lock().password_changed
    }

    pub fn login(&self, username: Option<&str>, password: Option<&str>) -> LoginOutcome {
        let mut guard = self.inner.lock();
        let now = Instant::now();
        if let Some(until) = guard.locked_until {
            if now < until {
                return LoginOutcome::Locked;
            }
            guard.locked_until = None;
        }

        let (Some(u), Some(p)) = (username, password) else {
            Self::record_failure(&mut guard, now);
            return LoginOutcome::InvalidCredentials;
        };

        if u != self.admin_username {
            Self::record_failure(&mut guard, now);
            return LoginOutcome::InvalidCredentials;
        }

        let attempted = derive_password(p, &guard.salt);
        if !constant_time_eq(&attempted, &guard.password_digest) {
            Self::record_failure(&mut guard, now);
            return LoginOutcome::InvalidCredentials;
        }

        guard.failed_attempts = 0;
        guard.locked_until = None;
        guard.sessions.retain(|_, s| s.expires_at > now);

        let session_id = random_hex_16();
        let csrf_token = random_hex_16();
        let password_changed = guard.password_changed;
        guard.sessions.insert(
            session_id.clone(),
            SessionInfo {
                session_id: session_id.clone(),
                csrf_token: csrf_token.clone(),
                expires_at: now + SESSION_TTL,
            },
        );
        LoginOutcome::Success {
            session_id,
            csrf_token,
            password_changed,
        }
    }

    pub fn get_session(&self, session_id: Option<&str>) -> Option<SessionInfo> {
        let sid = session_id?.trim();
        if sid.is_empty() {
            return None;
        }
        let mut guard = self.inner.lock();
        let now = Instant::now();
        if let Some(info) = guard.sessions.get(sid) {
            if info.expires_at > now {
                return Some(info.clone());
            }
        }
        guard.sessions.remove(sid);
        None
    }

    pub fn is_valid_csrf(&self, session_id: Option<&str>, csrf_token: Option<&str>) -> bool {
        let (Some(session), Some(token)) = (self.get_session(session_id), csrf_token) else {
            return false;
        };
        constant_time_eq(session.csrf_token.as_bytes(), token.as_bytes())
    }

    pub fn logout(&self, session_id: Option<&str>) {
        if let Some(sid) = session_id {
            self.inner.lock().sessions.remove(sid.trim());
        }
    }

    pub fn change_password(
        &self,
        old_password: Option<&str>,
        new_password: Option<&str>,
        confirm_password: Option<&str>,
    ) -> Result<(), String> {
        let (Some(old_p), Some(new_p), Some(cfm_p)) =
            (old_password, new_password, confirm_password)
        else {
            return Err("参数不能为空".to_string());
        };
        let char_len = new_p.chars().count();
        if !(8..=64).contains(&char_len) {
            return Err("新密码长度需在 8～64 个字符之间".to_string());
        }
        if new_p == self.default_password {
            return Err("新密码不能使用默认密码".to_string());
        }
        if new_p != cfm_p {
            return Err("两次输入的新密码不一致".to_string());
        }
        if new_p == old_p {
            return Err("新密码不能与当前密码相同".to_string());
        }

        let mut guard = self.inner.lock();
        let old_digest = derive_password(old_p, &guard.salt);
        if !constant_time_eq(&old_digest, &guard.password_digest) {
            return Err("当前密码错误".to_string());
        }

        let mut new_salt = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut new_salt);
        let new_digest = derive_password(new_p, &new_salt);
        guard.salt = new_salt;
        guard.password_digest = new_digest;
        guard.password_changed = true;
        if let Some(ref path) = self.store_path {
            Self::persist_to_disk(path, &guard.salt, &guard.password_digest, true);
        }
        info!("[Auth] Admin password updated");
        Ok(())
    }

    fn record_failure(guard: &mut AuthInner, now: Instant) {
        guard.failed_attempts += 1;
        if guard.failed_attempts >= 5 {
            guard.failed_attempts = 0;
            guard.locked_until = Some(now + LOCK_DURATION);
        }
    }

    fn load_from_disk(path: &Path) -> Result<AuthInner, String> {
        let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
        let stored: StoredAuth = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let salt_vec = B64.decode(stored.salt).map_err(|e| e.to_string())?;
        let digest_vec = B64.decode(stored.digest).map_err(|e| e.to_string())?;
        let salt: [u8; 16] = salt_vec
            .try_into()
            .map_err(|_| "invalid salt length".to_string())?;
        let password_digest: [u8; 32] = digest_vec
            .try_into()
            .map_err(|_| "invalid digest length".to_string())?;
        Ok(AuthInner {
            salt,
            password_digest,
            password_changed: stored.password_changed,
            failed_attempts: 0,
            locked_until: None,
            sessions: HashMap::new(),
        })
    }

    fn persist_to_disk(path: &Path, salt: &[u8; 16], digest: &[u8; 32], password_changed: bool) {
        let payload = StoredAuth {
            salt: B64.encode(salt),
            digest: B64.encode(digest),
            password_changed,
        };
        let Ok(json) = serde_json::to_string_pretty(&payload) else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = fs::write(&tmp, json).and_then(|_| fs::rename(&tmp, path)) {
            warn!(
                "[Auth] Could not persist auth store to {}: {}",
                path.display(),
                e
            );
        }
    }
}

pub fn extract_cookie_value<'a>(cookie_header: Option<&'a str>, name: &str) -> Option<&'a str> {
    let raw = cookie_header?;
    for part in raw.split(';') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=') {
            if k.trim() == name {
                return Some(v.trim());
            }
        }
    }
    None
}

fn derive_password(password: &str, salt: &[u8; 16]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(password.as_bytes());
    let mut out: [u8; 32] = hasher.finalize().into();
    for _ in 0..KDF_ITERATIONS {
        let mut h = Sha256::new();
        h.update(out);
        h.update(salt);
        out = h.finalize().into();
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn random_hex_16() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}
