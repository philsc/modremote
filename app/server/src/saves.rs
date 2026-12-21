//! Backing up Enshrouded's save games, before EML is installed or when
//! asked to.
//!
//! The game keeps its saves in `<user>\Saved Games\Enshrouded`, wherever
//! Windows has that folder (under Proton, the same folder inside the game's
//! Wine prefix), and Steam Cloud keeps its copy in
//! `Steam/userdata/<account>/1203620`. Which of them holds the saves
//! depends on the setup, so every one that exists is copied.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};

/// Enshrouded's Steam app id, which names its folders in Steam's userdata
/// and Proton's compatdata.
const APP_ID: &str = "1203620";

/// Where the saves may be.
#[derive(Clone, Debug)]
pub struct Locations {
    /// The game's own save folders that may exist.
    pub saved_games: Vec<PathBuf>,
    /// The Steam installs whose `userdata` may hold Steam Cloud's copy.
    pub steam_roots: Vec<PathBuf>,
}

/// Where Windows says the user's Saved Games folder is.
#[cfg(windows)]
fn known_saved_games() -> Option<PathBuf> {
    use std::ffi::{OsString, c_void};
    use std::os::windows::ffi::OsStringExt as _;

    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);
    // FOLDERID_SavedGames, {4C5C32FF-BB9D-43B0-B5B4-2D72E54EAAA4}.
    const SAVED_GAMES: Guid = Guid(
        0x4C5C_32FF,
        0xBB9D,
        0x43B0,
        [0xB5, 0xB4, 0x2D, 0x72, 0xE5, 0x4E, 0xAA, 0xA4],
    );

    #[link(name = "shell32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn SHGetKnownFolderPath(
            id: *const Guid,
            flags: u32,
            token: *mut c_void,
            path: *mut *mut u16,
        ) -> i32;
    }
    #[link(name = "ole32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn CoTaskMemFree(p: *mut c_void);
    }

    let mut path = std::ptr::null_mut();
    // SAFETY: the arguments are as documented; `path` is freed below, which
    // it must be even if the call fails, and read only if it succeeded, as
    // a NUL-terminated string.
    unsafe {
        let hr = SHGetKnownFolderPath(&SAVED_GAMES, 0, std::ptr::null_mut(), &mut path);
        let dir = (hr >= 0 && !path.is_null()).then(|| {
            let len = (0..).take_while(|&i| *path.add(i) != 0).count();
            PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(path, len)))
        });
        CoTaskMemFree(path.cast());
        dir
    }
}

impl Locations {
    /// The usual places for the game in `game_root`.
    pub fn for_game(game_root: &Path) -> Locations {
        let mut saved_games = Vec::new();
        // Saved Games can be moved, e.g. by OneDrive's folder backup, so
        // Windows is asked where it is. The usual place is also checked, in
        // case the saves stayed behind.
        #[cfg(windows)]
        for dir in known_saved_games()
            .into_iter()
            .chain(dirs::home_dir().map(|h| h.join("Saved Games")))
        {
            let dir = dir.join("Enshrouded");
            if !saved_games.contains(&dir) {
                saved_games.push(dir);
            }
        }
        // Under Proton, the prefix is in the library the game is in, which
        // is two folders up from `steamapps/common/Enshrouded`. A relative
        // or symlinked `game_root` is resolved first, so that walking up
        // reaches it.
        #[cfg(not(windows))]
        if let Some(steamapps) = fs::canonicalize(game_root)
            .unwrap_or_else(|_| game_root.to_owned())
            .parent()
            .and_then(Path::parent)
        {
            saved_games.push(
                steamapps
                    .join("compatdata")
                    .join(APP_ID)
                    .join("pfx/drive_c/users/steamuser/Saved Games/Enshrouded"),
            );
        }
        #[cfg(windows)]
        let _ = game_root;
        Locations {
            saved_games,
            steam_roots: crate::gamedir::steam_roots(),
        }
    }

