use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use parking_lot::Mutex;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{info, warn};

pub const SESSION_COOKIE: &str = "IOTSESSID";
const SESSION_TTL: Duration = Duration::from_secs(3600);
const MAX_SESSIONS: usize = 64;
const LOCK_DURATION: Duration = Duration::from_secs(60);
const KDF_ITERATIONS: usize = 4096;

#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub session_id: String,
    pub csrf_token: String,
    pub expires_at: Instant,
    pub password_changed: bool,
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
    StorageUnavailable,
}

#[derive(Debug)]
pub enum PasswordChangeError {
    Invalid(String),
    SessionExpired,
    StorageUnavailable,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAuth {
    salt: String,
    digest: String,
    password_changed: bool,
    #[serde(default)]
    session_user: Option<String>,
    #[serde(default, deserialize_with = "read_sessions")]
    sessions: HashMap<String, StoredSession>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredSession {
    issued_at_ms: u64,
    expires_at_ms: u64,
}

#[derive(Debug, Clone)]
struct SessionDeadline {
    stored: StoredSession,
    expires_at: Instant,
}

impl SessionDeadline {
    fn valid(&self, now: Instant, wall_ms: u64) -> bool {
        now < self.expires_at
            && wall_ms >= self.stored.issued_at_ms
            && wall_ms < self.stored.expires_at_ms
    }
}

fn read_sessions<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<HashMap<String, StoredSession>, D::Error> {
    // A damaged session list must not reset otherwise valid credentials.
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_else(|_| {
        warn!("[Auth] Ignoring damaged persisted session list");
        HashMap::new()
    }))
}

struct AuthInner {
    salt: [u8; 16],
    password_digest: [u8; 32],
    password_changed: bool,
    failed_attempts: u32,
    locked_until: Option<Instant>,
    // The map is keyed by a domain-separated digest of the opaque cookie.
    sessions: HashMap<String, SessionDeadline>,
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
    ) -> io::Result<Self> {
        if let Some(ref path) = store_path {
            match Self::load_from_disk(path, &admin_username) {
                Ok(loaded) => {
                    info!("[Auth] Loaded admin credentials from {}", path.display());
                    return Ok(Self {
                        admin_username,
                        default_password,
                        store_path,
                        inner: Mutex::new(loaded),
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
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
            Self::persist_to_disk(
                path,
                &admin_username,
                &initial.salt,
                &initial.password_digest,
                false,
                &initial.sessions,
            )?;
        }
        info!("[Auth] Initialized default admin account (first-login password change required)");
        Ok(Self {
            admin_username,
            default_password,
            store_path,
            inner: Mutex::new(initial),
        })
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

        let now = Instant::now();
        let Ok(wall_ms) = unix_ms() else {
            return LoginOutcome::StorageUnavailable;
        };
        let expires_at_ms = wall_ms.saturating_add(SESSION_TTL.as_millis() as u64);
        guard.failed_attempts = 0;
        guard.locked_until = None;
        let mut sessions = guard.sessions.clone();
        sessions.retain(|_, session| session.valid(now, wall_ms));
        if sessions.len() >= MAX_SESSIONS {
            // Prefer preserving the newest logins when the bounded store is full.
            if let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, session)| session.expires_at)
                .map(|(key, _)| key.clone())
            {
                sessions.remove(&oldest);
            }
        }

        let session_id = random_hex_16();
        let csrf_token = csrf_token(&session_id);
        let password_changed = guard.password_changed;
        sessions.insert(
            session_digest(&session_id),
            SessionDeadline {
                stored: StoredSession {
                    issued_at_ms: wall_ms,
                    expires_at_ms,
                },
                expires_at: now + SESSION_TTL,
            },
        );
        if self
            .persist(
                &guard.salt,
                &guard.password_digest,
                password_changed,
                &sessions,
            )
            .is_err()
        {
            return LoginOutcome::StorageUnavailable;
        }
        guard.sessions = sessions;
        LoginOutcome::Success {
            session_id,
            csrf_token,
            password_changed,
        }
    }

    pub fn get_session(&self, session_id: Option<&str>) -> Option<SessionInfo> {
        let sid = session_id?.trim();
        let key = cookie_digest(sid)?;
        let mut guard = self.inner.lock();
        let now = Instant::now();
        let wall_ms = unix_ms().ok()?;
        if let Some(session) = guard.sessions.get(&key) {
            if session.valid(now, wall_ms) {
                return Some(SessionInfo {
                    session_id: sid.to_owned(),
                    csrf_token: csrf_token(sid),
                    expires_at: session.expires_at,
                    password_changed: guard.password_changed,
                });
            }
        }
        guard.sessions.remove(&key);
        None
    }

    pub fn is_valid_csrf(&self, session_id: Option<&str>, csrf_token: Option<&str>) -> bool {
        let (Some(session), Some(token)) = (self.get_session(session_id), csrf_token) else {
            return false;
        };
        constant_time_eq(session.csrf_token.as_bytes(), token.as_bytes())
    }

    pub fn logout(&self, session_id: Option<&str>) -> io::Result<()> {
        let Some(key) = session_id.and_then(|sid| cookie_digest(sid.trim())) else {
            return Ok(());
        };
        let mut guard = self.inner.lock();
        if guard.sessions.contains_key(&key) {
            let mut sessions = guard.sessions.clone();
            sessions.remove(&key);
            self.persist(
                &guard.salt,
                &guard.password_digest,
                guard.password_changed,
                &sessions,
            )?;
            guard.sessions = sessions;
        }
        Ok(())
    }

    pub fn change_password(
        &self,
        session_id: Option<&str>,
        old_password: Option<&str>,
        new_password: Option<&str>,
        confirm_password: Option<&str>,
    ) -> Result<(), PasswordChangeError> {
        let (Some(old_p), Some(new_p), Some(cfm_p)) =
            (old_password, new_password, confirm_password)
        else {
            return Err(PasswordChangeError::Invalid("参数不能为空".to_string()));
        };
        let char_len = new_p.chars().count();
        if !(8..=64).contains(&char_len) {
            return Err(PasswordChangeError::Invalid(
                "新密码长度需在 8～64 个字符之间".to_string(),
            ));
        }
        if new_p == self.default_password {
            return Err(PasswordChangeError::Invalid(
                "新密码不能使用默认密码".to_string(),
            ));
        }
        if new_p != cfm_p {
            return Err(PasswordChangeError::Invalid(
                "两次输入的新密码不一致".to_string(),
            ));
        }
        if new_p == old_p {
            return Err(PasswordChangeError::Invalid(
                "新密码不能与当前密码相同".to_string(),
            ));
        }

        let mut guard = self.inner.lock();
        let now = Instant::now();
        let wall_ms = unix_ms().map_err(|_| PasswordChangeError::StorageUnavailable)?;
        let Some(key) = session_id.and_then(|sid| cookie_digest(sid.trim())) else {
            return Err(PasswordChangeError::SessionExpired);
        };
        let Some(current) = guard
            .sessions
            .get(&key)
            .filter(|session| session.valid(now, wall_ms))
        else {
            return Err(PasswordChangeError::SessionExpired);
        };
        let old_digest = derive_password(old_p, &guard.salt);
        if !constant_time_eq(&old_digest, &guard.password_digest) {
            return Err(PasswordChangeError::Invalid("当前密码错误".to_string()));
        }

        let mut new_salt = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut new_salt);
        let new_digest = derive_password(new_p, &new_salt);
        // Preserve the session performing the first/password change so the
        // existing console can continue using its cookie and CSRF token. All
        // other sessions authenticated with the old password are revoked.
        let sessions = HashMap::from([(key, current.clone())]);
        self.persist(&new_salt, &new_digest, true, &sessions)
            .map_err(|_| PasswordChangeError::StorageUnavailable)?;
        guard.salt = new_salt;
        guard.password_digest = new_digest;
        guard.password_changed = true;
        guard.sessions = sessions;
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

    fn load_from_disk(path: &Path, admin_username: &str) -> io::Result<AuthInner> {
        let raw = fs::read_to_string(path)?;
        let invalid = |message| io::Error::new(io::ErrorKind::InvalidData, message);
        let stored: StoredAuth =
            serde_json::from_str(&raw).map_err(|_| invalid("invalid authentication store"))?;
        let salt_vec = B64
            .decode(stored.salt)
            .map_err(|_| invalid("invalid salt"))?;
        let digest_vec = B64
            .decode(stored.digest)
            .map_err(|_| invalid("invalid digest"))?;
        let salt: [u8; 16] = salt_vec
            .try_into()
            .map_err(|_| invalid("invalid salt length"))?;
        let password_digest: [u8; 32] = digest_vec
            .try_into()
            .map_err(|_| invalid("invalid digest length"))?;
        let now = Instant::now();
        let wall_ms = unix_ms()?;
        let sessions = if stored.session_user.as_deref() != Some(admin_username) {
            // Session tokens are scoped to the configured administrator identity.
            HashMap::new()
        } else if stored.sessions.len() <= MAX_SESSIONS {
            stored
                .sessions
                .into_iter()
                .filter_map(|(key, session)| {
                    let remaining_ms = session.expires_at_ms.checked_sub(wall_ms)?;
                    let ttl_ms = session.expires_at_ms.checked_sub(session.issued_at_ms)?;
                    if !valid_hex(&key, 64)
                        || session.issued_at_ms > wall_ms
                        || remaining_ms == 0
                        || ttl_ms > SESSION_TTL.as_millis() as u64
                    {
                        return None;
                    }
                    Some((
                        key,
                        SessionDeadline {
                            stored: session,
                            expires_at: now + Duration::from_millis(remaining_ms),
                        },
                    ))
                })
                .collect()
        } else {
            warn!("[Auth] Ignoring oversized persisted session list");
            HashMap::new()
        };
        Ok(AuthInner {
            salt,
            password_digest,
            password_changed: stored.password_changed,
            failed_attempts: 0,
            locked_until: None,
            sessions,
        })
    }

    fn persist(
        &self,
        salt: &[u8; 16],
        digest: &[u8; 32],
        password_changed: bool,
        sessions: &HashMap<String, SessionDeadline>,
    ) -> io::Result<()> {
        if let Some(path) = self.store_path.as_deref() {
            Self::persist_to_disk(
                path,
                &self.admin_username,
                salt,
                digest,
                password_changed,
                sessions,
            )
            .map_err(|e| {
                warn!("[Auth] Could not persist authentication store: {e}");
                e
            })?;
        }
        Ok(())
    }

    fn persist_to_disk(
        path: &Path,
        admin_username: &str,
        salt: &[u8; 16],
        digest: &[u8; 32],
        password_changed: bool,
        sessions: &HashMap<String, SessionDeadline>,
    ) -> io::Result<()> {
        let payload = StoredAuth {
            salt: B64.encode(salt),
            digest: B64.encode(digest),
            password_changed,
            session_user: Some(admin_username.to_owned()),
            sessions: sessions
                .iter()
                .map(|(key, session)| (key.clone(), session.stored.clone()))
                .collect(),
        };
        let json = serde_json::to_vec_pretty(&payload)?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let tmp = parent.join(format!(".auth-{}.tmp", random_hex_16()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        let result = (|| {
            file.write_all(&json)?;
            file.sync_all()?;
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        } else {
            #[cfg(unix)]
            if let Err(error) = fs::File::open(parent).and_then(|directory| directory.sync_all()) {
                // The rename has already committed; memory must reflect the new
                // file. Warn if its directory entry could not be synced.
                warn!("[Auth] Could not sync authentication store directory: {error}");
            }
        }
        result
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

fn unix_ms() -> io::Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis()
        .try_into()
        .map_err(io::Error::other)
}

fn valid_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn token_digest(domain: &[u8], sid: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(sid.as_bytes());
    hex::encode(hasher.finalize())
}

fn session_digest(sid: &str) -> String {
    token_digest(b"gienah-session-v1:", sid)
}

fn cookie_digest(sid: &str) -> Option<String> {
    valid_hex(sid, 32).then(|| session_digest(sid))
}

fn csrf_token(sid: &str) -> String {
    // Domain separation prevents the persisted session digest from being a
    // valid CSRF token. The random cookie has 128 bits of entropy.
    token_digest(b"gienah-csrf-v1:", sid)[..32].to_owned()
}

fn random_hex_16() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}
