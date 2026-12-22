//! The files of ASI and Greeneye mods: paths in the game's folder, the
//! records of what uploads installed, and putting things back when an
//! install fails.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::mods::{self, Game};

/// The extensions of settings files, whose changes an update keeps.
pub const SETTINGS: [&str; 8] = ["ini", "cfg", "conf", "json", "toml", "yaml", "yml", "xml"];

/// What an upload installed.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Record {
    pub files: Vec<RecordedFile>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RecordedFile {
    /// The path in the game's folder, with `/` between the parts. An
    /// `.asi` file's is its enabled name.
    pub path: String,
    /// The SHA-256 of the file in the zip, in hex.
    pub sha256: String,
    /// Whether the file was there before the upload and stayed, and no
    /// upload is known to have put it there. So it may be from another mod
    /// that was installed by hand. Only Greeneye mods' records say so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub already_there: bool,
}

/// The folder in the game's folder with the records of what uploads of one
/// kind of mod installed, one `<id>.json` for each mod.
#[derive(Clone, Copy, Debug)]
pub struct Records(pub &'static str);

impl Records {
    /// Every record that can be read, with its mod's id, sorted by id.
    pub fn list(&self, game: &Game) -> Result<Vec<(String, Record)>> {
        let dir = game.root.join(self.0);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
        };
        let mut records = Vec::new();
        for entry in entries {
            let path = entry
                .with_context(|| format!("reading {}", dir.display()))?
                .path();
            let Some(id) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".json"))
            else {
                continue;
            };
            let read = fs::read_to_string(&path)
                .map_err(anyhow::Error::from)
                .and_then(|text| Ok(serde_json::from_str::<Record>(&text)?));
            match read {
                Ok(record) => records.push((id.to_owned(), record)),
                // The mod's own files are still listed, as if installed by
                // hand.
                Err(e) => crate::log::info(format!("ignoring {}: {e:#}", path.display())),
            }
        }
        records.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(records)
    }

    pub fn path(&self, game: &Game, id: &str) -> PathBuf {
        game.root.join(self.0).join(format!("{id}.json"))
    }

    pub fn write(&self, game: &Game, id: &str, record: &Record) -> Result<()> {
        let dir = game.root.join(self.0);
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = self.path(game, id);
        let tmp = dir.join(format!(".{id}.json.tmp"));
        let text = serde_json::to_string_pretty(record).context("writing the record")?;
        fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
    }

    pub fn remove(&self, game: &Game, id: &str) -> Result<()> {
        let path = self.path(game, id);
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("deleting {}", path.display()))
            }
            _ => Ok(()),
        }
    }
}

/// `rel`, a path with `/` between its parts, in `root`.
pub fn path_in(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    p.extend(rel.split('/').filter(|part| !part.is_empty()));
    p
}

/// Finds what is already in a folder, in whatever case it has, as Windows
/// and Wine do. Each folder is read once.
pub struct Existing {
    root: PathBuf,
    /// For each folder, the names in it by their lower case. On Linux, names
    /// can differ only in case.
    names: HashMap<String, HashMap<String, Vec<String>>>,
}

impl Existing {
    pub fn new(root: &Path) -> Existing {
        Existing {
            root: root.to_path_buf(),
            names: HashMap::new(),
        }
    }

    /// `rel`, a path with `/` between its parts, with each part in the case
    /// it has in the folder. Parts that aren't there stay as they are, and
    /// later paths use them too.
    pub fn resolve(&mut self, rel: &str) -> Result<String> {
        let mut found = String::new();
        for part in rel.split('/').filter(|part| !part.is_empty()) {
            if !self.names.contains_key(&found) {
                let names = self.read(&found)?;
                self.names.insert(found.clone(), names);
            }
            let names = self
                .names
                .entry(found.clone())
                .or_default()
                .entry(part.to_ascii_lowercase())
                .or_default();
            if names.is_empty() {
                names.push(part.to_owned());
            }
            let name = names.iter().find(|n| *n == part).unwrap_or(&names[0]);
            found = join(&found, name);
        }
        Ok(found)
    }