    /// The folders that exist now, each with the name its copy gets in a
    /// backup. A folder reached two ways, e.g. through `~/.steam/steam`,
    /// which links to `~/.local/share/Steam`, is listed once.
    pub fn sources(&self) -> Vec<(String, PathBuf)> {
        let mut found = Vec::new();
        for dir in &self.saved_games {
            found.push(("saved-games".to_owned(), dir.clone()));
        }
        for root in &self.steam_roots {
            let Ok(accounts) = fs::read_dir(root.join("userdata")) else {
                continue;
            };
            let mut accounts: Vec<_> = accounts.flatten().map(|e| e.path()).collect();
            accounts.sort();
            for account in accounts {
                let id = account
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                found.push((format!("steam-userdata-{id}"), account.join(APP_ID)));
            }
        }

        let mut seen = Vec::new();
        let mut names = Vec::new();
        let mut sources = Vec::new();
        for (name, dir) in found {
            if !dir.is_dir() {
                continue;
            }
            let real = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if seen.contains(&real) {
                continue;
            }
            seen.push(real);
            let mut unique = name.clone();
            let mut n = 2;
            while names.contains(&unique) {
                unique = format!("{name}-{n}");
                n += 1;
            }
            names.push(unique.clone());
            sources.push((unique, dir));
        }
        sources
    }
}

/// The year, month, day, hour, minute and second in UTC, `secs` since 1970.
pub fn utc_parts(secs: u64) -> (u64, u64, u64, u64, u64, u64) {
    let (days, secs) = (secs / 86400, secs % 86400);
    // Howard Hinnant's civil_from_days, for days since 1970-01-01.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    (year, month, day, secs / 3600, secs / 60 % 60, secs % 60)
}

/// `secs` since 1970 as a UTC time that sorts in order and can be in a
/// file name, e.g. `2026-12-19_14-03-05Z`.
fn utc(secs: u64) -> String {
    let (year, month, day, h, m, s) = utc_parts(secs);
    format!("{year:04}-{month:02}-{day:02}_{h:02}-{m:02}-{s:02}Z")
}

/// What the names of backups start with.
pub const BACKUP_PREFIX: &str = "saves-";
/// Goes before a backup's name while it's being copied. A backup cut short,
/// e.g. by a power cut, keeps it, so it can't be taken for a complete one.
const PARTIAL_PREFIX: &str = ".partial-";
/// How long to keep trying to give a complete backup its name. Saves can be
/// hundreds of MB, so on Windows, Defender may still be scanning the copy
/// for longer than after a mod's install.
const RENAME_LIMIT: Duration = Duration::from_secs(30);

/// A saves backup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backup {
    /// The folder the saves were copied to.
    pub dir: PathBuf,
    /// The Steam Cloud copies left out of it, by their folder name, e.g.
    /// `steam-userdata-111`. `SKIPPED_FILE` in it says why.
    pub skipped: Vec<String>,
    /// Whether the game was running once the saves were copied, so that it
    /// may have been writing one meanwhile. `GAME_STARTED_FILE` in the
    /// backup says so too.
    pub game_started: bool,
}

