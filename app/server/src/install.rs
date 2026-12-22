//! Installing mods from an uploaded zip.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use modremote_core::{InstallResult, WINDOWS_RESERVED, valid_mod_id};

use crate::asi_mods;
use crate::eml::BackUpSaves;
use crate::greeneye_mods;
use crate::mods::{self, Game, Manifest};
use crate::saves;

/// The most a zip may hold once extracted. Most Enshrouded mods are
/// a few megabytes, but one with pictures of the whole map is 400.
pub const MAX_EXTRACTED_BYTES: u64 = 1 << 30;
const MAX_ENTRIES: usize = 20_000;

#[derive(Debug)]
pub enum InstallError {
    /// Mods with these ids are already installed, and replacing them wasn't
    /// asked for.
    Conflicts {
        ids: Vec<String>,
        /// The `.asi` files that replacing them would remove, see
        /// [`InstallResult::removed_plugins`].
        removes: Vec<String>,
    },
    /// The game was started while the save games were backed up, so nothing
    /// was installed.
    Running { saves_backup: Option<saves::Backup> },
    /// The zip isn't a mod that can be installed.
    Invalid(anyhow::Error),
    /// The PC couldn't do its part, e.g. write to the game's folder.
    Other(anyhow::Error),
}

/// Says the zip is at fault for `e`.
fn invalid(e: impl Into<anyhow::Error>) -> InstallError {
    InstallError::Invalid(e.into())
}

impl From<anyhow::Error> for InstallError {
    fn from(e: anyhow::Error) -> Self {
        InstallError::Other(e)
    }
}

/// What installing a mod that comes with its loader needs to know and do.
pub struct Host<'a> {
    /// Whether the game runs on Windows, rather than under Proton.
    pub windows: bool,
    pub running: &'a dyn Fn() -> bool,
    pub back_up_saves: BackUpSaves<'a>,
}

/// Installs every EML mod in the zip: each folder with a `mod.json`, at
/// any depth. A mod that is already installed, in any folder, is refused
/// unless `replace`, in which case its old copies are moved to
/// `mods-backup/` and the new one takes their place, enabled unless every
/// old copy was disabled. A zip without a `mod.json` but with an `.asi` file
/// is an ASI mod, which [`asi_mods::install`] installs. One with a Greeneye
/// mod, which has a `mod.json` too, is [`greeneye_mods::install`]'s.
///
/// The zip is extracted into [`Game::staging_dir`], which this empties
/// first, so installs must not run at the same time.
pub fn install_zip(
    game: &Game,
    zip: impl Read + Seek,
    replace: bool,
    host: &Host,
) -> Result<InstallResult, InstallError> {
    fs::create_dir_all(game.enabled_dir()).context("creating the mods folder")?;
    // Extracting into the game's folder keeps the final moves on one
    // filesystem, where they are renames, and out of mods/, which EML loads
    // in full. Anything already there was left by an install that didn't
    // finish, e.g. because the server was killed.
    let staging_root = game.staging_dir();
    match fs::remove_dir_all(&staging_root) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            return Err(anyhow::Error::from(e)
                .context(format!("removing {}", staging_root.display()))
                .into());
        }
        _ => {}
    }
    fs::create_dir_all(&staging_root)
        .with_context(|| format!("creating {}", staging_root.display()))?;
    let staging = tempfile::Builder::new()
        .prefix("upload-")
        .tempdir_in(&staging_root)
        .context("creating a folder to extract into")?;
    let result = install_from(game, zip, replace, host, staging.path());
    drop(staging);
    let _ = fs::remove_dir(&staging_root);
    result
}

