//! Installing mods from an uploaded zip.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use modremote_core::{InstallResult, valid_mod_id};

use crate::mods::{Game, Manifest};

/// The most a zip may hold once extracted. The biggest Enshrouded mods are
/// a few megabytes.
pub const MAX_EXTRACTED_BYTES: u64 = 1 << 30;
const MAX_ENTRIES: usize = 20_000;

#[derive(Debug)]
pub enum InstallError {
    /// Mods with these ids are already installed, and replacing them wasn't
    /// asked for.
    Conflicts(Vec<String>),
    Other(anyhow::Error),
}

impl From<anyhow::Error> for InstallError {
    fn from(e: anyhow::Error) -> Self {
        InstallError::Other(e)
    }
}

/// Installs every mod in the zip: each folder with a `mod.json`, at any
/// depth. A mod that is already installed is refused unless `replace`, in
/// which case its old copy is moved to `mods-backup/` and the new one takes
/// its place, enabled or not as the old one was.
///
/// The zip is extracted into [`Game::staging_dir`], which this empties
/// first, so installs must not run at the same time.
pub fn install_zip(
    game: &Game,
    zip: impl Read + Seek,
    replace: bool,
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
    let result = install_from(game, zip, replace, staging.path());
    drop(staging);
    let _ = fs::remove_dir(&staging_root);
    result
}

fn install_from(
    game: &Game,
    zip: impl Read + Seek,
    replace: bool,
    staging: &Path,
) -> Result<InstallResult, InstallError> {
    extract(zip, staging)?;

    let found = find_mods(staging)?;
    if found.is_empty() {
        return Err(anyhow::anyhow!(
            "the zip has no mod.json in it, so it isn't an EML mod (Shroudtopia mods and EML itself can't be installed here)"
        )
        .into());
    }
    let mut mods = Vec::new();
    let mut ids = HashSet::new();
    for dir in found {
        let manifest = Manifest::read(&dir)?;
        if !valid_mod_id(&manifest.id) {
            return Err(
                anyhow::anyhow!("{:?} in the zip isn't a valid mod id", manifest.id).into(),
            );
        }
        if !ids.insert(manifest.id.clone()) {
            return Err(
                anyhow::anyhow!("the zip has two mods with the id {:?}", manifest.id).into(),
            );
        }
        mods.push((manifest.id, dir));
    }

    let existing: Vec<_> = mods
        .iter()
        .filter_map(|(id, _)| {
            game.locate(id)
                .ok()
                .map(|(path, enabled)| (id.clone(), path, enabled))
        })
        .collect();
    if !existing.is_empty() && !replace {
        return Err(InstallError::Conflicts(
            existing.into_iter().map(|(id, ..)| id).collect(),
        ));
    }

    let mut result = InstallResult {
        installed: Vec::new(),
        replaced: Vec::new(),
    };
    for (id, dir) in mods {
        let old = existing.iter().find(|(old_id, ..)| *old_id == id);
        let target_dir = match old {
            Some((_, _, false)) => game.disabled_dir(),
            _ => game.enabled_dir(),
        };
        if let Some((_, old_path, _)) = old {
            back_up(game, &id, old_path)?;
            result.replaced.push(id.clone());
        }
        let target = target_dir.join(&id);
        fs::create_dir_all(&target_dir)
            .with_context(|| format!("creating {}", target_dir.display()))?;
        fs::rename(&dir, &target)
            .with_context(|| format!("moving the new mod to {}", target.display()))?;
        result.installed.push(id);
    }
    Ok(result)
}

fn back_up(game: &Game, id: &str, path: &Path) -> Result<()> {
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
    fs::rename(path, &to).with_context(|| format!("moving the old copy to {}", to.display()))
}

/// Extracts `zip` into `dest`, refusing entries that would land outside it,
/// symlinks, and archives that are too big.
fn extract(zip: impl Read + Seek, dest: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(zip).context("the upload isn't a valid zip file")?;
    if archive.len() > MAX_ENTRIES {
        bail!("the zip has more than {MAX_ENTRIES} files");
    }
    let mut total = 0u64;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).context("reading the zip")?;
        let Some(rel) = entry.enclosed_name() else {
            bail!("the zip has an unsafe path {:?}", entry.name());
        };
        if entry.is_symlink() {
            bail!("the zip has a symlink {:?}", entry.name());
        }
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
        let written = io::copy(&mut (&mut entry).take(budget + 1), &mut out)
            .with_context(|| format!("extracting {}", entry.name()))?;
        if written > budget {
            bail!("the zip holds more than {} MiB", MAX_EXTRACTED_BYTES >> 20);
        }
        total += written;
    }
    Ok(())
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
            r => panic!("expected an error, got {r:?}"),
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
            Err(InstallError::Conflicts(ids)) => assert_eq!(ids, ["bags"]),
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
    fn refuses_zips_without_mods() {
        let (_tmp, game) = game();
        let e = other(install_zip(&game, zip_of(&[("dbghelp.dll", "MZ")]), false));
        assert!(e.contains("no mod.json"), "{e}");
        assert_eq!(fs::read_dir(game.enabled_dir()).unwrap().count(), 0);
    }

    #[test]
    fn refuses_bad_ids_and_duplicates() {
        let (_tmp, game) = game();
        let e = other(install_zip(
            &game,
            zip_of(&[("mod.json", &manifest("../x", "1"))]),
            false,
        ));
        assert!(e.contains("valid mod id"), "{e}");
        let e = other(install_zip(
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
            let e = other(install_zip(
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
    fn refuses_garbage() {
        let (_tmp, game) = game();
        let e = other(install_zip(
            &game,
            Cursor::new(b"not a zip".to_vec()),
            false,
        ));
        assert!(e.contains("valid zip"), "{e}");
    }
}