/// Copies every save folder in `locations` into a new folder in
/// `backups_dir` and returns it, or `None` if there was no save folder to
/// copy. It gets its name, `saves-<time>`, only once it is complete. A
/// backup that fails partway is removed. If only giving it its name fails,
/// the copy is complete, so it's kept and the error says where it is.
///
/// Steam Cloud's copies are best-effort once one of the game's own save
/// folders has been copied: one that can't be copied, e.g. another Steam
/// account's or a file Steam holds open while it syncs, is left out,
/// logged and listed in `SKIPPED_FILE` in the backup, rather than failing
/// the backup and with it an EML install.
///
/// The caller checks that the game isn't running before this. The copy can
/// take a while, so `running` is asked again after it. If the game started,
/// the backup is kept, but marked with `GAME_STARTED_FILE` before it gets
/// its name, so that it's never taken for a good one.
pub fn back_up(
    locations: &Locations,
    backups_dir: &Path,
    running: &dyn Fn() -> bool,
) -> Result<Option<Backup>> {
    let sources = locations.sources();
    if sources.is_empty() {
        return Ok(None);
    }
    fs::create_dir_all(backups_dir)
        .with_context(|| format!("creating {}", backups_dir.display()))?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let time = utc(secs);
    let mut name = format!("{BACKUP_PREFIX}{time}");
    let mut n = 1;
    // create_dir, not create_dir_all, so that two backups in the same
    // second can't share a folder.
    let (partial, dest) = loop {
        let partial = backups_dir.join(format!("{PARTIAL_PREFIX}{name}"));
        let dest = backups_dir.join(&name);
        if !dest.exists() {
            match fs::create_dir(&partial) {
                Ok(()) => break (partial, dest),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    return Err(e).with_context(|| format!("creating {}", partial.display()));
                }
            }
        }
        name = format!("{BACKUP_PREFIX}{time}-{n}");
        n += 1;
    };
    let copied = copy_sources(&sources, &partial).and_then(|skipped| {
        let game_started = running();
        if game_started {
            let file = partial.join(GAME_STARTED_FILE);
            fs::write(&file, GAME_STARTED_NOTE)
                .with_context(|| format!("writing {}", file.display()))?;
        }
        Ok((skipped, game_started))
    });
    let (skipped, game_started) = match copied {
        Ok(copied) => copied,
        Err(e) => {
            let _ = fs::remove_dir_all(&partial);
            return Err(e);
        }
    };
    if let Err(e) = crate::mods::rename_within(&partial, &dest, RENAME_LIMIT) {
        let e = anyhow!(
            "the save games were copied to {}, but it couldn't be renamed to {name}: {e}. The copy was kept; rename it by hand to use it as a backup",
            partial.display()
        );
        // The folder looks like one cut short, so the log says otherwise.
        crate::log::info(format!("{e:#}"));
        return Err(e);
    }
    Ok(Some(Backup {
        dir: dest,
        skipped,
        game_started,
    }))
}

/// The file in a backup that lists the Steam Cloud copies left out of it.
pub const SKIPPED_FILE: &str = "skipped.txt";
/// The file that marks a backup during which the game started.
pub const GAME_STARTED_FILE: &str = "game-started.txt";
const GAME_STARTED_NOTE: &str =
    "Enshrouded started while this backup was being made, so it may hold a half-written save.\n";

/// Returns the names of the Steam Cloud copies left out.
fn copy_sources(sources: &[(String, PathBuf)], dest: &Path) -> Result<Vec<String>> {
    let mut saved_games_copied = false;
    let mut skipped = Vec::new();
    let mut reasons = String::new();
    // `sources` lists the game's own folders first.
    for (name, dir) in sources {
        let target = dest.join(name);
        match copy_dir(dir, &target).with_context(|| format!("backing up {}", dir.display())) {
            Ok(()) => saved_games_copied |= name.starts_with("saved-games"),
            Err(e) if saved_games_copied && name.starts_with("steam-userdata-") => {
                let _ = fs::remove_dir_all(&target);
                crate::log::info(format!("left out of the saves backup: {e:#}"));
                reasons.push_str(&format!("{name}: {e:#}\n"));
                skipped.push(name.clone());
            }
            Err(e) => return Err(e),
        }
    }
    if !skipped.is_empty() {
        let file = dest.join(SKIPPED_FILE);
        fs::write(&file, reasons).with_context(|| format!("writing {}", file.display()))?;
    }
    Ok(skipped)
}

