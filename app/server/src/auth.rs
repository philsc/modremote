//! The PIN that guards the page, and the sessions of those who entered it.
//!
//! The server listens on the home network and writes into the game's
//! folder, so nothing but the login works without a session.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Wrong PINs in a row before logins are refused for a while.
const MAX_FAILURES: u32 = 5;
/// How long the first lockout lasts. Each one after it lasts twice as long
/// as the one before, up to [`MAX_LOCKOUT`], until the right PIN is entered,
/// so that guessing even a 4-digit PIN takes years.
const LOCKOUT: Duration = Duration::from_secs(60);
const MAX_LOCKOUT: Duration = Duration::from_secs(24 * 60 * 60);
/// Logged-in devices kept; the oldest are logged out beyond that.
const MAX_SESSIONS: usize = 20;

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    pin_salt: String,
    pin_hash: String,
    /// The SHA-256 of each session's token, oldest first.
    sessions: Vec<String>,
}

pub struct Auth {
    path: PathBuf,
    state: Mutex<State>,
}

struct State {
    stored: Stored,
    failures: u32,
    /// Lockouts since the last right PIN.
    lockouts: u32,
    locked_until: Option<Instant>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LoginError {
    WrongPin,
    /// Too many wrong PINs; try again in this many seconds.
    Locked(u64),
    NoPin,
}

impl Auth {
    /// Loads the PIN and sessions from `path`, a JSON file, which needn't
    /// exist yet.
    pub fn load(path: impl Into<PathBuf>) -> Result<Auth> {
        let path = path.into();
        let stored = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("parsing {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Stored::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        Ok(Auth {
            path,
            state: Mutex::new(State {
                stored,
                failures: 0,
                lockouts: 0,
                locked_until: None,
            }),
        })
    }

    pub fn needs_setup(&self) -> bool {
        self.state.lock().unwrap().stored.pin_hash.is_empty()
    }

    /// Sets a new PIN, which logs out every device, and returns a session
    /// for the one that set it.
    pub fn set_pin(&self, pin: &str) -> Result<String> {
        let mut state = self.state.lock().unwrap();
        let salt = random_hex();
        state.stored = Stored {
            pin_hash: hash_pin(&salt, pin),
            pin_salt: salt,
            sessions: Vec::new(),
        };
        let token = new_session(&mut state.stored);
        save(&self.path, &state.stored)?;
        Ok(token)
    }

    /// Forgets the PIN and every session, so that the next visit from the
    /// PC sets a new one.
    pub fn reset(&self) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        state.stored = Stored::default();
        save(&self.path, &state.stored)
    }

    /// Returns a new session's token if `pin` is right.
    pub fn login(&self, pin: &str) -> Result<String, LoginError> {
        let mut state = self.state.lock().unwrap();
        if state.stored.pin_hash.is_empty() {
            return Err(LoginError::NoPin);
        }
        let now = Instant::now();
        if let Some(until) = state.locked_until {
            if now < until {
                return Err(LoginError::Locked((until - now).as_secs() + 1));
            }
            state.locked_until = None;
        }
        if hash_pin(&state.stored.pin_salt, pin) != state.stored.pin_hash {
            state.failures += 1;
            if state.failures >= MAX_FAILURES {
                state.failures = 0;
                state.locked_until = Some(now + lockout(state.lockouts));
                state.lockouts += 1;
            }
            return Err(LoginError::WrongPin);
        }
        state.failures = 0;
        state.lockouts = 0;
        let token = new_session(&mut state.stored);
        // A session that isn't saved only lasts until the server restarts.
        let _ = save(&self.path, &state.stored);
        Ok(token)
    }

    pub fn check(&self, token: &str) -> bool {
        let hash = sha256_hex(token.as_bytes());
        self.state.lock().unwrap().stored.sessions.contains(&hash)
    }

    pub fn logout(&self, token: &str) {
        let hash = sha256_hex(token.as_bytes());
        let mut state = self.state.lock().unwrap();
        state.stored.sessions.retain(|s| *s != hash);
        let _ = save(&self.path, &state.stored);
    }
}

