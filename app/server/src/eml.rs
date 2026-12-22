//! EML, the mod loader: telling which one is in the game's folder, and
//! installing the version pinned here.
//!
//! EML is a proxy `dbghelp.dll` next to `enshrouded.exe`, which the game
//! loads instead of Windows' own, and which then loads `<game>/mods/`. The
//! server downloads exactly one release of it, checked against the hash
//! below, so that what runs inside the game doesn't depend on whatever is
//! published later.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use modremote_core::{AsiLoader, Eml, EmlInstallResult, GreeneyeLoader};
use sha2::{Digest, Sha256};

use crate::asi;
use crate::greeneye;
use crate::mods::{self, Game};
use crate::saves;

/// The name the game loads EML by, and the one the server installs.
pub const DBGHELP: &str = "dbghelp.dll";
/// The other name EML's docs suggest. The server only recognizes it as
/// EML; it installs the Ultimate ASI Loader by that name.
pub const DINPUT8: &str = "dinput8.dll";

/// A release the server installs: EML, or the Ultimate ASI Loader.
#[derive(Clone, Debug)]
pub struct Pin {
    /// What it is, for messages, e.g. `EML`.
    pub name: &'static str,
    pub version: &'static str,
    pub url: String,
    pub sha256: [u8; 32],
}

/// EML v0.2.0's `dbghelp.dll`, as published on GitHub on 2026-10-16. To
/// move to a newer EML, change all three, taking the hash from the
/// release's assets (`gh api repos/Brabb3l/kfc-parser/releases/latest`),
/// and change `eml_dbghelp` in MODULE.bazel to match: the tests install
/// that copy.
const VERSION: &str = "0.2.0";
pub const URL: &str = "https://github.com/Brabb3l/kfc-parser/releases/download/v0.2.0/dbghelp.dll";
const SHA256: [u8; 32] = hex32("038b7a1787026007a68c82a6adeb8e79c2e644f936d4cd00f8b0db206a2349fa");

/// Downloads EML from this URL instead of GitHub, e.g. a mirror, or a local
/// server in the tests, which have no network. The file must still be the
/// pinned one. The URL is written to `server.log` and shown on the page
/// when the download fails, so it mustn't hold a password.
pub const URL_VAR: &str = "MODREMOTE_EML_URL";

/// The pinned EML, downloaded from [`URL_VAR`] if that's set.
pub fn pinned() -> Pin {
    pinned_from(std::env::var(URL_VAR).ok())
}

/// The pinned EML, downloaded from `url` unless that's missing or empty.
fn pinned_from(url: Option<String>) -> Pin {
    Pin {
        name: "EML",
        version: VERSION,
        url: url
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| URL.to_owned()),
        sha256: SHA256,
    }
}

/// The most a download may be. EML's DLL is about 20 MB, the ASI loader's
/// zip about 1 MB.
pub const MAX_DOWNLOAD_BYTES: u64 = 128 << 20;

/// Downloads `url` into the file `dest`, of at most `max` bytes.
pub type Download = fn(url: &str, dest: &Path, max: u64) -> Result<()>;

/// What a file in the game's folder is. Telling may mean reading a 20 MB
/// DLL, which would be wasteful on every status poll, so the answer is kept
/// until the file's size or modification time changes.
#[derive(Debug, Default)]
pub struct FileCheck<T> {
    cache: Mutex<Option<(PathBuf, u64, SystemTime, T)>>,
}