/// Copies the folder `from` to the new folder `to`. Links are left out:
/// saves have none, and following one could copy far more than the saves.
fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir(to).with_context(|| format!("creating {}", to.display()))?;
    for entry in fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let entry = entry.with_context(|| format!("reading {}", from.display()))?;
        let kind = entry
            .file_type()
            .with_context(|| format!("reading {}", entry.path().display()))?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &target).with_context(|| {
                format!("copying {} to {}", entry.path().display(), target.display())
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn names_backups_by_utc_time() {
        assert_eq!(utc(0), "1970-01-01_00-00-00Z");
        assert_eq!(utc(951_825_600), "2000-02-29_12-00-00Z");
        assert_eq!(utc(1_798_207_385), "2026-12-25_14-03-05Z");
    }

    /// Save folders in `tmp`: the game's own, and Steam Cloud's for two
    /// accounts, one of them without Enshrouded.
    pub fn fake_saves(tmp: &Path) -> Locations {
        let saved = tmp.join("Saved Games/Enshrouded");
        fs::create_dir_all(&saved).unwrap();
        fs::write(saved.join("3ad85aea"), "world").unwrap();
        fs::write(saved.join("enshrouded_local.json"), "{}").unwrap();
        let steam = tmp.join("Steam");
        let remote = steam.join("userdata/111").join(APP_ID).join("remote");
        fs::create_dir_all(&remote).unwrap();
        fs::write(remote.join("3ad85aea-1"), "cloud world").unwrap();
        fs::create_dir_all(steam.join("userdata/222/730")).unwrap();
        Locations {
            saved_games: vec![saved, tmp.join("missing")],
            steam_roots: vec![steam, tmp.join("no-steam")],
        }
    }

    #[test]
    fn copies_every_save_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let locations = fake_saves(tmp.path());
        let backups = tmp.path().join("save-backups");
        let backup = back_up(&locations, &backups, &|| false).unwrap().unwrap();
        assert!(backup.skipped.is_empty());
        assert!(!backup.dir.join(SKIPPED_FILE).exists());
        let dest = backup.dir;
        assert_eq!(dest.parent(), Some(backups.as_path()));
        assert_eq!(
            fs::read_to_string(dest.join("saved-games/3ad85aea")).unwrap(),
            "world"
        );
        assert!(dest.join("saved-games/enshrouded_local.json").is_file());
        assert_eq!(
            fs::read_to_string(dest.join("steam-userdata-111/remote/3ad85aea-1")).unwrap(),
            "cloud world"
        );
        assert!(!dest.join("steam-userdata-222").exists());

        // A second backup in the same second gets its own folder.
        let again = back_up(&locations, &backups, &|| false)
            .unwrap()
            .unwrap()
            .dir;
        assert_ne!(again, dest);
        assert!(again.join("saved-games/3ad85aea").is_file());

        // Both were renamed once they were complete.
        let names: Vec<_> = fs::read_dir(&backups)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names.len(), 2);
        assert!(
            names.iter().all(|n| n.starts_with(BACKUP_PREFIX)),
            "{names:?}"
        );
    }

    #[test]
    fn marks_a_backup_during_which_the_game_started() {
        let tmp = tempfile::tempdir().unwrap();
        let locations = fake_saves(tmp.path());
        let backups = tmp.path().join("save-backups");
        let good = back_up(&locations, &backups, &|| false).unwrap().unwrap();
        assert!(!good.game_started);
        assert!(!good.dir.join(GAME_STARTED_FILE).exists());

        let running = || {
            // The saves are copied, but the backup can't be seen yet.
            let partial = fs::read_dir(&backups)
                .unwrap()
                .map(|e| e.unwrap())
                .find(|e| e.file_name().to_string_lossy().starts_with(PARTIAL_PREFIX))
                .unwrap();
            assert!(partial.path().join("saved-games/3ad85aea").is_file());
            true
        };
        let marked = back_up(&locations, &backups, &running).unwrap().unwrap();
        assert!(marked.game_started);
        assert!(marked.dir.join("saved-games/3ad85aea").is_file());
        assert!(marked.dir.join(GAME_STARTED_FILE).is_file());
    }

    /// On Windows this would keep trying for `RENAME_LIMIT`.
    #[cfg(unix)]
    #[test]
    fn a_complete_copy_that_cant_be_renamed_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let locations = fake_saves(tmp.path());
        let backups = tmp.path().join("save-backups");
        // Once the saves are copied, a folder that isn't empty takes the
        // backup's name.
        let partial = std::cell::OnceCell::new();
        let running = || {
            let dir = fs::read_dir(&backups).unwrap().next().unwrap().unwrap();
            let name = dir.file_name().into_string().unwrap();
            let dest = backups.join(name.strip_prefix(PARTIAL_PREFIX).unwrap());
            fs::create_dir_all(dest.join("in-the-way")).unwrap();
            partial.set(dir.path()).unwrap();
            false
        };
        let e = format!("{:#}", back_up(&locations, &backups, &running).unwrap_err());
        let partial = partial.get().unwrap();
        assert!(e.contains(&partial.display().to_string()), "{e}");
        assert_eq!(
            fs::read_to_string(partial.join("saved-games/3ad85aea")).unwrap(),
            "world"
        );
    }

    #[test]
    fn nothing_to_back_up_is_no_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let locations = Locations {
            saved_games: vec![tmp.path().join("missing")],
            steam_roots: vec![tmp.path().join("no-steam")],
        };
        let backups = tmp.path().join("save-backups");
        assert_eq!(back_up(&locations, &backups, &|| false).unwrap(), None);
        assert!(!backups.exists());
    }

    #[cfg(unix)]
    #[test]
    fn lists_a_linked_steam_once() {
        let tmp = tempfile::tempdir().unwrap();
        let mut locations = fake_saves(tmp.path());
        let link = tmp.path().join("steam-link");
        std::os::unix::fs::symlink(tmp.path().join("Steam"), &link).unwrap();
        locations.steam_roots.push(link);
        let names: Vec<_> = locations.sources().into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["saved-games", "steam-userdata-111"]);
    }

    /// Makes `dir` unreadable, or returns false if it can still be read,
    /// as it can by root, in which case there is nothing to test.
    #[cfg(unix)]
    fn make_unreadable(dir: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o000)).unwrap();
        fs::read_dir(dir).is_err()
    }

    #[cfg(unix)]
    fn make_readable(dir: &Path) {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_backup_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let locations = fake_saves(tmp.path());
        let unreadable = tmp.path().join("Saved Games/Enshrouded");
        if !make_unreadable(&unreadable) {
            return;
        }
        let backups = tmp.path().join("save-backups");
        let e = back_up(&locations, &backups, &|| false).unwrap_err();
        make_readable(&unreadable);
        assert!(format!("{e:#}").contains("backing up"), "{e:#}");
        assert_eq!(fs::read_dir(&backups).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_steam_copy_is_left_out() {
        let tmp = tempfile::tempdir().unwrap();
        let locations = fake_saves(tmp.path());
        let unreadable = tmp
            .path()
            .join("Steam/userdata/111")
            .join(APP_ID)
            .join("remote");
        if !make_unreadable(&unreadable) {
            return;
        }
        let backups = tmp.path().join("save-backups");
        let dest = back_up(&locations, &backups, &|| false);
        make_readable(&unreadable);
        let backup = dest.unwrap().unwrap();
        assert_eq!(backup.skipped, ["steam-userdata-111"]);
        let dest = backup.dir;
        assert!(dest.join("saved-games/3ad85aea").is_file());
        assert!(!dest.join("steam-userdata-111").exists());
        let skipped = fs::read_to_string(dest.join(SKIPPED_FILE)).unwrap();
        assert!(skipped.starts_with("steam-userdata-111: "), "{skipped}");
    }

    /// Without the game's own saves, Steam Cloud's copy may be the only
    /// one, so it isn't left out.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_steam_copy_fails_without_saved_games() {
        let tmp = tempfile::tempdir().unwrap();
        let mut locations = fake_saves(tmp.path());
        locations.saved_games.clear();
        let unreadable = tmp
            .path()
            .join("Steam/userdata/111")
            .join(APP_ID)
            .join("remote");
        if !make_unreadable(&unreadable) {
            return;
        }
        let backups = tmp.path().join("save-backups");
        let e = back_up(&locations, &backups, &|| false);
        make_readable(&unreadable);
        assert!(format!("{:#}", e.unwrap_err()).contains("backing up"));
        assert_eq!(fs::read_dir(&backups).unwrap().count(), 0);
    }

    #[cfg(not(windows))]
    #[test]
    fn looks_in_the_proton_prefix() {
        let l = Locations::for_game(Path::new("/lib/steamapps/common/Enshrouded"));
        assert_eq!(
            l.saved_games,
            [PathBuf::from(
                "/lib/steamapps/compatdata/1203620/pfx/drive_c/users/steamuser/Saved Games/Enshrouded"
            )]
        );
    }

    /// A game folder given through a link (or a relative path) is resolved
    /// before walking up to its library.
    #[cfg(not(windows))]
    #[test]
    fn resolves_the_game_folder_first() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let game = root.join("lib/steamapps/common/Enshrouded");
        fs::create_dir_all(&game).unwrap();
        let link = root.join("game");
        std::os::unix::fs::symlink(&game, &link).unwrap();
        let l = Locations::for_game(&link);
        assert_eq!(
            l.saved_games,
            [root.join(
                "lib/steamapps/compatdata/1203620/pfx/drive_c/users/steamuser/Saved Games/Enshrouded"
            )]
        );
    }
}
