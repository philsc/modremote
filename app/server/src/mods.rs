//! The mods in a game folder, and turning them on and off.
//!
//! EML loads every folder in `<game>/mods/`. It has no list of enabled mods,
//! so a disabled mod's folder is moved to `<game>/mods-disabled/`, which
//! EML doesn't read.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use modremote_core::{ModInfo, ModKind};
use serde::Deserialize;

/// The fields of a `mod.json` that the page shows. EML requires more, but
/// they don't matter here.
#[derive(Debug, Deserialize)]
pub struct Manifest {
    pub id: String,
    pub name: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub authors: Vec<String>,
}

impl Manifest {
    pub fn read(dir: &Path) -> Result<Manifest> {
        let path = dir.join("mod.json");
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }
}

/// The Enshrouded installation whose mods are managed.
#[derive(Clone, Debug)]
pub struct Game {
    pub root: PathBuf,
}

impl Game {
    pub fn new(root: impl Into<PathBuf>) -> Game {
        Game { root: root.into() }
    }

    pub fn enabled_dir(&self) -> PathBuf {
        self.root.join("mods")
    }

    pub fn disabled_dir(&self) -> PathBuf {
        self.root.join("mods-disabled")
    }

    pub fn backup_dir(&self) -> PathBuf {
        self.root.join("mods-backup")
    }

    /// Where uploads are extracted before they are moved into place, and
    /// deleted mods are moved before they are deleted: on the same
    /// filesystem as the mods, but not in a folder EML reads.
    pub fn staging_dir(&self) -> PathBuf {
        self.root.join(".modremote-staging")
    }

    /// Every mod, enabled ones first, each group sorted by name.
    pub fn list(&self) -> Result<Vec<ModInfo>> {
        let mut mods = Vec::new();
        for (dir, enabled) in [(self.enabled_dir(), true), (self.disabled_dir(), false)] {
            let mut group = Vec::new();
            for folder in subdirs(&dir)? {
                group.push(mod_info(&dir.join(&folder), folder, enabled));
            }
            group.sort_by_key(|m: &ModInfo| (m.name.to_lowercase(), m.folder.clone()));
            mods.extend(group);
        }
        Ok(mods)
    }

    /// Where the mod in `folder` is and whether it's enabled.
    pub fn locate(&self, folder: &str) -> Result<(PathBuf, bool)> {
        check_folder_name(folder)?;
        let enabled = self.enabled_dir().join(folder);
        if enabled.is_dir() {
            return Ok((enabled, true));
        }
        let disabled = self.disabled_dir().join(folder);
        if disabled.is_dir() {
            return Ok((disabled, false));
        }
        bail!("there is no mod {folder:?}")
    }

    /// Every installed copy of the mod `id`, enabled ones first: the
    /// folders whose `mod.json` has that id, whatever they are named, and
    /// the folder named after it (in any case, as on Windows), whatever its
    /// `mod.json` says.
    pub fn copies_of(&self, id: &str) -> Result<Vec<(PathBuf, bool)>> {
        let mut copies = Vec::new();
        for (dir, enabled) in [(self.enabled_dir(), true), (self.disabled_dir(), false)] {
            for folder in subdirs(&dir)? {
                let path = dir.join(&folder);
                if folder.eq_ignore_ascii_case(id)
                    || Manifest::read(&path).is_ok_and(|m| m.id == id)
                {
                    copies.push((path, enabled));
                }
            }
        }
        Ok(copies)
    }

    /// Moves the mod into or out of `mods/`. Nothing happens if it's
    /// already where it should be.
    pub fn set_enabled(&self, folder: &str, enable: bool) -> Result<()> {
        let (from, enabled) = self.locate(folder)?;
        if enabled == enable {
            return Ok(());
        }
        let to_dir = if enable {
            self.enabled_dir()
        } else {
            self.disabled_dir()
        };
        fs::create_dir_all(&to_dir).with_context(|| format!("creating {}", to_dir.display()))?;
        let to = to_dir.join(folder);
        if to.exists() {
            bail!("{} already exists", to.display());
        }
        rename(&from, &to).with_context(|| format!("moving {} to {}", from.display(), to.display()))
    }