fn install_from(
    game: &Game,
    zip: impl Read + Seek,
    replace: bool,
    host: &Host,
    staging: &Path,
) -> Result<InstallResult, InstallError> {
    extract(zip, staging)?;
    if let Some(zip) = greeneye_mods::read_zip(staging)? {
        return greeneye_mods::install(game, zip, replace, host);
    }

    let found = find_mods(staging)?;
    if found.is_empty() {
        if asi_mods::has_plugin(staging)? {
            return asi_mods::install(game, staging, replace);
        }
        return Err(invalid(anyhow::anyhow!(not_a_mod(staging)?)));
    }
    // An ASI mod in the same zip isn't one this installs.
    let left_out = asi_mods::plugins_outside(staging, &found)?;
    let mut mods = Vec::new();
    let mut ids = HashSet::new();
    for dir in found {
        let manifest = Manifest::read(&dir).map_err(invalid)?;
        if !valid_mod_id(&manifest.id) {
            return Err(invalid(anyhow::anyhow!(
                "{:?} in the zip isn't a valid mod id",
                manifest.id
            )));
        }
        if !ids.insert(manifest.id.clone()) {
            return Err(invalid(anyhow::anyhow!(
                "the zip has two mods with the id {:?}",
                manifest.id
            )));
        }
        mods.push((manifest.id, dir));
    }

    let mut conflicts = Vec::new();
    // Each id that is installed, the old copies it backs up, and whether
    // every one of its copies was disabled.
    let mut existing = Vec::new();
    // A folder can be a copy of two of the ids, one by its name and the
    // other by its mod.json. It's backed up once, by the first of them, so
    // the second doesn't back up what the first just installed there. It
    // still counts for where the second goes.
    let mut claimed = HashSet::new();
    for (id, _) in &mods {
        let copies = game.copies_of(id)?;
        if copies.is_empty() {
            continue;
        }
        conflicts.push(id.clone());
        let all_disabled = copies.iter().all(|(_, enabled)| !enabled);
        let copies: Vec<_> = copies
            .into_iter()
            .filter(|(path, _)| claimed.insert(path.clone()))
            .collect();
        existing.push((id.clone(), copies, all_disabled));
    }
    if !conflicts.is_empty() && !replace {
        return Err(InstallError::Conflicts {
            ids: conflicts,
            removes: Vec::new(),
        });
    }

    let mut result = InstallResult {
        left_out,
        ..InstallResult::default()
    };
    for (id, dir) in mods {
        let (old, all_disabled) = existing
            .iter()
            .find(|(old_id, _, _)| *old_id == id)
            .map_or((&[][..], false), |(_, copies, all_disabled)| {
                (copies.as_slice(), *all_disabled)
            });
        let target_dir = if all_disabled {
            game.disabled_dir()
        } else {
            game.enabled_dir()
        };
        let target = target_dir.join(&id);
        // The old copies and where they went.
        let mut moved = Vec::new();
        let step = (|| {
            for (path, _) in old {
                moved.push((path.clone(), back_up(game, &id, path)?));
            }
            fs::create_dir_all(&target_dir)
                .with_context(|| format!("creating {}", target_dir.display()))?;
            mods::rename(&dir, &target)
                .with_context(|| format!("moving the new mod to {}", target.display()))
        })();
        if let Err(e) = step {
            return Err(failed(e, &id, &moved, &result.installed).into());
        }
        if conflicts.contains(&id) {
            result.replaced.push(id.clone());
        }
        result.installed.push(id);
    }
    Ok(result)
}

/// Why the zip extracted into `staging`, which has no mod in it, isn't one.
fn not_a_mod(staging: &Path) -> Result<&'static str> {
    // Kiln's own mods go in `kiln/native/<mod>/`, next to a `native.json`.
    let mut queue = vec![staging.to_path_buf()];
    while let Some(dir) = queue.pop() {
        for entry in fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name == "kiln" || name == "native.json" {
                return Ok(
                    "the zip is a mod for Kiln, which Mod Remote doesn't support. If the mod's page has another download, e.g. for the Ultimate ASI Loader or EML, upload that one instead",
                );
            }
            if entry.file_type()?.is_dir() {
                queue.push(entry.path());
            }
        }
    }
    Ok(
        "the zip has no mod.json or .asi file in it, so it isn't an EML, ASI or Greeneye mod (Shroudtopia mods aren't supported, and EML and the ASI loader are installed with the buttons at the top of the page)",
    )
}

