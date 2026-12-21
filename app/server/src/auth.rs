//! The PIN that guards the page, and the sessions of those who entered it.
//!
//! The server listens on the home network and writes into the game's
//! folder, so nothing but the login works without a session.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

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

/// What config.json holds. The file is as secret as the PIN: the PIN is
/// only a few digits, so its salted hash gives it away after a few
/// thousand guesses; a slow hash would only stretch that from moments to
/// hours. So don't reuse a PIN that guards something else. The online
/// lockout is what protects the PIN, and the file is kept where only this
/// user can read it (their profile on Windows, mode 0600 elsewhere).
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
    /// The file's modification time and size when `stored` was last read
    /// from it or written to it, or `None` if there was no file.
    seen: Option<Stamp>,
    /// Wrong PINs in a row, forgotten once the last is [`MAX_LOCKOUT`] old.
    failures: u32,
    last_failure: Option<Instant>,
    /// Lockouts since the last right PIN.
    lockouts: u32,
    locked_until: Option<Instant>,
}

type Stamp = (SystemTime, u64);

#[derive(Debug, PartialEq, Eq)]
pub enum LoginError {
    WrongPin,
    /// Too many wrong PINs; try again in this many seconds.
    Locked(u64),
    NoPin,
}

#[derive(Debug)]
pub enum SetupError {
    /// A PIN is already set.
    PinSet,
    Other(anyhow::Error),
}

impl Auth {
    /// Loads the PIN and sessions from `path`, a JSON file, which needn't
    /// exist yet. When the file changes later, e.g. through `--reset-pin`,
    /// it is read again.
    pub fn load(path: impl Into<PathBuf>) -> Result<Auth> {
        let path = path.into();
        let seen = stamp(&path);
        let stored = read(&path)?;
        Ok(Auth {
            path,
            state: Mutex::new(State {
                stored,
                seen,
                failures: 0,
                last_failure: None,
                lockouts: 0,
                locked_until: None,
            }),
        })
    }