    /// Deletes the mod. It's first moved out of the mods folders, so that a
    /// delete that stops partway, e.g. on a file Defender has open, can't
    /// leave half a mod for EML to load. What can't be deleted stays in
    /// [`Game::staging_dir`], which the next install empties.
    pub fn delete(&self, folder: &str) -> Result<()> {
        let (path, _) = self.locate(folder)?;
        let staging_root = self.staging_dir();
        fs::create_dir_all(&staging_root)
            .with_context(|| format!("creating {}", staging_root.display()))?;
        let trash = tempfile::Builder::new()
            .prefix("delete-")
            .tempdir_in(&staging_root)
            .context("creating a folder to delete from")?;
        let moved = rename(&path, &trash.path().join(folder))
            .with_context(|| format!("moving {} out of the way", path.display()));
        if let Err(e) = trash.close() {
            crate::log::info(format!("deleting {folder}: {e:#}"));
        }
        let _ = fs::remove_dir(&staging_root);
        moved
    }
}

/// Renames `from` to `to`. On Windows, a folder whose files were just
/// written often can't be moved for a moment, because Defender or the
/// search indexer still has one of them open. So there, an access denied or
/// sharing violation is tried again for about a second, as rustup and pip
/// do.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    rename_within(from, to, Duration::from_secs(1))
}