/// Puts back the old copies of `id` that were `moved` away before its new
/// copy couldn't be installed, and says in `e` what state that left.
fn failed(
    e: anyhow::Error,
    id: &str,
    moved: &[(PathBuf, PathBuf)],
    installed: &[String],
) -> anyhow::Error {
    let mut msg = format!("{e:#}");
    let mut stranded = Vec::new();
    for (path, backup) in moved {
        if mods::rename(backup, path).is_err() {
            stranded.push(backup.display().to_string());
        }
    }
    if !stranded.is_empty() {
        msg.push_str(&format!(
            ". The old copy of {id} is in {}",
            stranded.join(" and ")
        ));
    } else if !moved.is_empty() {
        msg.push_str(&format!(". The old copy of {id} was put back"));
    }
    if !installed.is_empty() {
        msg.push_str(&format!(
            ". {} from the same zip were installed",
            installed.join(", ")
        ));
    }
    anyhow::anyhow!(msg)
}

/// Moves `path` into `mods-backup/` and returns where it went.
fn back_up(game: &Game, id: &str, path: &Path) -> Result<PathBuf> {
    let backups = game.backup_dir();
    fs::create_dir_all(&backups).with_context(|| format!("creating {}", backups.display()))?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut to = backups.join(format!("{id}-{secs}"));
    let mut n = 1;
    while to.exists() {
        to = backups.join(format!("{id}-{secs}-{n}"));
        n += 1;
    }
    mods::rename(path, &to).with_context(|| format!("moving the old copy to {}", to.display()))?;
    Ok(to)
}

/// Extracts `zip` into `dest`, refusing entries that would land outside it,
/// symlinks, and archives that are too big.
fn extract(zip: impl Read + Seek, dest: &Path) -> Result<(), InstallError> {
    let mut archive = zip::ZipArchive::new(zip)
        .context("the upload isn't a valid zip file")
        .map_err(invalid)?;
    if archive.len() > MAX_ENTRIES {
        return Err(invalid(anyhow::anyhow!(
            "the zip has more than {MAX_ENTRIES} files"
        )));
    }
    let mut total = 0u64;
    let mut seen = Seen::default();
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .context("reading the zip")
            .map_err(invalid)?;
        let Some(rel) = entry.enclosed_name() else {
            return Err(invalid(anyhow::anyhow!(
                "the zip has an unsafe path {:?}",
                entry.name()
            )));
        };
        if entry.is_symlink() {
            return Err(invalid(anyhow::anyhow!(
                "the zip has a symlink {:?}",
                entry.name()
            )));
        }
        seen.check(&rel, entry.is_dir()).map_err(invalid)?;
        let path = dest.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&path).with_context(|| format!("creating {}", path.display()))?;
            continue;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        let mut out =
            fs::File::create(&path).with_context(|| format!("creating {}", path.display()))?;
        // The sizes in the zip's headers can lie, so count what comes out.
        let budget = MAX_EXTRACTED_BYTES - total;
        let mut written = 0u64;
        let mut buf = [0u8; 64 * 1024];
        loop {
            // A read fails on a damaged zip, a write on a full disk.
            let n = entry
                .read(&mut buf)
                .with_context(|| format!("extracting {}", entry.name()))
                .map_err(invalid)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > budget {
                return Err(invalid(anyhow::anyhow!(
                    "the zip holds more than {} MiB",
                    MAX_EXTRACTED_BYTES >> 20
                )));
            }
            out.write_all(&buf[..n])
                .with_context(|| format!("writing {}", path.display()))?;
        }
        total += written;
    }
    Ok(())
}

/// The paths a zip's entries have made so far, in lower case, as Windows
/// compares them.
#[derive(Default)]
struct Seen {
    files: HashSet<String>,
    folders: HashSet<String>,
}