impl<T: Clone + Default> FileCheck<T> {
    /// `test`'s answer for the file at `path`, or `None` if there's
    /// nothing there. For something other than a file, it's the default.
    pub fn check(&self, path: &Path, test: impl FnOnce(&Path) -> Result<T>) -> Result<Option<T>> {
        match fs::metadata(path) {
            Ok(meta) if meta.is_file() => {
                let modified = meta.modified().unwrap_or(UNIX_EPOCH);
                let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((p, len, time, answer)) = &*cache
                    && p == path
                    && *len == meta.len()
                    && *time == modified
                {
                    return Ok(Some(answer.clone()));
                }
                let answer = test(path)?;
                *cache = Some((path.to_path_buf(), meta.len(), modified, answer.clone()));
                Ok(Some(answer))
            }
            Ok(_) => Ok(Some(T::default())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }
}

/// Whose a `dinput8.dll` is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Dinput8 {
    /// EML's, Kiln's or another tool's.
    #[default]
    Other,
    AsiLoader,
    GreeneyeLoader,
}

impl Dinput8 {
    fn of(path: &Path) -> Result<Dinput8> {
        Ok(if greeneye::loader_version(path)?.is_some() {
            Dinput8::GreeneyeLoader
        } else if asi::is_loader(path)? {
            Dinput8::AsiLoader
        } else {
            Dinput8::Other
        })
    }
}

/// Tells which EML, ASI loader and Greeneye Loader are in a game's folder.
#[derive(Debug, Default)]
pub struct Checker {
    dbghelp: FileCheck<bool>,
    dinput8: FileCheck<Dinput8>,
    /// For each of [`greeneye::NAMES`].
    greeneye: [FileCheck<Option<String>>; greeneye::NAMES.len()],
}

impl Checker {
    /// EML as `dinput8.dll` counts unless `dbghelp.dll` is the pinned EML,
    /// since that name is for when another tool already uses `dbghelp.dll`.
    /// The Ultimate ASI Loader and the Greeneye Loader by that name aren't
    /// EML. A `dinput8.dll` that can't be read counts as EML, so that a second EML is never installed
    /// next to it.
    pub fn check(&self, game: &Game, pin: &Pin) -> Result<Eml> {
        let dbghelp = self.check_dbghelp(game, pin);
        if matches!(dbghelp, Ok(Eml::Current)) {
            return dbghelp;
        }
        match self.dinput8(game) {
            Ok(Some(Dinput8::Other)) => Ok(Eml::Dinput8),
            Err(_) if game.root.join(DINPUT8).is_file() => Ok(Eml::Dinput8),
            _ => dbghelp,
        }
    }

    /// What `dbghelp.dll` is, leaving `dinput8.dll` out.
    fn check_dbghelp(&self, game: &Game, pin: &Pin) -> Result<Eml> {
        let current = self.dbghelp.check(&game.root.join(DBGHELP), |path| {
            Ok(sha256_of(path)? == pin.sha256)
        })?;
        Ok(match current {
            None => Eml::Missing,
            Some(true) => Eml::Current,
            Some(false) => Eml::Other,
        })
    }

    /// Whether `dinput8.dll` is the Ultimate ASI Loader. Never
    /// [`AsiLoader::Unknown`]: what can't be told is an error.
    pub fn asi_loader(&self, game: &Game) -> Result<AsiLoader> {
        Ok(match self.dinput8(game)? {
            None => AsiLoader::Missing,
            Some(Dinput8::AsiLoader) => AsiLoader::Installed,
            Some(Dinput8::Other | Dinput8::GreeneyeLoader) => AsiLoader::Taken,
        })
    }

    fn dinput8(&self, game: &Game) -> Result<Option<Dinput8>> {
        self.dinput8.check(&game.root.join(DINPUT8), Dinput8::of)
    }