/// Like [`rename`], but keeps trying for about `limit`.
pub fn rename_within(from: &Path, to: &Path, limit: Duration) -> io::Result<()> {
    // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION.
    const BUSY: [i32; 3] = [5, 32, 33];
    let start = Instant::now();
    loop {
        match fs::rename(from, to) {
            Err(e)
                if cfg!(windows)
                    && start.elapsed() < limit
                    && BUSY.contains(&e.raw_os_error().unwrap_or(0)) =>
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

/// The names of the folders in `dir`, or none if it doesn't exist. Hidden
/// ones are left out.
pub(crate) fn subdirs(dir: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
        if !entry.path().is_dir() {
            continue;
        }
        // Names that aren't Unicode can't round-trip through the API.
        if let Some(name) = entry.file_name().to_str()
            && !name.starts_with('.')
        {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

fn mod_info(dir: &Path, folder: String, enabled: bool) -> ModInfo {
    match Manifest::read(dir) {
        Ok(m) => {
            let problem = if crate::greeneye_mods::is_greeneye(dir) {
                Some(
                    "it's a mod for the Greeneye Loader, which doesn't load it from here; upload its zip again to install it in the right place"
                        .to_owned(),
                )
            } else if !modremote_core::valid_mod_id(&m.id) {
                Some(format!("mod.json has an invalid id {:?}", m.id))
            } else if m.id != folder {
                Some(format!(
                    "the folder should be named {:?}, after the id in mod.json",
                    m.id
                ))
            } else {
                None
            };
            ModInfo {
                kind: ModKind::Eml,
                name: m
                    .name
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| folder.clone()),
                folder,
                id: Some(m.id),
                version: m.version,
                description: m.description,
                authors: m.authors,
                enabled,
                problem,
            }
        }
        Err(e) => ModInfo {
            kind: ModKind::Eml,
            name: folder.clone(),
            folder,
            id: None,
            version: None,
            description: None,
            authors: Vec::new(),
            enabled,
            problem: Some(if dir.join("mod.json").exists() {
                format!("{:#}", e)
            } else {
                "there is no mod.json".to_owned()
            }),
        },
    }
}

/// Refuses folder names from requests that could point outside the mods
/// folders.
pub fn check_folder_name(folder: &str) -> Result<()> {
    let bad = folder.is_empty()
        || folder.starts_with('.')
        || folder.contains(['/', '\\', ':', '\0'])
        || folder.trim() != folder;
    if bad {
        return Err(anyhow!("{folder:?} isn't a mod folder name"));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Writes a minimal mod into `dir/<folder>`.
    pub fn write_mod(dir: &Path, folder: &str, id: &str, name: &str) {
        let d = dir.join(folder);
        fs::create_dir_all(d.join("src")).unwrap();
        fs::write(
            d.join("mod.json"),
            format!(
                r#"{{"id":"{id}","name":"{name}","version":"1.0.0","capabilities":["patch"]}}"#
            ),
        )
        .unwrap();
        fs::write(d.join("src/mod.lua"), "-- test\n").unwrap();
    }

    fn game() -> (tempfile::TempDir, Game) {
        let tmp = tempfile::tempdir().unwrap();
        let game = Game::new(tmp.path());
        (tmp, game)
    }

    #[test]
    fn lists_nothing_without_mod_folders() {
        let (_tmp, game) = game();
        assert!(game.list().unwrap().is_empty());
    }

    #[test]
    fn lists_enabled_then_disabled_by_name() {
        let (_tmp, game) = game();
        write_mod(&game.enabled_dir(), "zeta", "zeta", "Zeta");
        write_mod(&game.enabled_dir(), "alpha", "alpha", "alpha");
        write_mod(&game.disabled_dir(), "beta", "beta", "Beta");
        let mods = game.list().unwrap();
        let summary: Vec<_> = mods
            .iter()
            .map(|m| (m.folder.as_str(), m.enabled))
            .collect();
        assert_eq!(summary, [("alpha", true), ("zeta", true), ("beta", false)]);
        assert_eq!(mods[0].version.as_deref(), Some("1.0.0"));
        assert!(mods.iter().all(|m| m.problem.is_none()));
    }

    #[test]
    fn reports_problems() {
        let (_tmp, game) = game();
        fs::create_dir_all(game.enabled_dir().join("empty")).unwrap();
        write_mod(&game.enabled_dir(), "renamed", "real_id", "R");
        fs::create_dir_all(game.enabled_dir().join("broken")).unwrap();
        fs::write(game.enabled_dir().join("broken/mod.json"), "{").unwrap();
        fs::create_dir_all(game.enabled_dir().join(".tmp-install")).unwrap();
        fs::write(game.enabled_dir().join("stray.txt"), "").unwrap();

        let mods = game.list().unwrap();
        let problem = |f: &str| {
            mods.iter()
                .find(|m| m.folder == f)
                .unwrap()
                .problem
                .clone()
                .unwrap()
        };
        assert_eq!(mods.len(), 3);
        assert_eq!(problem("empty"), "there is no mod.json");
        assert!(
            problem("renamed").contains("real_id"),
            "{}",
            problem("renamed")
        );
        assert!(
            problem("broken").contains("parsing"),
            "{}",
            problem("broken")
        );
    }

    #[test]
    fn disables_and_enables() {
        let (_tmp, game) = game();
        write_mod(&game.enabled_dir(), "a", "a", "A");

        game.set_enabled("a", false).unwrap();
        assert!(!game.enabled_dir().join("a").exists());
        assert!(game.disabled_dir().join("a/mod.json").is_file());
        assert!(!game.list().unwrap()[0].enabled);

        // Again is fine.
        game.set_enabled("a", false).unwrap();

        game.set_enabled("a", true).unwrap();
        assert!(game.enabled_dir().join("a/src/mod.lua").is_file());
        assert!(game.list().unwrap()[0].enabled);
    }

    #[test]
    fn deletes() {
        let (_tmp, game) = game();
        write_mod(&game.disabled_dir(), "a", "a", "A");
        game.delete("a").unwrap();
        assert!(game.list().unwrap().is_empty());
        assert!(!game.disabled_dir().join("a").exists());
        assert!(!game.staging_dir().exists());
        assert!(game.delete("a").is_err());
    }

    #[test]
    fn refuses_paths() {
        let (tmp, game) = game();
        fs::create_dir_all(tmp.path().join("outside")).unwrap();
        fs::create_dir_all(game.enabled_dir()).unwrap();
        for bad in ["", ".", "..", "../outside", "a/b", "a\\b", "C:", " a"] {
            assert!(game.delete(bad).is_err(), "{bad:?}");
            assert!(game.set_enabled(bad, false).is_err(), "{bad:?}");
        }
        assert!(tmp.path().join("outside").is_dir());
    }
}