impl Seen {
    /// Refuses an entry that can't be extracted on Windows, where the game
    /// runs, so that the zip gets the blame, not the PC: a name Windows
    /// doesn't allow, or a file and a folder at the same path.
    fn check(&mut self, rel: &Path, is_dir: bool) -> Result<()> {
        let mut parts = Vec::new();
        for c in rel.components() {
            let Component::Normal(name) = c else {
                anyhow::bail!("the zip has an unsafe path {:?}", rel.display().to_string());
            };
            let name = name.to_string_lossy();
            let stem = name.split('.').next().unwrap_or_default().trim_end();
            let bad = name.ends_with(['.', ' '])
                || name.contains(['<', '>', ':', '"', '|', '?', '*', '\\'])
                || name.chars().any(char::is_control)
                || WINDOWS_RESERVED.contains(&stem.to_ascii_lowercase().as_str());
            if bad {
                anyhow::bail!("the zip has a name Windows doesn't allow: {name:?}");
            }
            parts.push(name.to_lowercase());
        }
        let clash = || {
            anyhow::anyhow!(
                "the zip has a file and a folder both at {:?}",
                rel.display().to_string()
            )
        };
        for n in 1..parts.len() {
            let folder = parts[..n].join("/");
            if self.files.contains(&folder) {
                return Err(clash());
            }
            self.folders.insert(folder);
        }
        let path = parts.join("/");
        if is_dir {
            if self.files.contains(&path) {
                return Err(clash());
            }
            self.folders.insert(path);
        } else {
            if self.folders.contains(&path) {
                return Err(clash());
            }
            self.files.insert(path);
        }
        Ok(())
    }
}