    /// Which Greeneye Loader is there, for the game on Windows or under
    /// Proton. Never [`GreeneyeLoader::Unknown`], as [`Self::asi_loader`].
    pub fn greeneye_loader(&self, game: &Game, windows: bool) -> Result<GreeneyeLoader> {
        greeneye::find(game, windows, |i, path| {
            self.greeneye[i].check(path, greeneye::loader_version)
        })
    }
}

#[derive(Debug)]
pub enum InstallError {
    /// Another `dbghelp.dll` is there, and replacing it wasn't asked for.
    Conflict,
    /// EML is there as `dinput8.dll`, which is left alone.
    Dinput8,
    /// Another tool's `dinput8.dll` is where the ASI loader would go, and
    /// it's left alone.
    Taken,
    /// The game was started while the download ran, so nothing was
    /// installed. Holds where the saves were backed up, if that happened
    /// before the game was noticed.
    Running { saves_backup: Option<saves::Backup> },
    /// The download failed, or isn't the pinned file.
    Download(anyhow::Error),
    /// The PC couldn't do its part, e.g. write to the game's folder.
    Other(anyhow::Error),
}

impl From<anyhow::Error> for InstallError {
    fn from(e: anyhow::Error) -> Self {
        InstallError::Other(e)
    }
}

/// Backs up the save games and returns where they went, if there were any.
pub type BackUpSaves<'a> = &'a dyn Fn() -> Result<Option<saves::Backup>>;

/// Installs the pinned EML as `dbghelp.dll`. Another `dbghelp.dll` is
/// refused unless `replace`, in which case it's moved to `mods-backup/`.
/// See [`install_file`] for the rest.
pub fn install(
    game: &Game,
    checker: &Checker,
    pin: &Pin,
    download: Download,
    running: &dyn Fn() -> bool,
    back_up_saves: BackUpSaves,
    replace: bool,
) -> Result<EmlInstallResult, InstallError> {
    match checker.check(game, pin)? {
        Eml::Current => return Ok(already_installed(pin)),
        Eml::Dinput8 => return Err(InstallError::Dinput8),
        Eml::Other if !replace => return Err(InstallError::Conflict),
        Eml::Other | Eml::Missing => {}
        // `check` reports what it can't tell as an error instead.
        Eml::Unknown => return Err(anyhow!("couldn't tell which {DBGHELP} is installed").into()),
    }
    let as_is: Unpack = &|download, _| Ok(download.to_path_buf());
    let occupied: Option<fn() -> InstallError> = if replace {
        None
    } else {
        Some(|| InstallError::Conflict)
    };
    install_file(
        game,
        pin,
        download,
        running,
        back_up_saves,
        DBGHELP,
        as_is,
        occupied,
    )
}

/// What installing `pin` did when it was already there.
pub fn already_installed(pin: &Pin) -> EmlInstallResult {
    EmlInstallResult {
        version: pin.version.to_owned(),
        backup: None,
        saves_backup: None,
        saves_skipped: Vec::new(),
        installed: false,
    }
}

/// Turns the checked download into the file to install, e.g. by extracting
/// it from a zip into the given empty folder, and returns where that is.
pub type Unpack<'a> = &'a dyn Fn(&Path, &Path) -> Result<PathBuf>;

/// Downloads `pin`, checks its hash, unpacks it with `unpack` and puts the
/// result in the game's folder as `name`. A file already there, even one
/// that turned up during the download, is refused with `occupied`'s error,
/// or moved to `mods-backup/` if that's `None`. The caller checks that the
/// game isn't running before this; since the download can take minutes,
/// `running` is asked again once it has been checked. Then, before anything
/// in the game's folder changes, the save games are backed up with
/// `back_up_saves`; if that fails, nothing is installed. Since the copy can
/// take a while too, a game that started during it, or that `running` finds
/// after it, installs nothing but keeps the saves backup. Any failure after
/// the saves were backed up says where they went. Like an upload, this uses
/// [`Game::staging_dir`], so it must not run at the same time as one.
#[allow(clippy::too_many_arguments)]
pub fn install_file(
    game: &Game,
    pin: &Pin,
    download: Download,
    running: &dyn Fn() -> bool,
    back_up_saves: BackUpSaves,
    name: &str,
    unpack: Unpack,
    occupied: Option<fn() -> InstallError>,
) -> Result<EmlInstallResult, InstallError> {
    let result = |(backup, saves_backup): (Option<PathBuf>, Option<saves::Backup>)| {
        let (saves_backup, saves_skipped) = match saves_backup {
            Some(b) => (Some(b.dir.display().to_string()), b.skipped),
            None => (None, Vec::new()),
        };
        EmlInstallResult {
            version: pin.version.to_owned(),
            backup: backup.map(|p| p.display().to_string()),
            saves_backup,
            saves_skipped,
            installed: true,
        }
    };
    let staging_root = game.staging_dir();
    fs::create_dir_all(&staging_root)
        .with_context(|| format!("creating {}", staging_root.display()))?;
    let staging = tempfile::Builder::new()
        .prefix("dll-")
        .tempdir_in(&staging_root)
        .context("creating a folder to download into")?;
    let steps = Steps {
        game,
        pin,
        download,
        running,
        back_up_saves,
        name,
        unpack,
        occupied,
    };
    let result = steps.run(staging.path()).map(result);
    drop(staging);
    let _ = fs::remove_dir(&staging_root);
    result
}

/// What [`install_file`] was given.
struct Steps<'a> {
    game: &'a Game,
    pin: &'a Pin,
    download: Download,
    running: &'a dyn Fn() -> bool,
    back_up_saves: BackUpSaves<'a>,
    name: &'a str,
    unpack: Unpack<'a>,
    occupied: Option<fn() -> InstallError>,
}