/// How long logins are refused after `earlier` lockouts since the last
/// right PIN.
fn lockout(earlier: u32) -> Duration {
    LOCKOUT
        .checked_mul(1 << earlier.min(31))
        .map_or(MAX_LOCKOUT, |d| d.min(MAX_LOCKOUT))
}

fn new_session(stored: &mut Stored) -> String {
    let token = random_hex();
    stored.sessions.push(sha256_hex(token.as_bytes()));
    let excess = stored.sessions.len().saturating_sub(MAX_SESSIONS);
    stored.sessions.drain(..excess);
    token
}

fn save(path: &Path, stored: &Stored) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(stored)?)
        .with_context(|| format!("writing {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
}

fn random_hex() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    hex(&bytes)
}

fn hash_pin(salt: &str, pin: &str) -> String {
    sha256_hex(format!("{salt}:{pin}").as_bytes())
}

fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_up_logs_in_and_out() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("cfg/config.json");
        let auth = Auth::load(&path).unwrap();
        assert!(auth.needs_setup());
        assert_eq!(auth.login("1234"), Err(LoginError::NoPin));

        let first = auth.set_pin("1234").unwrap();
        assert!(!auth.needs_setup());
        assert!(auth.check(&first));
        assert!(!auth.check("nonsense"));

        assert_eq!(auth.login("9999"), Err(LoginError::WrongPin));
        let second = auth.login("1234").unwrap();
        assert!(auth.check(&second));

        // It all survives a restart.
        let auth = Auth::load(&path).unwrap();
        assert!(auth.check(&first) && auth.check(&second));
        auth.logout(&first);
        assert!(!auth.check(&first) && auth.check(&second));

        // The file has no PIN or token in it.
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("1234") && !text.contains(&second));

        // A new PIN logs everyone out.
        let third = auth.set_pin("5678").unwrap();
        assert!(!auth.check(&second) && auth.check(&third));

        auth.reset().unwrap();
        assert!(auth.needs_setup() && !auth.check(&third));
    }

    #[test]
    fn locks_out_after_wrong_pins() {
        let tmp = tempfile::tempdir().unwrap();
        let auth = Auth::load(tmp.path().join("c.json")).unwrap();
        auth.set_pin("1234").unwrap();
        for _ in 0..MAX_FAILURES {
            assert_eq!(auth.login("0000"), Err(LoginError::WrongPin));
        }
        assert!(matches!(auth.login("1234"), Err(LoginError::Locked(s)) if s > 0 && s <= 61));

        // The next lockout is twice as long.
        auth.state.lock().unwrap().locked_until = Some(Instant::now());
        for _ in 0..MAX_FAILURES {
            assert_eq!(auth.login("0000"), Err(LoginError::WrongPin));
        }
        assert!(matches!(auth.login("1234"), Err(LoginError::Locked(s)) if s > 61 && s <= 121));

        // Once the lock is over, the right PIN works again, and the next
        // lockout is back to the first's length.
        auth.state.lock().unwrap().locked_until = Some(Instant::now());
        assert!(auth.login("1234").is_ok());
        for _ in 0..MAX_FAILURES {
            assert_eq!(auth.login("0000"), Err(LoginError::WrongPin));
        }
        assert!(matches!(auth.login("1234"), Err(LoginError::Locked(s)) if s <= 61));
    }

    #[test]
    fn lockouts_double_up_to_a_day() {
        assert_eq!(lockout(0), LOCKOUT);
        assert_eq!(lockout(1), 2 * LOCKOUT);
        assert_eq!(lockout(10), 1024 * LOCKOUT);
        assert_eq!(lockout(11), MAX_LOCKOUT);
        assert_eq!(lockout(u32::MAX), MAX_LOCKOUT);
    }

    #[test]
    fn keeps_a_bounded_number_of_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let auth = Auth::load(tmp.path().join("c.json")).unwrap();
        let first = auth.set_pin("1234").unwrap();
        for _ in 0..MAX_SESSIONS {
            auth.login("1234").unwrap();
        }
        assert!(!auth.check(&first));
        assert_eq!(
            auth.state.lock().unwrap().stored.sessions.len(),
            MAX_SESSIONS
        );
    }
}