/// The folders under `root` with a `mod.json`, leaving out any inside
/// another, in a stable order.
fn find_mods(root: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut queue = vec![root.to_path_buf()];
    while let Some(dir) = queue.pop() {
        if dir.join("mod.json").is_file() {
            // A mod's own subfolders are its files, not more mods.
            found.push(dir);
            continue;
        }
        let mut subdirs = Vec::new();
        for entry in fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                subdirs.push(entry.path());
            }
        }
        subdirs.sort();
        queue.extend(subdirs.into_iter().rev());
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use zip::write::SimpleFileOptions;

    use super::*;

    /// Installs on a PC with nothing that a loader's install would need.
    fn install_zip(
        game: &Game,
        zip: impl Read + Seek,
        replace: bool,
    ) -> Result<InstallResult, InstallError> {
        let host = Host {
            windows: true,
            running: &|| false,
            back_up_saves: &|| panic!("the saves were backed up"),
        };
        super::install_zip(game, zip, replace, &host)
    }

    fn manifest(id: &str, version: &str) -> String {
        format!(r#"{{"id":"{id}","name":"{id}","version":"{version}","capabilities":["patch"]}}"#)
    }

    fn zip_of(files: &[(&str, &str)]) -> Cursor<Vec<u8>> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, body) in files {
            w.start_file(*name, SimpleFileOptions::default()).unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        let mut c = w.finish().unwrap();
        c.set_position(0);
        c
    }

    fn game() -> (tempfile::TempDir, Game) {
        let tmp = tempfile::tempdir().unwrap();
        let game = Game::new(tmp.path());
        (tmp, game)
    }

    fn other(r: Result<InstallResult, InstallError>) -> String {
        match r {
            Err(InstallError::Other(e)) => format!("{e:#}"),
            r => panic!("expected an error of the PC's, got {r:?}"),
        }
    }

    fn invalid(r: Result<InstallResult, InstallError>) -> String {
        match r {
            Err(InstallError::Invalid(e)) => format!("{e:#}"),
            r => panic!("expected an error of the zip's, got {r:?}"),
        }
    }

    #[test]
    fn installs_a_mod_at_the_top() {
        let (_tmp, game) = game();
        let zip = zip_of(&[
            ("mod.json", &manifest("bags", "1.0.0")),
            ("src/mod.lua", "--"),
        ]);
        let r = install_zip(&game, zip, false).unwrap();
        assert_eq!(r.installed, ["bags"]);
        assert!(r.replaced.is_empty());
        assert!(game.enabled_dir().join("bags/src/mod.lua").is_file());
        // The staging folder is gone.
        assert_eq!(fs::read_dir(game.enabled_dir()).unwrap().count(), 1);
        assert!(!game.staging_dir().exists());
    }

    #[test]
    fn removes_what_an_unfinished_install_left() {
        let (_tmp, game) = game();
        let stale = game.staging_dir().join("upload-old");
        fs::create_dir_all(&stale).unwrap();
        fs::write(stale.join("mod.json"), manifest("stale", "1")).unwrap();
        let zip = zip_of(&[("mod.json", &manifest("bags", "1.0.0"))]);
        assert_eq!(install_zip(&game, zip, false).unwrap().installed, ["bags"]);
        assert!(!game.staging_dir().exists());
        let mods = game.list().unwrap();
        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].folder, "bags");
    }

    #[test]
    fn installs_nested_and_several_mods() {
        let (_tmp, game) = game();
        let zip = zip_of(&[
            ("Bags v1.2/mods/bags/mod.json", &manifest("bags", "1.2.0")),
            ("Bags v1.2/mods/bags/src/mod.lua", "--"),
            ("Bags v1.2/mods/bags/extra/mod.json", "not a mod of its own"),
            (
                "Bags v1.2/mods/chests/mod.json",
                &manifest("chests", "0.1.0"),
            ),
            ("Bags v1.2/README.txt", "hi"),
        ]);
        let r = install_zip(&game, zip, false).unwrap();
        assert_eq!(r.installed, ["bags", "chests"]);
        let mods = game.list().unwrap();
        assert_eq!(mods.len(), 2);
        assert!(mods.iter().all(|m| m.enabled && m.problem.is_none()));
        assert!(game.enabled_dir().join("bags/extra/mod.json").is_file());
    }

    #[test]
    fn installs_into_a_folder_named_after_the_id() {
        let (_tmp, game) = game();
        let zip = zip_of(&[(
            "Better-Bags-12-1-0/mod.json",
            &manifest("better_bags", "1.0.0"),
        )]);
        install_zip(&game, zip, false).unwrap();
        assert!(game.enabled_dir().join("better_bags/mod.json").is_file());
    }

    #[test]
    fn refuses_a_conflict_and_then_replaces() {
        let (_tmp, game) = game();
        install_zip(
            &game,
            zip_of(&[("mod.json", &manifest("bags", "1.0.0"))]),
            false,
        )
        .unwrap();
        game.set_enabled("bags", false).unwrap();

        let v2 = || zip_of(&[("mod.json", &manifest("bags", "2.0.0"))]);
        match install_zip(&game, v2(), false) {
            Err(InstallError::Conflicts { ids, .. }) => assert_eq!(ids, ["bags"]),
            r => panic!("{r:?}"),
        }
        assert_eq!(game.list().unwrap()[0].version.as_deref(), Some("1.0.0"));

        let r = install_zip(&game, v2(), true).unwrap();
        assert_eq!(r.replaced, ["bags"]);
        let mods = game.list().unwrap();
        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].version.as_deref(), Some("2.0.0"));
        // It stays disabled, as the old one was.
        assert!(!mods[0].enabled);
        let backups: Vec<_> = fs::read_dir(game.backup_dir())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(backups.len(), 1);
        assert!(
            fs::read_to_string(backups[0].join("mod.json"))
                .unwrap()
                .contains("1.0.0")
        );
    }

    #[test]
    fn finds_a_conflict_in_a_folder_named_after_the_id_in_another_case() {
        let (_tmp, game) = game();
        // No mod.json, so only its name says which mod it is.
        fs::create_dir_all(game.enabled_dir().join("Bags")).unwrap();

        let zip = || zip_of(&[("mod.json", &manifest("bags", "2.0.0"))]);
        match install_zip(&game, zip(), false) {
            Err(InstallError::Conflicts { ids, .. }) => assert_eq!(ids, ["bags"]),
            r => panic!("{r:?}"),
        }
        let r = install_zip(&game, zip(), true).unwrap();
        assert_eq!(r.replaced, ["bags"]);
        assert!(!game.enabled_dir().join("Bags").exists());
    }

    #[test]
    fn finds_a_conflict_in_a_folder_not_named_after_the_id() {
        let (_tmp, game) = game();
        let old = game.enabled_dir().join("Better-Bags-12-1-0");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("mod.json"), manifest("better_bags", "1.0.0")).unwrap();

        let v2 = || zip_of(&[("mod.json", &manifest("better_bags", "2.0.0"))]);
        match install_zip(&game, v2(), false) {
            Err(InstallError::Conflicts { ids, .. }) => assert_eq!(ids, ["better_bags"]),
            r => panic!("{r:?}"),
        }
        let r = install_zip(&game, v2(), true).unwrap();
        assert_eq!(r.replaced, ["better_bags"]);
        let mods = game.list().unwrap();
        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].folder, "better_bags");
        assert_eq!(mods[0].version.as_deref(), Some("2.0.0"));
        assert!(mods[0].enabled);
    }

    #[test]
    fn backs_up_a_folder_that_is_a_copy_of_two_ids_once() {
        // The folder is named after one id and its mod.json has the other,
        // in either order of the two ids.
        for (folder, inside) in [("aaa", "zzz"), ("zzz", "aaa")] {
            let (_tmp, game) = game();
            let old = game.enabled_dir().join(folder);
            fs::create_dir_all(&old).unwrap();
            fs::write(old.join("mod.json"), manifest(inside, "1.0.0")).unwrap();

            let zip = || {
                zip_of(&[
                    ("aaa/mod.json", &manifest("aaa", "2.0.0")),
                    ("zzz/mod.json", &manifest("zzz", "2.0.0")),
                ])
            };
            match install_zip(&game, zip(), false) {
                Err(InstallError::Conflicts { ids, .. }) => assert_eq!(ids, ["aaa", "zzz"]),
                r => panic!("{r:?}"),
            }
            let r = install_zip(&game, zip(), true).unwrap();
            assert_eq!(r.installed, ["aaa", "zzz"]);
            assert_eq!(r.replaced, ["aaa", "zzz"]);
            let mods = game.list().unwrap();
            let found: Vec<_> = mods
                .iter()
                .map(|m| (m.folder.as_str(), m.version.as_deref()))
                .collect();
            assert_eq!(found, [("aaa", Some("2.0.0")), ("zzz", Some("2.0.0"))]);
            assert_eq!(fs::read_dir(game.backup_dir()).unwrap().count(), 1);
        }
    }

    #[test]
    fn a_mod_whose_only_copy_another_id_backs_up_stays_disabled() {
        let (_tmp, game) = game();
        // The only copy of bbb is named after aaa, so aaa backs it up.
        let old = game.disabled_dir().join("aaa");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("mod.json"), manifest("bbb", "1.0.0")).unwrap();

        let zip = zip_of(&[
            ("aaa/mod.json", &manifest("aaa", "2.0.0")),
            ("bbb/mod.json", &manifest("bbb", "2.0.0")),
        ]);
        let r = install_zip(&game, zip, true).unwrap();
        assert_eq!(r.replaced, ["aaa", "bbb"]);
        let mods = game.list().unwrap();
        let found: Vec<_> = mods
            .iter()
            .map(|m| (m.folder.as_str(), m.enabled))
            .collect();
        assert_eq!(found, [("aaa", false), ("bbb", false)]);
        assert_eq!(fs::read_dir(game.backup_dir()).unwrap().count(), 1);
    }

    #[test]
    fn puts_the_old_copy_back_when_the_new_one_cant_move_in() {
        let (_tmp, game) = game();
        let old = game.disabled_dir().join("Old-Bags");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("mod.json"), manifest("bags", "1.0.0")).unwrap();
        // A file where the new copy should go makes its move fail.
        fs::write(game.disabled_dir().join("bags"), "in the way").unwrap();

        let e = other(install_zip(
            &game,
            zip_of(&[("mod.json", &manifest("bags", "2.0.0"))]),
            true,
        ));
        assert!(e.contains("was put back"), "{e}");
        assert!(old.join("mod.json").is_file());
        assert_eq!(fs::read_dir(game.backup_dir()).unwrap().count(), 0);
    }

    #[test]
    fn refuses_zips_without_mods() {
        let (_tmp, game) = game();
        let e = invalid(install_zip(&game, zip_of(&[("dbghelp.dll", "MZ")]), false));
        assert!(e.contains("no mod.json"), "{e}");
        assert_eq!(fs::read_dir(game.enabled_dir()).unwrap().count(), 0);
    }

    #[test]
    fn installs_an_asi_mod() {
        let (_tmp, game) = game();
        let zip = zip_of(&[
            ("Example/Scripts/Example.asi", "MZ"),
            ("Example/readme.txt", "hi"),
        ]);
        let r = install_zip(&game, zip, false).unwrap();
        assert_eq!(r.installed, ["Example"]);
        assert_eq!(r.left_out, ["Example/readme.txt"]);
        assert!(game.root.join("Scripts/Example.asi").is_file());
        assert!(!game.staging_dir().exists());
    }

    #[test]
    fn an_eml_zip_leaves_out_asi_files() {
        let (_tmp, game) = game();
        let zip = zip_of(&[
            ("bags/mod.json", &manifest("bags", "1.0.0")),
            ("bags/x.asi", "MZ"),
            ("extra/Extra.asi", "MZ"),
        ]);
        let r = install_zip(&game, zip, false).unwrap();
        assert_eq!(r.installed, ["bags"]);
        assert_eq!(r.left_out, ["extra/Extra.asi"]);
        assert!(!game.root.join("Scripts").exists());
    }

    #[test]
    fn says_a_kiln_mod_isnt_supported() {
        let (_tmp, game) = game();
        let zip = zip_of(&[("kiln/native/Example/Example.dll", "MZ")]);
        let e = invalid(install_zip(&game, zip, false));
        assert!(e.contains("mod for Kiln"), "{e}");
    }

    #[test]
    fn refuses_bad_ids_and_duplicates() {
        let (_tmp, game) = game();
        let e = invalid(install_zip(
            &game,
            zip_of(&[("mod.json", &manifest("../x", "1"))]),
            false,
        ));
        assert!(e.contains("valid mod id"), "{e}");
        let e = invalid(install_zip(
            &game,
            zip_of(&[
                ("a/mod.json", &manifest("x", "1")),
                ("b/mod.json", &manifest("x", "2")),
            ]),
            false,
        ));
        assert!(e.contains("two mods"), "{e}");
        assert!(game.list().unwrap().is_empty());
    }

    #[test]
    fn refuses_paths_outside() {
        let (tmp, game) = game();
        // ZipWriter refuses nothing, so it can write the evil names.
        for name in ["../evil.txt", "/abs/evil.txt", "a/../../evil.txt"] {
            let e = invalid(install_zip(
                &game,
                zip_of(&[(name, "x"), ("mod.json", &manifest("a", "1"))]),
                false,
            ));
            assert!(e.contains("unsafe path"), "{name}: {e}");
        }
        assert!(!tmp.path().join("evil.txt").exists());
        assert!(!game.root.join("mods/evil.txt").exists());
    }

    #[test]
    fn refuses_names_windows_doesnt_allow() {
        let (_tmp, game) = game();
        for name in [
            "a:b.txt",
            "aux.txt",
            "Con",
            "x/nul/y.txt",
            "dot.",
            "space ",
            "q?.txt",
        ] {
            let e = invalid(install_zip(
                &game,
                zip_of(&[(name, "x"), ("mod.json", &manifest("a", "1"))]),
                false,
            ));
            assert!(e.contains("Windows doesn't allow"), "{name}: {e}");
        }
        // Only the part before the first dot counts.
        install_zip(
            &game,
            zip_of(&[("auxiliary.txt", "x"), ("mod.json", &manifest("a", "1"))]),
            false,
        )
        .unwrap();
    }

    #[test]
    fn refuses_a_file_and_a_folder_at_one_path() {
        let (_tmp, game) = game();
        for names in [["a", "a/b"], ["a/b", "a"], ["A/b", "a"]] {
            let m = manifest("a", "1");
            let mut files: Vec<_> = names.iter().map(|n| (*n, "x")).collect();
            files.push(("mod.json", &m));
            let e = invalid(install_zip(&game, zip_of(&files), false));
            assert!(e.contains("a file and a folder"), "{names:?}: {e}");
        }
    }

    #[test]
    fn refuses_garbage() {
        let (_tmp, game) = game();
        let e = invalid(install_zip(
            &game,
            Cursor::new(b"not a zip".to_vec()),
            false,
        ));
        assert!(e.contains("valid zip"), "{e}");
    }
}