impl Steps<'_> {
    /// Returns where the old file and the saves were backed up.
    fn run(
        &self,
        staging: &Path,
    ) -> Result<(Option<PathBuf>, Option<saves::Backup>), InstallError> {
        let pin = self.pin;
        let fetched = staging.join("download");
        (self.download)(&pin.url, &fetched, MAX_DOWNLOAD_BYTES).map_err(InstallError::Download)?;
        let hash = sha256_of(&fetched)?;
        if hash != pin.sha256 {
            return Err(InstallError::Download(anyhow!(
                "the download from {} isn't {} v{}: its SHA-256 is {}, not {}",
                pin.url,
                pin.name,
                pin.version,
                hex(&hash),
                hex(&pin.sha256)
            )));
        }
        let unpacked = staging.join("unpacked");
        fs::create_dir(&unpacked).with_context(|| format!("creating {}", unpacked.display()))?;
        let new = (self.unpack)(&fetched, &unpacked)?;
        // Not while the game might be writing the saves.
        if (self.running)() {
            return Err(InstallError::Running { saves_backup: None });
        }
        // The caller looked before the download, which can take minutes.
        if let Some(occupied) = self.occupied
            && self.game.root.join(self.name).exists()
        {
            return Err(occupied());
        }
        let saves_backup = (self.back_up_saves)().with_context(|| {
            format!(
                "backing up the save games failed, so {} wasn't installed",
                pin.name
            )
        })?;
        // Even if the game has quit again, this backup isn't one to rely on.
        if saves_backup.as_ref().is_some_and(|b| b.game_started) {
            return Err(InstallError::Running { saves_backup });
        }
        // The saves backup stays whatever happens next, so a failure says
        // where it is.
        let replace = self.occupied.is_none();
        replace_file(self.game, self.running, &new, self.name, replace)
            .map(|backup| (backup, saves_backup.clone()))
            .map_err(|e| match (e, saves_backup) {
                (InstallError::Running { .. }, saves_backup) => {
                    InstallError::Running { saves_backup }
                }
                (InstallError::Other(e), Some(b)) => InstallError::Other(e.context(format!(
                    "{} wasn't installed, but the save games were backed up to {}",
                    pin.name,
                    b.dir.display()
                ))),
                (e, _) => e,
            })
    }
}

/// Moves `new` into the game's folder as `name`, backing up the old file,
/// and returns where that went. Without `replace`, an old file is an error.
fn replace_file(
    game: &Game,
    running: &dyn Fn() -> bool,
    new: &Path,
    name: &str,
    replace: bool,
) -> Result<Option<PathBuf>, InstallError> {
    // The saves copy can take a while, and no DLL may go in under a
    // running game.
    if running() {
        return Err(InstallError::Running { saves_backup: None });
    }

    let path = game.root.join(name);
    let backup = if path.exists() {
        if !replace {
            return Err(anyhow!("a {name} turned up meanwhile, and it's left alone").into());
        }
        Some(back_up(game, &path)?)
    } else {
        None
    };
    if let Err(e) = mods::rename(new, &path) {
        let mut msg = format!("moving the new {name} into {}: {e}", game.root.display());
        if let Some(b) = &backup
            && mods::rename(b, &path).is_err()
        {
            msg.push_str(&format!(
                ". The old one is still in {}; move it back by hand",
                b.display()
            ));
        }
        return Err(anyhow!(msg).into());
    }
    Ok(backup)
}

/// Moves the old file at `path`, e.g. `dbghelp.dll`, into `mods-backup/`
/// as `dbghelp-<time>.dll` and returns where it went.
fn back_up(game: &Game, path: &Path) -> Result<PathBuf> {
    let backups = game.backup_dir();
    fs::create_dir_all(&backups).with_context(|| format!("creating {}", backups.display()))?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path.extension().unwrap_or_default().to_string_lossy();
    let mut to = backups.join(format!("{stem}-{secs}.{ext}"));
    let mut n = 1;
    while to.exists() {
        to = backups.join(format!("{stem}-{secs}-{n}.{ext}"));
        n += 1;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    mods::rename(path, &to)
        .with_context(|| format!("moving the old {name} to {}", to.display()))?;
    Ok(to)
}

/// Downloads with the system's curl, which Windows 10 and 11 and Linux
/// distributions come with, so that the server needs no TLS library of its
/// own. The pinned hash, not curl's certificate checks, is what makes the
/// file safe to use. That's also why, on Windows, a certificate revocation
/// check that can't be done (e.g. the network blocks the revocation lists)
/// doesn't fail the download.
///
/// An `https://` URL is only followed to other `https://` ones. Plain HTTP
/// is allowed only when the URL itself is `http://`, which takes setting
/// [`URL_VAR`], and such a URL may redirect to any HTTP or HTTPS one; the
/// hash check still applies.
pub fn curl(url: &str, dest: &Path, max: u64) -> Result<()> {
    match run_curl(url, dest, max, true)? {
        // curl before 7.70 doesn't know the option, and fails before it
        // downloads anything.
        Err(stderr)
            if cfg!(windows) && stderr.contains(REVOKE) && stderr.contains("is unknown") =>
        {
            run_curl(url, dest, max, false)?
        }
        r => r,
    }
    .map_err(|stderr| anyhow!("downloading {url} failed: {stderr}"))
}

const REVOKE: &str = "--ssl-revoke-best-effort";

/// Runs curl, returning what it said if it failed. `revoke` asks for
/// [`REVOKE`] on Windows.
fn run_curl(url: &str, dest: &Path, max: u64, revoke: bool) -> Result<Result<(), String>> {
    let proto = protocols(url);
    let mut cmd = Command::new(curl_program());
    cmd.args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--proto", proto, "--proto-redir", proto])
        .args(["--connect-timeout", "30", "--max-time", "600"])
        .arg("--max-filesize")
        .arg(max.to_string())
        .arg("--output")
        .arg(dest)
        .arg(url)
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
        // Only Schannel builds of curl, like Windows' own, use this; others
        // ignore it.
        if revoke {
            cmd.arg(REVOKE);
        }
    }
    #[cfg(not(windows))]
    let _ = revoke;
    let out = match cmd.output() {
        Ok(out) => out,
        Err(e) if e.kind() == io::ErrorKind::NotFound => bail!(
            "curl wasn't found on the PC, and it's needed to download EML and the ASI loader. Windows 10 and 11 come with it; on Linux, install your distribution's curl package"
        ),
        Err(e) => return Err(e).context("running curl"),
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Ok(Err(match stderr.trim() {
            "" => out.status.to_string(),
            s => s.to_owned(),
        }));
    }
    Ok(Ok(()))
}