    fn read(&self, folder: &str) -> Result<HashMap<String, Vec<String>>> {
        let dir = path_in(&self.root, folder);
        let mut names: HashMap<String, Vec<String>> = HashMap::new();
        if !dir.is_dir() {
            return Ok(names);
        }
        let context = || format!("reading {}", dir.display());
        for entry in fs::read_dir(&dir).with_context(context)? {
            if let Ok(name) = entry.with_context(context)?.file_name().into_string() {
                names
                    .entry(name.to_ascii_lowercase())
                    .or_default()
                    .push(name);
            }
        }
        names.values_mut().for_each(|n| n.sort());
        Ok(names)
    }
}

pub fn file_name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// The folder `rel` is in, `""` for the game's own.
pub fn folder_of(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(folder, _)| folder)
}

pub fn is_settings(rel: &str) -> bool {
    let name = file_name(rel).to_ascii_lowercase();
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| SETTINGS.contains(&ext))
}

pub fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

/// The names of the files in `dir`.
pub fn files_in(dir: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
        if entry.path().is_file()
            && let Some(name) = entry.file_name().to_str()
        {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// Whether a file or folder is one that macOS adds to zips: the
/// `__MACOSX` folder, which has a `._` file with metadata for each real
/// file, named like it, or Finder's `.DS_Store`.
pub fn is_mac_metadata(name: &str) -> bool {
    name == "__MACOSX" || name == ".DS_Store" || name.starts_with("._")
}

/// Every file under `dir`, as the names of the folders it's in and its own,
/// sorted, without macOS's metadata.
pub fn walk(dir: &Path) -> Result<Vec<Vec<String>>> {
    let mut files = Vec::new();
    let mut queue = vec![(dir.to_path_buf(), Vec::new())];
    while let Some((d, parts)) = queue.pop() {
        for entry in fs::read_dir(&d).with_context(|| format!("reading {}", d.display()))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_mac_metadata(&name) {
                continue;
            }
            let mut p: Vec<String> = parts.clone();
            p.push(name);
            if entry.file_type()?.is_dir() {
                queue.push((entry.path(), p));
            } else {
                files.push(p);
            }
        }
    }
    files.sort();
    Ok(files)
}

pub fn sha256_hex(path: &Path) -> Result<String> {
    Ok(crate::eml::hex(&crate::eml::sha256_of(path)?))
}

/// What a failed install puts back.
pub struct Undo {
    /// Where the records are.
    store: Records,
    /// Old files, and where they were moved.
    pub moved: Vec<(PathBuf, PathBuf)>,
    /// Old records that were removed.
    pub records: Vec<(String, Record)>,
    /// New files that were put in place.
    pub placed: Vec<PathBuf>,
}

impl Undo {
    pub fn new(store: Records) -> Undo {
        Undo {
            store,
            moved: Vec::new(),
            records: Vec::new(),
            placed: Vec::new(),
        }
    }

    /// Puts everything back that can be, and says in `e` what couldn't.
    pub fn run(self, game: &Game, e: anyhow::Error) -> anyhow::Error {
        let mut stuck = Vec::new();
        for path in self.placed.iter().rev() {
            if fs::remove_file(path).is_err() {
                stuck.push(format!("the new {} is still there", path.display()));
            }
        }
        for (from, to) in self.moved.iter().rev() {
            if mods::rename(to, from).is_err() {
                stuck.push(format!("the old {} is in {}", from.display(), to.display()));
            }
        }
        for (id, record) in &self.records {
            if self.store.write(game, id, record).is_err() {
                stuck.push(format!("Mod Remote lost track of {id}'s files"));
            }
        }
        if stuck.is_empty() {
            e.context("nothing was installed")
        } else {
            e.context(format!(
                "the install was undone as far as it could be: {}",
                stuck.join("; ")
            ))
        }
    }
}

pub fn create_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    Ok(())
}

/// A new folder in `mods-backup/` for the old copy of the mod `id`, named
/// `<kind>-<id>-<time>`.
pub fn backup_dir(game: &Game, kind: &str, id: &str) -> Result<PathBuf> {
    let backups = game.backup_dir();
    fs::create_dir_all(&backups).with_context(|| format!("creating {}", backups.display()))?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut dir = backups.join(format!("{kind}-{id}-{secs}"));
    let mut n = 1;
    while dir.exists() {
        dir = backups.join(format!("{kind}-{id}-{secs}-{n}"));
        n += 1;
    }
    fs::create_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}