    /// Locks the state, after reading the file again if it changed since
    /// this server last read or wrote it. If it no longer parses, the
    /// state in memory is kept, and the next save writes it back.
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        let mut state = self.state.lock().unwrap();
        let now = stamp(&self.path);
        if now != state.seen {
            match read(&self.path) {
                Ok(stored) => state.stored = stored,
                Err(e) => crate::log::info(format!("keeping the PIN and sessions: {e:#}")),
            }
            state.seen = now;
        }
        state
    }

    /// Writes the state to the file and remembers what the file is now.
    fn save(&self, state: &mut State) -> Result<()> {
        save(&self.path, &state.stored)?;
        state.seen = stamp(&self.path);
        Ok(())
    }

    pub fn needs_setup(&self) -> bool {
        self.lock().stored.pin_hash.is_empty()
    }

    /// Sets the PIN, if none is set yet, and returns a session for the
    /// device that set it. Checking under the same lock as the change means
    /// two devices setting it at once can't both succeed. `--reset-pin`
    /// forgets the PIN, so that a new one can be set.
    pub fn set_pin(&self, pin: &str) -> Result<String, SetupError> {
        let mut state = self.lock();
        if !state.stored.pin_hash.is_empty() {
            return Err(SetupError::PinSet);
        }
        let salt = random_hex();
        let old = std::mem::replace(
            &mut state.stored,
            Stored {
                pin_hash: hash_pin(&salt, pin),
                pin_salt: salt,
                sessions: Vec::new(),
            },
        );
        let token = new_session(&mut state.stored);
        // A PIN that couldn't be saved isn't set, so setting it can be
        // tried again.
        if let Err(e) = self.save(&mut state) {
            state.stored = old;
            return Err(SetupError::Other(e));
        }
        // Wrong guesses at the old PIN say nothing about the new one, so
        // they don't keep anyone locked out.
        state.failures = 0;
        state.lockouts = 0;
        state.locked_until = None;
        Ok(token)
    }

    /// Forgets the PIN and every session in the file at `path`, so that the
    /// next visit from the PC sets a new one. It doesn't read the file, so
    /// it also mends one that doesn't parse. A server running on it reads
    /// the file again before it next uses it.
    pub fn reset(path: &Path) -> Result<()> {
        save(path, &Stored::default())
    }

    /// Returns a new session's token if `pin` is right. Wrong PINs lock
    /// everyone out for a while, except `local` logins, from the PC itself,
    /// which can reset the PIN anyway. So wrong PINs from there don't count
    /// toward a lockout, and the right one ends it.
    pub fn login(&self, pin: &str, local: bool) -> Result<String, LoginError> {
        let mut state = self.lock();
        if state.stored.pin_hash.is_empty() {
            return Err(LoginError::NoPin);
        }
        let now = Instant::now();
        if let Some(until) = state.locked_until {
            if now < until && !local {
                return Err(LoginError::Locked((until - now).as_secs() + 1));
            }
            if now >= until {
                state.locked_until = None;
            }
        }
        if hash_pin(&state.stored.pin_salt, pin) != state.stored.pin_hash {
            if local {
                return Err(LoginError::WrongPin);
            }
            // A rare typo shouldn't add up to a lockout over the weeks. A
            // shorter wait would let someone guess a few PINs at a time
            // forever without being locked out.
            if state.last_failure.is_some_and(|t| now - t >= MAX_LOCKOUT) {
                state.failures = 0;
            }
            state.last_failure = Some(now);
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
        state.locked_until = None;
        let token = new_session(&mut state.stored);
        // A session that isn't saved only lasts until the server restarts.
        let _ = self.save(&mut state);
        Ok(token)
    }

    pub fn check(&self, token: &str) -> bool {
        let hash = sha256_hex(token.as_bytes());
        self.lock().stored.sessions.contains(&hash)
    }

    pub fn logout(&self, token: &str) {
        let hash = sha256_hex(token.as_bytes());
        let mut state = self.lock();
        state.stored.sessions.retain(|s| *s != hash);
        let _ = self.save(&mut state);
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

fn read(path: &Path) -> Result<Stored> {
    match fs::read_to_string(path) {
        Ok(text) => {
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Stored::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// What tells whether the file at `path` changed: its modification time and
/// size, or `None` if it can't be looked at, e.g. because it doesn't exist.
fn stamp(path: &Path) -> Option<Stamp> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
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

    impl Auth {
        fn login_remote(&self, pin: &str) -> Result<String, LoginError> {
            self.login(pin, false)
        }
    }

    #[test]
    fn sets_up_logs_in_and_out() {
        // Long, so that the random hex digits in the file don't contain it by
        // chance, as they now and then do a 4-digit one.
        let pin = "12345678901234567890";
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("cfg/config.json");
        let auth = Auth::load(&path).unwrap();
        assert!(auth.needs_setup());
        assert_eq!(auth.login_remote(pin), Err(LoginError::NoPin));

        let first = auth.set_pin(pin).unwrap();
        assert!(!auth.needs_setup());
        assert!(auth.check(&first));
        assert!(!auth.check("nonsense"));

        assert_eq!(auth.login_remote("9999"), Err(LoginError::WrongPin));
        let second = auth.login_remote(pin).unwrap();
        assert!(auth.check(&second));

        // It all survives a restart.
        let auth = Auth::load(&path).unwrap();
        assert!(auth.check(&first) && auth.check(&second));
        auth.logout(&first);
        assert!(!auth.check(&first) && auth.check(&second));

        // The file has no PIN or token in it as such, though a short PIN
        // can be guessed from its hash (see `Stored`).
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains(pin) && !text.contains(&second));

        // Only a reset lets a new PIN be set, and it logs everyone out.
        assert!(matches!(auth.set_pin("5678"), Err(SetupError::PinSet)));
        assert!(auth.check(&second));
        Auth::reset(&path).unwrap();
        assert!(auth.needs_setup() && !auth.check(&second));
        let third = auth.set_pin("5678").unwrap();
        assert!(auth.check(&third));
    }

    #[test]
    fn a_running_server_sees_the_pin_reset() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.json");
        let auth = Auth::load(&path).unwrap();
        let token = auth.set_pin("1234").unwrap();

        Auth::reset(&path).unwrap();
        assert!(!auth.check(&token));
        assert_eq!(auth.login_remote("1234"), Err(LoginError::NoPin));
        // Nor does it write the old PIN back.
        auth.logout(&token);
        assert!(Auth::load(&path).unwrap().needs_setup());
    }

    #[test]
    fn a_pin_that_cant_be_saved_isnt_set() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.json");
        let auth = Auth::load(&path).unwrap();
        // The file is written through this one, so the save fails.
        fs::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(auth.set_pin("1234").is_err());
        assert!(auth.needs_setup());

        fs::remove_dir(path.with_extension("json.tmp")).unwrap();
        let token = auth.set_pin("1234").unwrap();
        assert!(auth.check(&token));
    }

    #[test]
    fn a_broken_file_can_be_reset() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.json");
        fs::write(&path, "{\"pin_sa").unwrap();
        assert!(Auth::load(&path).is_err());
        Auth::reset(&path).unwrap();
        assert!(Auth::load(&path).unwrap().needs_setup());
    }

    #[test]
    fn a_running_server_keeps_its_state_if_the_file_breaks() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.json");
        let auth = Auth::load(&path).unwrap();
        let token = auth.set_pin("1234").unwrap();
        fs::write(&path, "nonsense").unwrap();
        assert!(auth.check(&token));
        // The next save mends it.
        auth.login_remote("1234").unwrap();
        assert!(Auth::load(&path).unwrap().check(&token));
    }

    #[test]
    fn the_pc_can_log_in_during_a_lockout() {
        let tmp = tempfile::tempdir().unwrap();
        let auth = Auth::load(tmp.path().join("c.json")).unwrap();
        auth.set_pin("1234").unwrap();
        for _ in 0..MAX_FAILURES {
            assert_eq!(auth.login_remote("0000"), Err(LoginError::WrongPin));
        }
        assert!(matches!(
            auth.login_remote("1234"),
            Err(LoginError::Locked(_))
        ));
        assert_eq!(auth.login("0000", true), Err(LoginError::WrongPin));
        assert!(auth.login("1234", true).is_ok());
        // That ends the lockout for everyone.
        assert!(auth.login_remote("1234").is_ok());
    }

    #[test]
    fn a_new_pin_ends_the_lockout() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("c.json");
        let auth = Auth::load(&path).unwrap();
        auth.set_pin("1234").unwrap();
        for _ in 0..MAX_FAILURES {
            assert_eq!(auth.login_remote("0000"), Err(LoginError::WrongPin));
        }
        assert!(matches!(
            auth.login_remote("1234"),
            Err(LoginError::Locked(_))
        ));
        Auth::reset(&path).unwrap();
        auth.set_pin("5678").unwrap();
        assert!(auth.login_remote("5678").is_ok());
        // Nor is the next lockout any longer.
        for _ in 0..MAX_FAILURES {
            assert_eq!(auth.login_remote("0000"), Err(LoginError::WrongPin));
        }
        assert!(matches!(auth.login_remote("5678"), Err(LoginError::Locked(s)) if s <= 61));
    }

    #[test]
    fn wrong_pins_from_the_pc_dont_lock_out() {
        let tmp = tempfile::tempdir().unwrap();
        let auth = Auth::load(tmp.path().join("c.json")).unwrap();
        auth.set_pin("1234").unwrap();
        for _ in 0..MAX_FAILURES * 3 {
            assert_eq!(auth.login("0000", true), Err(LoginError::WrongPin));
        }
        assert!(auth.login_remote("1234").is_ok());
    }

    #[test]
    fn locks_out_after_wrong_pins() {
        let tmp = tempfile::tempdir().unwrap();
        let auth = Auth::load(tmp.path().join("c.json")).unwrap();
        auth.set_pin("1234").unwrap();
        for _ in 0..MAX_FAILURES {
            assert_eq!(auth.login_remote("0000"), Err(LoginError::WrongPin));
        }
        assert!(
            matches!(auth.login_remote("1234"), Err(LoginError::Locked(s)) if s > 0 && s <= 61)
        );

        // The next lockout is twice as long.
        auth.state.lock().unwrap().locked_until = Some(Instant::now());
        for _ in 0..MAX_FAILURES {
            assert_eq!(auth.login_remote("0000"), Err(LoginError::WrongPin));
        }
        assert!(
            matches!(auth.login_remote("1234"), Err(LoginError::Locked(s)) if s > 61 && s <= 121)
        );

        // Once the lock is over, the right PIN works again, and the next
        // lockout is back to the first's length.
        auth.state.lock().unwrap().locked_until = Some(Instant::now());
        assert!(auth.login_remote("1234").is_ok());
        for _ in 0..MAX_FAILURES {
            assert_eq!(auth.login_remote("0000"), Err(LoginError::WrongPin));
        }
        assert!(matches!(auth.login_remote("1234"), Err(LoginError::Locked(s)) if s <= 61));
    }

    #[test]
    fn old_wrong_pins_are_forgotten() {
        let tmp = tempfile::tempdir().unwrap();
        let auth = Auth::load(tmp.path().join("c.json")).unwrap();
        auth.set_pin("1234").unwrap();
        for _ in 0..MAX_FAILURES - 1 {
            assert_eq!(auth.login_remote("0000"), Err(LoginError::WrongPin));
        }
        let long_ago = Instant::now().checked_sub(MAX_LOCKOUT).unwrap();
        auth.state.lock().unwrap().last_failure = Some(long_ago);
        assert_eq!(auth.login_remote("0000"), Err(LoginError::WrongPin));
        assert!(auth.login_remote("1234").is_ok());
    }

    #[test]
    fn waiting_between_guesses_doesnt_avoid_the_lockout() {
        let tmp = tempfile::tempdir().unwrap();
        let auth = Auth::load(tmp.path().join("c.json")).unwrap();
        auth.set_pin("1234").unwrap();
        for _ in 0..MAX_FAILURES - 1 {
            assert_eq!(auth.login_remote("0000"), Err(LoginError::WrongPin));
        }
        // As long as a lockout would have lasted, and then some.
        let a_while_ago = Instant::now().checked_sub(LOCKOUT * 10).unwrap();
        auth.state.lock().unwrap().last_failure = Some(a_while_ago);
        assert_eq!(auth.login_remote("0000"), Err(LoginError::WrongPin));
        assert!(matches!(
            auth.login_remote("1234"),
            Err(LoginError::Locked(_))
        ));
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
            auth.login_remote("1234").unwrap();
        }
        assert!(!auth.check(&first));
        assert_eq!(
            auth.state.lock().unwrap().stored.sessions.len(),
            MAX_SESSIONS
        );
    }
}