/// The protocols curl may use for `url` and the redirects from it.
fn protocols(url: &str) -> &'static str {
    // curl takes the scheme in any case.
    if url
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("http://"))
    {
        "=http,https"
    } else {
        "=https"
    }
}

/// Windows' own curl, rather than whatever `curl.exe` is found first, which
/// on Windows includes the server's own folder.
fn curl_program() -> PathBuf {
    if cfg!(windows)
        && let Some(root) = std::env::var_os("SystemRoot")
    {
        let system = Path::new(&root).join("System32").join("curl.exe");
        if system.is_file() {
            return system;
        }
    }
    PathBuf::from("curl")
}

pub(crate) fn sha256_of(path: &Path) -> Result<[u8; 32]> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 1 << 16];
    loop {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("reading {}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parses 64 hex digits, at compile time for [`SHA256`].
pub(crate) const fn hex32(s: &str) -> [u8; 32] {
    const fn digit(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => panic!("not a lowercase hex digit"),
        }
    }
    let s = s.as_bytes();
    assert!(s.len() == 64, "a SHA-256 has 64 hex digits");
    let mut out = [0; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = digit(s[2 * i]) << 4 | digit(s[2 * i + 1]);
        i += 1;
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub const FAKE_DLL: &[u8] = b"MZ fake EML";

    #[test]
    fn plain_http_only_when_asked_for() {
        assert_eq!(protocols("https://github.com/x"), "=https");
        assert_eq!(protocols("HTTP://mirror/x"), "=http,https");
        assert_eq!(protocols("http://mirror/x"), "=http,https");
        assert_eq!(protocols("ftp://mirror/x"), "=https");
        assert_eq!(protocols("http"), "=https");
    }

    /// A pin for [`FAKE_DLL`], which [`fake_download`] serves.
    pub fn fake_pin() -> Pin {
        Pin {
            name: "EML",
            version: "9.9.9",
            url: "https://example.invalid/dbghelp.dll".to_owned(),
            sha256: Sha256::digest(FAKE_DLL).into(),
        }
    }

    pub fn fake_download(_url: &str, dest: &Path, _max: u64) -> Result<()> {
        fs::write(dest, FAKE_DLL)?;
        Ok(())
    }

    fn tampered_download(_url: &str, dest: &Path, _max: u64) -> Result<()> {
        fs::write(dest, b"MZ something else")?;
        Ok(())
    }

    fn failed_download(_url: &str, _dest: &Path, _max: u64) -> Result<()> {
        bail!("no network")
    }

    fn no_saves() -> Result<Option<saves::Backup>> {
        Ok(None)
    }

    fn saves_at(dir: &str) -> Option<saves::Backup> {
        Some(saves::Backup {
            dir: PathBuf::from(dir),
            skipped: Vec::new(),
            game_started: false,
        })
    }

    #[test]
    fn backs_up_the_saves_before_installing() {
        use std::cell::Cell;

        let (_tmp, game) = game();
        fs::write(game.root.join(DBGHELP), "MZ old").unwrap();
        let checker = Checker::default();
        let calls = Cell::new(0);
        let back_up = || {
            calls.set(calls.get() + 1);
            // Nothing in the game's folder has changed yet.
            assert_eq!(fs::read(game.root.join(DBGHELP)).unwrap(), b"MZ old");
            Ok(Some(saves::Backup {
                dir: PathBuf::from("/backups/saves-1"),
                skipped: vec!["steam-userdata-111".to_owned()],
                game_started: false,
            }))
        };

        // A bad download backs up nothing.
        install(
            &game,
            &checker,
            &fake_pin(),
            tampered_download,
            &stopped,
            &back_up,
            true,
        )
        .unwrap_err();
        assert_eq!(calls.get(), 0);

        let r = install(
            &game,
            &checker,
            &fake_pin(),
            fake_download,
            &stopped,
            &back_up,
            true,
        )
        .unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(r.saves_backup.as_deref(), Some("/backups/saves-1"));
        assert_eq!(r.saves_skipped, ["steam-userdata-111"]);
        assert!(r.installed);
        assert_eq!(fs::read(game.root.join(DBGHELP)).unwrap(), FAKE_DLL);

        // Already installed, so there's nothing to back up for.
        let r = install(
            &game,
            &checker,
            &fake_pin(),
            fake_download,
            &stopped,
            &back_up,
            false,
        )
        .unwrap();
        assert_eq!(calls.get(), 1);
        assert!(!r.installed);
    }

    #[test]
    fn a_failed_saves_backup_installs_nothing() {
        let (_tmp, game) = game();
        fs::write(game.root.join(DBGHELP), "MZ old").unwrap();
        let fail = || -> Result<Option<saves::Backup>> { bail!("disk full") };
        let e = install(
            &game,
            &Checker::default(),
            &fake_pin(),
            fake_download,
            &stopped,
            &fail,
            true,
        )
        .unwrap_err();
        let InstallError::Other(e) = e else {
            panic!("{e:?}")
        };
        let msg = format!("{e:#}");
        assert!(
            msg.contains("EML wasn't installed") && msg.contains("disk full"),
            "{msg}"
        );
        assert_eq!(fs::read(game.root.join(DBGHELP)).unwrap(), b"MZ old");
        assert!(backups(&game).is_empty());
        assert!(!game.staging_dir().exists());
    }

    fn game() -> (tempfile::TempDir, Game) {
        let tmp = tempfile::tempdir().unwrap();
        let game = Game::new(tmp.path());
        (tmp, game)
    }

    fn backups(game: &Game) -> Vec<PathBuf> {
        match fs::read_dir(game.backup_dir()) {
            Ok(entries) => entries.map(|e| e.unwrap().path()).collect(),
            Err(_) => Vec::new(),
        }
    }

    #[test]
    fn the_pinned_hash_parses() {
        assert_eq!(
            hex(&SHA256),
            "038b7a1787026007a68c82a6adeb8e79c2e644f936d4cd00f8b0db206a2349fa"
        );
        assert!(URL.contains(&format!("/v{VERSION}/")));
    }

    #[test]
    fn tells_which_eml_is_there() {
        let (_tmp, game) = game();
        let pin = fake_pin();
        let checker = Checker::default();
        assert_eq!(checker.check(&game, &pin).unwrap(), Eml::Missing);
        fs::write(game.root.join(DINPUT8), "MZ").unwrap();
        assert_eq!(checker.check(&game, &pin).unwrap(), Eml::Dinput8);
        // EML as dinput8.dll next to another tool's dbghelp.dll.
        fs::write(game.root.join(DBGHELP), "MZ old").unwrap();
        assert_eq!(checker.check(&game, &pin).unwrap(), Eml::Dinput8);
        fs::remove_file(game.root.join(DINPUT8)).unwrap();
        assert_eq!(checker.check(&game, &pin).unwrap(), Eml::Other);
        // A different size, so the cache sees the change whatever the
        // filesystem's timestamp resolution.
        fs::write(game.root.join(DBGHELP), FAKE_DLL).unwrap();
        assert_eq!(checker.check(&game, &pin).unwrap(), Eml::Current);
        assert_eq!(checker.check(&game, &pin).unwrap(), Eml::Current);
        // The pinned dbghelp.dll is what loads, whatever else is there.
        fs::write(game.root.join(DINPUT8), "MZ").unwrap();
        assert_eq!(checker.check(&game, &pin).unwrap(), Eml::Current);
    }

    #[test]
    fn installs_when_missing() {
        let (_tmp, game) = game();
        let checker = Checker::default();
        let r = install(
            &game,
            &checker,
            &fake_pin(),
            fake_download,
            &stopped,
            &no_saves,
            false,
        )
        .unwrap();
        assert_eq!(r.version, "9.9.9");
        assert_eq!(r.backup, None);
        assert_eq!(fs::read(game.root.join(DBGHELP)).unwrap(), FAKE_DLL);
        assert_eq!(checker.check(&game, &fake_pin()).unwrap(), Eml::Current);
        assert!(!game.staging_dir().exists());
        // Again, it's already there.
        let r = install(
            &game,
            &checker,
            &fake_pin(),
            failed_download,
            &stopped,
            &no_saves,
            false,
        )
        .unwrap();
        assert_eq!(r.backup, None);
    }

    #[test]
    fn refuses_a_download_that_isnt_the_pinned_file() {
        let (_tmp, game) = game();
        fs::write(game.root.join(DBGHELP), "MZ old").unwrap();
        let checker = Checker::default();
        let e = install(
            &game,
            &checker,
            &fake_pin(),
            tampered_download,
            &stopped,
            &no_saves,
            true,
        )
        .unwrap_err();
        let InstallError::Download(e) = e else {
            panic!("{e:?}")
        };
        assert!(format!("{e:#}").contains("isn't EML v9.9.9"), "{e:#}");
        assert_eq!(fs::read(game.root.join(DBGHELP)).unwrap(), b"MZ old");
        assert!(backups(&game).is_empty());
        assert!(!game.staging_dir().exists());

        let e = install(
            &game,
            &checker,
            &fake_pin(),
            failed_download,
            &stopped,
            &no_saves,
            true,
        )
        .unwrap_err();
        assert!(matches!(e, InstallError::Download(_)), "{e:?}");
        assert_eq!(fs::read(game.root.join(DBGHELP)).unwrap(), b"MZ old");
    }

    fn stopped() -> bool {
        false
    }

    #[test]
    fn installs_nothing_if_the_game_starts_during_the_download() {
        let (_tmp, game) = game();
        fs::write(game.root.join(DBGHELP), "MZ old").unwrap();
        let checker = Checker::default();
        let e = install(
            &game,
            &checker,
            &fake_pin(),
            fake_download,
            &|| true,
            &no_saves,
            true,
        )
        .unwrap_err();
        assert!(
            matches!(e, InstallError::Running { saves_backup: None }),
            "{e:?}"
        );
        assert_eq!(fs::read(game.root.join(DBGHELP)).unwrap(), b"MZ old");
        assert!(backups(&game).is_empty());
        assert!(!game.staging_dir().exists());
    }

    #[test]
    fn installs_nothing_if_the_game_starts_during_the_saves_backup() {
        use std::cell::Cell;

        let (_tmp, game) = game();
        fs::write(game.root.join(DBGHELP), "MZ old").unwrap();
        let checks = Cell::new(0);
        let running = || {
            checks.set(checks.get() + 1);
            checks.get() > 1
        };
        let backed_up = Cell::new(false);
        let back_up = || {
            assert_eq!(checks.get(), 1);
            backed_up.set(true);
            Ok(saves_at("/backups/saves-1"))
        };
        let e = install(
            &game,
            &Checker::default(),
            &fake_pin(),
            fake_download,
            &running,
            &back_up,
            true,
        )
        .unwrap_err();
        let InstallError::Running {
            saves_backup: Some(b),
        } = e
        else {
            panic!("{e:?}");
        };
        assert_eq!(b.dir, Path::new("/backups/saves-1"));
        assert!(backed_up.get());
        assert_eq!(checks.get(), 2);
        assert_eq!(fs::read(game.root.join(DBGHELP)).unwrap(), b"MZ old");
        assert!(backups(&game).is_empty());
        assert!(!game.staging_dir().exists());
    }

    /// The game may have quit again by the time the backup is done.
    #[test]
    fn installs_nothing_after_a_saves_backup_the_game_started_during() {
        let (_tmp, game) = game();
        let back_up = || {
            Ok(saves_at("/backups/saves-1").map(|b| saves::Backup {
                game_started: true,
                ..b
            }))
        };
        let e = install(
            &game,
            &Checker::default(),
            &fake_pin(),
            fake_download,
            &stopped,
            &back_up,
            false,
        )
        .unwrap_err();
        assert!(
            matches!(&e, InstallError::Running { saves_backup: Some(b) } if b.game_started),
            "{e:?}"
        );
        assert!(!game.root.join(DBGHELP).exists());
    }

    #[test]
    fn replaces_another_dbghelp_only_when_asked() {
        let (_tmp, game) = game();
        fs::write(game.root.join(DBGHELP), "MZ old").unwrap();
        let checker = Checker::default();
        let e = install(
            &game,
            &checker,
            &fake_pin(),
            fake_download,
            &stopped,
            &no_saves,
            false,
        )
        .unwrap_err();
        assert!(matches!(e, InstallError::Conflict), "{e:?}");
        assert_eq!(fs::read(game.root.join(DBGHELP)).unwrap(), b"MZ old");

        let r = install(
            &game,
            &checker,
            &fake_pin(),
            fake_download,
            &stopped,
            &no_saves,
            true,
        )
        .unwrap();
        assert_eq!(fs::read(game.root.join(DBGHELP)).unwrap(), FAKE_DLL);
        let backups = backups(&game);
        assert_eq!(backups.len(), 1);
        assert_eq!(r.backup, Some(backups[0].display().to_string()));
        assert_eq!(fs::read(&backups[0]).unwrap(), b"MZ old");
        assert!(backups[0].extension().is_some_and(|e| e == "dll"));
    }

    /// Serves `body` over HTTP on a free port of 127.0.0.1, to every
    /// request, and returns the port.
    pub fn serve(body: Vec<u8>) -> u16 {
        use std::io::Write as _;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                // Reads the request's head. It's the same for every request.
                let mut head = Vec::new();
                let mut byte = [0];
                while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n == 1) {
                    head.push(byte[0]);
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });
        port
    }

    #[test]
    fn takes_the_url_from_the_variable() {
        assert_eq!(pinned_from(None).url, URL);
        assert_eq!(pinned_from(Some(String::new())).url, URL);
        assert_eq!(
            pinned_from(Some("http://x/e.dll".into())).url,
            "http://x/e.dll"
        );
    }

    /// Installs the real pinned EML with curl, downloaded from a local
    /// server as [`URL_VAR`] would, since tests have no network. Bazel
    /// fetches the file, checked against its own copy of the hash, as
    /// `@eml_dbghelp`; the test gets its path from `EML_DBGHELP`.
    #[test]
    fn installs_the_pinned_eml_with_curl() {
        let path =
            std::env::var("EML_DBGHELP").expect("run with bazel test, which sets EML_DBGHELP");
        let dll = fs::read(&path).unwrap();
        let port = serve(dll);
        let pin = pinned_from(Some(format!("http://127.0.0.1:{port}/dbghelp.dll")));

        let (_tmp, game) = game();
        let checker = Checker::default();
        install(&game, &checker, &pin, curl, &stopped, &no_saves, false).unwrap();
        assert_eq!(checker.check(&game, &pin).unwrap(), Eml::Current);
    }

    fn download_while_another_dll_turns_up(url: &str, dest: &Path, max: u64) -> Result<()> {
        let root = dest.ancestors().find(|d| d.join("game-root").exists());
        fs::write(root.unwrap().join(DBGHELP), "MZ other")?;
        fake_download(url, dest, max)
    }

    #[test]
    fn asks_before_replacing_a_dbghelp_that_turns_up_during_the_download() {
        let (_tmp, game) = game();
        fs::write(game.root.join("game-root"), "").unwrap();
        let install = |replace| {
            install(
                &game,
                &Checker::default(),
                &fake_pin(),
                download_while_another_dll_turns_up,
                &stopped,
                &no_saves,
                replace,
            )
        };
        let e = install(false).unwrap_err();
        assert!(matches!(e, InstallError::Conflict), "{e:?}");
        assert_eq!(fs::read(game.root.join(DBGHELP)).unwrap(), b"MZ other");
        assert!(install(true).unwrap().backup.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_dinput8_counts_as_eml() {
        use std::os::unix::fs::PermissionsExt as _;
        let (_tmp, game) = game();
        let path = game.root.join(DINPUT8);
        fs::write(&path, "MZ").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        if File::open(&path).is_ok() {
            return; // Root can read it anyway.
        }
        let checker = Checker::default();
        assert!(checker.asi_loader(&game).is_err());
        assert_eq!(checker.check(&game, &fake_pin()).unwrap(), Eml::Dinput8);
        fs::write(game.root.join(DBGHELP), "MZ other").unwrap();
        assert_eq!(checker.check(&game, &fake_pin()).unwrap(), Eml::Dinput8);
    }

    #[test]
    fn leaves_dinput8_alone() {
        let (_tmp, game) = game();
        fs::write(game.root.join(DINPUT8), "MZ").unwrap();
        let e = install(
            &game,
            &Checker::default(),
            &fake_pin(),
            fake_download,
            &stopped,
            &no_saves,
            true,
        )
        .unwrap_err();
        assert!(matches!(e, InstallError::Dinput8), "{e:?}");
        assert!(!game.root.join(DBGHELP).exists());

        // So is another tool's dbghelp.dll next to it.
        fs::write(game.root.join(DBGHELP), "MZ other").unwrap();
        let e = install(
            &game,
            &Checker::default(),
            &fake_pin(),
            fake_download,
            &stopped,
            &no_saves,
            true,
        )
        .unwrap_err();
        assert!(matches!(e, InstallError::Dinput8), "{e:?}");
        assert_eq!(fs::read(game.root.join(DBGHELP)).unwrap(), b"MZ other");
    }
}
