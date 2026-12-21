//! ASI mods: `.asi` files, DLLs that the Ultimate ASI Loader loads, with
//! any files of theirs, e.g. settings.
//!
//! The loader loads every `*.asi` in the game's folder, its `scripts` and
//! `plugins` folders, and their direct subfolders. A mod is turned off by
//! renaming its `.asi` files to `.asi.disabled`, which the loader skips, so
//! that its other files, e.g. its settings, stay where it expects them.
//!
//! The loader also compiles and runs every `*.cxx` in those folders. Uploads
//! leave these out, since they would still run with the mod turned off.
//!
//! An ASI mod has no manifest. It is known by its `.asi` file's name: two
//! `.asi` files of the same name are the same mod. What an upload installed
//! is recorded in `<game>/.modremote-asi/<id>.json`, with each file's
//! SHA-256, so that deleting the mod removes its files and updating it can
//! tell which settings were changed. A mod installed by hand has no record;
//! only its `.asi` files are known to be its.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use modremote_core::{InstallResult, ModInfo, ModKind};
use serde::{Deserialize, Serialize};

use crate::install::InstallError;
use crate::mods::{self, Game};

/// Where the records of the ASI mods uploads installed are, in the game's
/// folder. Hidden, so it isn't listed as an EML mod or a plugin folder.
const RECORDS: &str = ".modremote-asi";
/// The folders the loader loads `.asi` files from, besides the game's own
/// folder, in lower case. Windows doesn't mind the case.
const PLUGIN_FOLDERS: [&str; 2] = ["scripts", "plugins"];
/// Where an ASI mod goes whose zip has no `scripts` or `plugins` folder.
const DEFAULT_FOLDER: &str = "Scripts";
const ASI: &str = ".asi";
const OFF: &str = ".disabled";
/// The extension of C++ source files that the loader compiles and runs.
const SNIPPET: &str = ".cxx";
/// The loader's own settings, which a mod's zip may come with. They would
/// change how the loader loads every mod. See [`is_loader_settings`].
const LOADER_SETTINGS: [&str; 2] = ["global.ini", "dinput8.ini"];
/// The folder some zips have with data for mod managers' installers. No mod
/// reads it.
const INSTALLER_DATA: &str = "fomod";
/// The extensions of settings files, whose changes an update keeps.
const SETTINGS: [&str; 8] = ["ini", "cfg", "conf", "json", "toml", "yaml", "yml", "xml"];

/// What an upload installed.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Record {
    files: Vec<RecordedFile>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RecordedFile {
    /// The path in the game's folder, with `/` between the parts. An
    /// `.asi` file's is its enabled name.
    path: String,
    /// The SHA-256 of the file in the zip, in hex.
    sha256: String,
}

/// An installed ASI mod.
#[derive(Clone, Debug)]
pub struct AsiMod {
    /// The `.asi` file's name without the extension, in lower case.
    pub id: String,
    /// The `.asi` file's name without the extension.
    pub name: String,
    /// The `.asi` files there are, by their enabled paths in the game's
    /// folder, and whether each is enabled.
    plugins: Vec<(String, bool)>,
    /// Those of `plugins` that are there both enabled and disabled. They
    /// count as enabled, since the loader loads them.
    doubled: Vec<String>,
    record: Option<Record>,
}

impl AsiMod {
    pub fn enabled(&self) -> bool {
        self.plugins.iter().any(|(_, on)| *on)
    }

    /// Its files, by their paths in the game's folder: those its record
    /// lists, and its `.asi` files.
    fn files(&self) -> Vec<String> {
        let mut files: Vec<String> = self.plugins.iter().map(|(p, _)| p.clone()).collect();
        for f in self.record.iter().flat_map(|r| &r.files) {
            if !files.iter().any(|p| p.eq_ignore_ascii_case(&f.path)) {
                files.push(f.path.clone());
            }
        }
        files
    }

    /// The first `.asi` file its record lists that is there neither enabled
    /// nor disabled.
    fn missing_plugin(&self) -> Option<&str> {
        let is_there = |rel: &str| {
            self.plugins
                .iter()
                .any(|(p, _)| p.eq_ignore_ascii_case(rel))
        };
        self.record
            .iter()
            .flat_map(|r| &r.files)
            .map(|f| f.path.as_str())
            .find(|rel| is_plugin(rel) && !is_there(rel))
    }

    pub fn info(&self) -> ModInfo {
        let shown = |rel: &str| rel.replace('/', std::path::MAIN_SEPARATOR_STR);
        let problem = if self.plugins.is_empty() {
            Some("its .asi file is missing".to_owned())
        } else if let Some(rel) = self.doubled.first() {
            let rel = shown(rel);
            Some(format!(
                "both {rel} and {rel}{OFF} are there, so it can't be turned off; delete one of the two files"
            ))
        } else if let Some(rel) = self.missing_plugin() {
            Some(format!("{} is missing; upload the mod again", shown(rel)))
        } else if self.plugins.iter().any(|(_, on)| !on) && self.enabled() {
            Some("only some of its .asi files are on; turn it off and on again".to_owned())
        } else if let Some((rel, _)) = self.plugins.iter().find(|(p, _)| is_too_deep(p)) {
            Some(format!(
                "{} is too deep in the folders for the ASI loader to find",
                shown(rel)
            ))
        } else {
            None
        };
        let description = (!self.plugins.is_empty()).then(|| {
            let paths: Vec<_> = self.plugins.iter().map(|(p, _)| shown(p)).collect();
            paths.join(", ")
        });
        ModInfo {
            kind: ModKind::Asi,
            folder: self.id.clone(),
            id: None,
            name: self.name.clone(),
            version: None,
            description,
            authors: Vec::new(),
            enabled: self.enabled(),
            problem,
        }
    }
}

/// `rel`, a path with `/` between its parts, in `root`.
fn path_in(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    p.extend(rel.split('/').filter(|part| !part.is_empty()));
    p
}

/// Where a disabled `.asi` file is.
fn off(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(OFF);
    PathBuf::from(s)
}

fn file_name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// The folder `rel` is in, `""` for the game's own.
fn folder_of(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// Whether the `.asi` file `rel` is below the direct subfolders of
/// `scripts` and `plugins`, where the loader doesn't look.
fn is_too_deep(rel: &str) -> bool {
    rel.matches('/').count() > 2
}

fn is_plugin(rel: &str) -> bool {
    let name = file_name(rel);
    name.len() > ASI.len() && name.to_ascii_lowercase().ends_with(ASI)
}

/// The name of an `.asi` file without the extension.
fn stem(rel: &str) -> &str {
    let name = file_name(rel);
    &name[..name.len() - ASI.len()]
}

/// Whether `rel`, a path in the game's folder, is the loader's own settings
/// file. The loader reads them only from the game's folder and directly in
/// `scripts` and `plugins`: further down, a file of that name is a mod's.
fn is_loader_settings(rel: &str) -> bool {
    !folder_of(rel).contains('/')
        && LOADER_SETTINGS.contains(&file_name(rel).to_ascii_lowercase().as_str())
}

/// Whether the loader would compile and run `rel` in a plugin folder.
fn is_snippet(rel: &str) -> bool {
    rel.to_ascii_lowercase().ends_with(SNIPPET)
}

fn is_settings(rel: &str) -> bool {
    let name = file_name(rel).to_ascii_lowercase();
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| SETTINGS.contains(&ext))
}

/// Whether the file `rel`, without its extension, is named like one of
/// `stems`, `.asi` files' names without the extension, in lower case.
fn is_named_after(rel: &str, stems: &HashSet<String>) -> bool {
    file_name(rel)
        .rsplit_once('.')
        .is_some_and(|(name, _)| stems.contains(&name.to_lowercase()))
}

/// Whether `rel` is a settings file named after one of the `.asi` files
/// whose names without the extension, in lower case, are `stems`.
fn is_settings_of(rel: &str, stems: &HashSet<String>) -> bool {
    is_settings(rel) && is_named_after(rel, stems)
}

/// The enabled name of an `.asi` or `.asi.disabled` file, and whether it's
/// enabled.
fn plugin_file(name: &str) -> Option<(&str, bool)> {
    if is_plugin(name) {
        return Some((name, true));
    }
    let lower = name.to_ascii_lowercase();
    let on = lower.strip_suffix(OFF)?;
    is_plugin(on).then(|| (&name[..on.len()], false))
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

/// The folders the loader loads `.asi` files from that exist, as paths in
/// the game's folder: the game's own folder (`""`), `scripts` and
/// `plugins`, and their direct subfolders.
fn plugin_folders(game: &Game) -> Result<Vec<String>> {
    let mut folders = vec![String::new()];
    for top in mods::subdirs(&game.root)? {
        if !PLUGIN_FOLDERS.contains(&top.to_ascii_lowercase().as_str()) {
            continue;
        }
        for sub in mods::subdirs(&game.root.join(&top))? {
            folders.push(join(&top, &sub));
        }
        folders.push(top);
    }
    Ok(folders)
}

/// The names of the files in `dir`.
fn files_in(dir: &Path) -> Result<Vec<String>> {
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

fn records(game: &Game) -> Result<Vec<(String, Record)>> {
    let dir = game.root.join(RECORDS);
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
            // The mod's .asi files are still listed, as if installed by
            // hand.
            Err(e) => crate::log::info(format!("ignoring {}: {e:#}", path.display())),
        }
    }
    records.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(records)
}

fn record_path(game: &Game, id: &str) -> PathBuf {
    game.root.join(RECORDS).join(format!("{id}.json"))
}

fn write_record(game: &Game, id: &str, record: &Record) -> Result<()> {
    let dir = game.root.join(RECORDS);
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = record_path(game, id);
    let tmp = dir.join(format!(".{id}.json.tmp"));
    let text = serde_json::to_string_pretty(record).context("writing the record")?;
    fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
}

fn remove_record(game: &Game, id: &str) -> Result<()> {
    let path = record_path(game, id);
    match fs::remove_file(&path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("deleting {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Every ASI mod: those uploads installed, and every other `.asi` file
/// where the loader looks, sorted by id.
pub fn list(game: &Game) -> Result<Vec<AsiMod>> {
    let mut found: BTreeMap<String, AsiMod> = BTreeMap::new();
    // Which mod recorded each `.asi` file, by its path in lower case. A mod
    // can have more than the one it's named after.
    let mut owners: HashMap<String, String> = HashMap::new();
    for (id, record) in records(game)? {
        let mut plugins = Vec::new();
        // The `.asi` file the mod is named after isn't always the first one.
        let mut name = None;
        for f in record.files.iter().filter(|f| is_plugin(&f.path)) {
            if name.is_none() || stem(&f.path).to_lowercase() == id {
                name = Some(stem(&f.path).to_owned());
            }
            owners.insert(f.path.to_ascii_lowercase(), id.clone());
            let path = path_in(&game.root, &f.path);
            if path.is_file() {
                plugins.push((f.path.clone(), true));
            } else if off(&path).is_file() {
                plugins.push((f.path.clone(), false));
            }
        }
        let name = name.unwrap_or_else(|| id.clone());
        found.insert(
            id.clone(),
            AsiMod {
                id,
                name,
                plugins,
                doubled: Vec::new(),
                record: Some(record),
            },
        );
    }
    for folder in plugin_folders(game)? {
        for file in files_in(&path_in(&game.root, &folder))? {
            let Some((on_name, enabled)) = plugin_file(&file) else {
                continue;
            };
            let rel = join(&folder, on_name);
            let id = owners
                .get(&rel.to_ascii_lowercase())
                .cloned()
                .unwrap_or_else(|| stem(&rel).to_lowercase());
            let m = found.entry(id.clone()).or_insert_with(|| AsiMod {
                id,
                name: stem(&rel).to_owned(),
                plugins: Vec::new(),
                doubled: Vec::new(),
                record: None,
            });
            match m
                .plugins
                .iter_mut()
                .find(|(p, _)| p.eq_ignore_ascii_case(&rel))
            {
                Some((_, on)) if *on != enabled => {
                    *on = true;
                    m.doubled.push(rel);
                }
                Some(_) => {}
                None => m.plugins.push((rel, enabled)),
            }
        }
    }
    Ok(found.into_values().collect())
}

/// The ASI mod `id`.
pub fn find(game: &Game, id: &str) -> Result<AsiMod> {
    list(game)?
        .into_iter()
        .find(|m| m.id == id)
        .ok_or_else(|| anyhow!("there is no ASI mod {id:?}"))
}

/// Renames the mod's `.asi` files to `.asi.disabled`, or back: all of them,
/// or none if one can't be.
pub fn set_enabled(game: &Game, id: &str, enable: bool) -> Result<()> {
    let m = find(game, id)?;
    let mut renames = Vec::new();
    for (rel, on) in &m.plugins {
        if *on == enable {
            continue;
        }
        let path = path_in(&game.root, rel);
        let (from, to) = if enable {
            (off(&path), path)
        } else {
            (path.clone(), off(&path))
        };
        if to.exists() {
            bail!("{} already exists", to.display());
        }
        renames.push((from, to));
    }
    rename_all(&renames)
}

/// Renames each file. If one can't be, e.g. because it's in use on Windows,
/// those before it get their old names back.
fn rename_all(renames: &[(PathBuf, PathBuf)]) -> Result<()> {
    for (i, (from, to)) in renames.iter().enumerate() {
        let Err(e) = mods::rename(from, to) else {
            continue;
        };
        let mut e = anyhow::Error::from(e).context(format!(
            "renaming {} to {}",
            from.display(),
            to.display()
        ));
        for (from, to) in renames[..i].iter().rev() {
            if mods::rename(to, from).is_err() {
                e = e.context(format!("{} is now {}", from.display(), to.display()));
            }
        }
        return Err(e);
    }
    Ok(())
}

/// Deletes the mod's files, and the folders of its own they were in, if
/// they are left empty.
pub fn delete(game: &Game, id: &str) -> Result<()> {
    let m = find(game, id)?;
    for rel in m.files() {
        let path = path_in(&game.root, &rel);
        let mut paths = vec![path.clone()];
        if is_plugin(&rel) {
            paths.push(off(&path));
        }
        for p in paths {
            match fs::remove_file(&p) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    return Err(e).with_context(|| format!("deleting {}", p.display()));
                }
                _ => {}
            }
        }
        // Not `scripts` itself, nor the game's folder.
        let mut parent = rel.rsplit_once('/').map(|(p, _)| p);
        while let Some(p) = parent.filter(|p| p.contains('/')) {
            if fs::remove_dir(path_in(&game.root, p)).is_err() {
                break;
            }
            parent = p.rsplit_once('/').map(|(p, _)| p);
        }
    }
    if m.record.is_some() {
        remove_record(game, id)?;
    }
    Ok(())
}

/// Whether a file or folder is one that macOS adds to zips: the
/// `__MACOSX` folder, which has a `._` file with metadata for each real
/// file, named like it, or Finder's `.DS_Store`.
fn is_mac_metadata(name: &str) -> bool {
    name == "__MACOSX" || name == ".DS_Store" || name.starts_with("._")
}

/// Every file under `dir`, as the names of the folders it's in and its own,
/// sorted, without macOS's metadata.
fn walk(dir: &Path) -> Result<Vec<Vec<String>>> {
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

/// Whether there's an `.asi` file anywhere under `dir`.
pub fn has_plugin(dir: &Path) -> Result<bool> {
    Ok(walk(dir)?.iter().any(|p| is_plugin(&p.join("/"))))
}

/// The `.asi` files under `dir` that aren't in any of the folders `mods`,
/// by their paths in `dir`.
pub fn plugins_outside(dir: &Path, mods: &[PathBuf]) -> Result<Vec<String>> {
    Ok(walk(dir)?
        .into_iter()
        .filter(|parts| {
            !mods
                .iter()
                .any(|m| path_in(dir, &parts.join("/")).starts_with(m))
        })
        .map(|parts| parts.join("/"))
        .filter(|rel| is_plugin(rel))
        .collect())
}

/// Where the files of a zip extracted into a folder go.
struct Layout {
    /// Each file to install, where it is in the folder, and where it goes,
    /// as a path in the game's folder.
    files: Vec<(PathBuf, String)>,
    /// The files that aren't installed, by their paths in the zip.
    left_out: Vec<String>,
}

/// Whether a file is a document, e.g. a README, going by its name. An
/// `.asi` or settings file isn't: a mod's name can start with "License".
/// Nor is any file named after one of the zip's `.asi` files, whose names
/// without the extension, in lower case, are `stems`: the mod may read it.
fn is_document(name: &str, stems: &HashSet<String>) -> bool {
    if is_plugin(name) || is_settings(name) || is_named_after(name, stems) {
        return false;
    }
    let name = name.to_lowercase();
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    ["txt", "md", "pdf", "url", "html", "htm"].contains(&ext)
        || ["readme", "license", "licence", "changelog"]
            .iter()
            .any(|p| name.starts_with(p))
}

/// Whether a file, by its path in the folder the `.asi` files are laid out
/// from, isn't the mod's own but one that many zips have: a document
/// directly in the folder, or data for mod managers' installers. Two mods'
/// would go to the same place, and the second mod would be refused.
fn is_generic(rest: &[String], stems: &HashSet<String>) -> bool {
    match rest {
        [name] => is_document(name, stems),
        [top, .., name] => top.eq_ignore_ascii_case(INSTALLER_DATA) && !is_plugin(name),
        [] => false,
    }
}

/// Whether a file next to a bare `.asi` file in a zip may be the loader.
fn is_dll_or_program(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".dll") || lower.ends_with(".exe")
}

/// Refuses a zip for having both `.asi` files, given by the parts of their
/// paths in it.
fn variants(a: &[String], b: &[String]) -> InstallError {
    InstallError::Invalid(anyhow!(
        "the zip has both {} and {}, which may be different versions of the mod, so nothing was installed; upload a zip with just the one you want",
        a.join("/"),
        b.join("/")
    ))
}

/// Where the files of the zip extracted into `staging` go. The `scripts` and
/// `plugins` folders in it keep their layout, at any depth, e.g. in a folder
/// named after the mod, except for files that many zips have, see
/// [`is_generic`], which are left out here and below. Those in another
/// folder than the ones with the `.asi` files are left out too: they may be
/// e.g. optional presets or source code. Without `.asi` files in them, the
/// `.asi` file nearest the top goes into `Scripts`, with the files and
/// folders next to it, but not DLLs and programs next to it, which may be
/// the loader, or `.asi` files in those folders: they may be alternatives to
/// it, and the loader would load them too. The rest is left out, and so is
/// every `.asi.disabled` file, which would be listed as a mod of its own, and
/// every `.cxx` file, which the loader would run even with the mod turned
/// off. A zip with an `.asi` file next to such a folder is refused: it's made for
/// the game's own folder, where uploads don't put files. So is one whose
/// `scripts` and `plugins` folders with `.asi` files are in different
/// folders: those may be variants of the mod, and the loader would load all
/// of them. The same goes for two `.asi` files of the same name in them. So
/// is one with a bare `.asi` file as near the top as those folders, or
/// nearer, and, without such folders, one whose `.asi` files nearest the top
/// are in different folders: picking one would be a guess.
fn layout(game: &Game, staging: &Path) -> Result<Layout, InstallError> {
    let all = walk(staging)?;
    // Uses a folder that is already there, in whatever case it has.
    let existing: HashMap<String, String> = mods::subdirs(&game.root)?
        .into_iter()
        .map(|n| (n.to_ascii_lowercase(), n))
        .collect();
    let target = |name: &str| {
        existing
            .get(&name.to_ascii_lowercase())
            .cloned()
            .unwrap_or_else(|| name.to_owned())
    };
    let is_root = |part: &String| PLUGIN_FOLDERS.contains(&part.to_ascii_lowercase().as_str());
    let in_roots: Vec<(&Vec<String>, usize)> = all
        .iter()
        .filter_map(|parts| {
            let folders = &parts[..parts.len() - 1];
            folders.iter().position(is_root).map(|i| (parts, i))
        })
        .collect();
    // Never installed, wherever the zip has them.
    let is_barred = |rel: &str| is_loader_settings(rel) || is_snippet(rel);
    for parts in &all {
        let (name, base) = parts.split_last().expect("a file has a name");
        if !is_plugin(name) || base.iter().any(is_root) {
            continue;
        }
        if let Some((beside, i)) = in_roots
            .iter()
            .find(|(p, i)| p[..*i] == *base && !is_barred(&p[*i..].join("/")))
        {
            return Err(InstallError::Invalid(anyhow!(
                "the zip has {name} next to a {} folder, so it's made to be extracted into the game's folder, which Mod Remote doesn't do; nothing was installed",
                beside[*i]
            )));
        }
    }
    let mut parents = in_roots
        .iter()
        .filter(|(parts, _)| is_plugin(&parts.join("/")))
        .map(|(parts, i)| (parts[..*i].join("/"), &parts[*i]));
    if let Some((first, first_root)) = parents.next()
        && let Some((other, other_root)) = parents.find(|(p, _)| !p.eq_ignore_ascii_case(&first))
    {
        return Err(InstallError::Invalid(anyhow!(
            "the zip has .asi files in both {} and {}, which may be different versions of the mod, so nothing was installed; upload a zip with just the one you want",
            join(&first, first_root),
            join(&other, other_root)
        )));
    }
    let stems: HashSet<String> = all
        .iter()
        .filter_map(|parts| parts.last())
        .filter(|name| is_plugin(name))
        .map(|name| stem(name).to_lowercase())
        .collect();
    let mut placed: Vec<(&Vec<String>, String)> = Vec::new();
    // The folder that every `Scripts` and `plugins` folder with an `.asi`
    // file is in.
    let first_in_root = in_roots
        .iter()
        .find(|(parts, _)| is_plugin(&parts.join("/")))
        .copied();
    if let Some((first, depth)) = first_in_root {
        // One further down, e.g. in `optional` next to `Scripts`, is just
        // left out.
        if let Some(bare) = all.iter().find(|p| {
            is_plugin(&p.join("/")) && p.len() - 1 <= depth && !p[..p.len() - 1].iter().any(is_root)
        }) {
            return Err(variants(bare, first));
        }
        let mods_parent = first[..depth].join("/");
        for (parts, i) in in_roots {
            let rest = &parts[i + 1..];
            if !parts[..i].join("/").eq_ignore_ascii_case(&mods_parent) || is_generic(rest, &stems)
            {
                continue;
            }
            placed.push((parts, join(&target(&parts[i]), &rest.join("/"))));
        }
    } else {
        let Some(top) = all
            .iter()
            .filter(|p| is_plugin(&p.join("/")))
            .min_by_key(|p| (p.len(), p.join("/").to_ascii_lowercase()))
        else {
            return Err(InstallError::Invalid(anyhow!("the zip has no .asi file")));
        };
        let base = &top[..top.len() - 1];
        if let Some(other) = all
            .iter()
            .find(|p| p.len() == top.len() && is_plugin(&p.join("/")) && !p.starts_with(base))
        {
            return Err(variants(top, other));
        }
        let folder = target(DEFAULT_FOLDER);
        for parts in &all {
            let Some(rest) = parts.strip_prefix(base) else {
                continue;
            };
            let goes = match rest {
                [name] => !is_dll_or_program(name),
                _ => !is_plugin(&rest.join("/")),
            };
            if !goes || is_generic(rest, &stems) {
                continue;
            }
            placed.push((parts, join(&folder, &rest.join("/"))));
        }
    }
    let is_off = |rel: &str| matches!(plugin_file(file_name(rel)), Some((_, false)));
    // With a bare .asi file, a `Scripts` folder's files go further down than
    // in the zip, but the loader's settings in it still aren't the mod's.
    let is_barred_in_root = |parts: &[String]| {
        let root = parts[..parts.len() - 1].iter().position(is_root);
        root.is_some_and(|i| is_barred(&parts[i..].join("/")))
    };
    placed.retain(|(parts, rel)| !is_barred(rel) && !is_barred_in_root(parts) && !is_off(rel));

    let mut seen = HashSet::new();
    let mut files = Vec::new();
    for (parts, rel) in &placed {
        if !seen.insert(rel.to_ascii_lowercase()) {
            return Err(InstallError::Invalid(anyhow!(
                "the zip has more than one file for {rel}"
            )));
        }
        files.push((path_in(staging, &parts.join("/")), rel.clone()));
    }
    let mut by_stem: HashMap<String, &Vec<String>> = HashMap::new();
    for (parts, rel) in placed.iter().filter(|(_, rel)| is_plugin(rel)) {
        if let Some(other) = by_stem.insert(stem(rel).to_lowercase(), parts) {
            return Err(variants(other, parts));
        }
    }
    let left_out = all
        .iter()
        .filter(|parts| !placed.iter().any(|(p, _)| *p == *parts))
        .map(|parts| parts.join("/"))
        .collect();
    Ok(Layout { files, left_out })
}

fn sha256_hex(path: &Path) -> Result<String> {
    Ok(crate::eml::hex(&crate::eml::sha256_of(path)?))
}

/// A settings file of an old copy that goes along to the new copy's folder.
struct Carried {
    /// Where it is and where it goes, as paths in the game's folder.
    from: String,
    to: String,
    /// The hash it was recorded with. Empty if it wasn't, which no file's
    /// hash equals, so that updates always see it as changed.
    sha256: String,
}

/// The settings files in use by the old copies `old` that the new one,
/// whose files go to `new`, would no longer read, because its `.asi` file of
/// the same name goes into another folder. Only files named after the
/// `.asi` file and next to it, that were changed since they were installed
/// or that no upload installed. Never the loader's own settings.
fn carried_settings(game: &Game, old: &[AsiMod], new: &[&str]) -> Result<Vec<Carried>> {
    let old_files: Vec<String> = old.iter().flat_map(|m| m.files()).collect();
    let recorded: HashMap<String, &str> = old
        .iter()
        .flat_map(|m| m.record.iter().flat_map(|r| &r.files))
        .map(|f| (f.path.to_ascii_lowercase(), f.sha256.as_str()))
        .collect();
    let mut carried: Vec<Carried> = Vec::new();
    for plugin in new.iter().filter(|rel| is_plugin(rel)) {
        let stem_lower = stem(plugin).to_lowercase();
        let same_name = |rel: &str| is_plugin(rel) && stem(rel).to_lowercase() == stem_lower;
        let old_folders: Vec<&str> = old_files
            .iter()
            .filter(|rel| same_name(rel))
            .map(|rel| folder_of(rel))
            .collect();
        let to = folder_of(plugin);
        if old_folders.iter().any(|f| f.eq_ignore_ascii_case(to)) {
            continue;
        }
        let stems = HashSet::from([stem_lower.clone()]);
        for folder in old_folders {
            let stays = new
                .iter()
                .any(|rel| same_name(rel) && folder_of(rel).eq_ignore_ascii_case(folder));
            let dir = path_in(&game.root, folder);
            if stays || !dir.is_dir() {
                continue;
            }
            for name in files_in(&dir)? {
                let (from, to) = (join(folder, &name), join(to, &name));
                if !is_settings_of(&name, &stems)
                    || is_loader_settings(&from)
                    || is_loader_settings(&to)
                    || new.iter().any(|rel| rel.eq_ignore_ascii_case(&from))
                    || carried.iter().any(|c| {
                        c.from.eq_ignore_ascii_case(&from) || c.to.eq_ignore_ascii_case(&to)
                    })
                {
                    continue;
                }
                let hash = recorded.get(&from.to_ascii_lowercase());
                if let Some(hash) = hash
                    && sha256_hex(&path_in(&game.root, &from))? == **hash
                {
                    continue;
                }
                carried.push(Carried {
                    from,
                    to,
                    sha256: hash.map(|h| (*h).to_owned()).unwrap_or_default(),
                });
            }
        }
    }
    Ok(carried)
}

/// Whether `rel` is in a subfolder of `scripts` or `plugins` that only the
/// mod being installed uses. The mod uses it if it's named after one of its
/// `.asi` files, whose names without the extension, in lower case, are
/// `stems`, or if one of `files` is in it: the new `.asi` files and the old
/// copy's files. No mod in `others` may use it in either way.
fn is_in_own_folder(rel: &str, stems: &HashSet<String>, files: &[&str], others: &[AsiMod]) -> bool {
    let mut parts = rel.splitn(3, '/');
    let (Some(top), Some(sub), Some(_)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let folder = format!("{top}/{sub}/").to_ascii_lowercase();
    let sub = sub.to_lowercase();
    let is_inside = |f: &str| f.to_ascii_lowercase().starts_with(&folder);
    let others_use_it = others.iter().any(|m| {
        m.files()
            .iter()
            .any(|f| is_inside(f) || (is_plugin(f) && stem(f).to_lowercase() == sub))
    });
    !others_use_it && (stems.contains(&sub) || files.iter().any(|f| is_inside(f)))
}

/// Installs the ASI mod in the zip extracted into `staging`. An ASI mod
/// with any of the same `.asi` files' names is refused if the zip lacks the
/// one that mod is named after, e.g. if they only share a helper, since
/// replacing it would remove it. Otherwise it's refused unless `replace`, in
/// which case its files are moved to `mods-backup/`, except settings
/// changed since they were installed, which stay, or go along if the `.asi`
/// file they're named after is in another folder now, and the new one is
/// disabled if the old one was. A file that's already there and isn't the
/// old mod's is never overwritten: a settings file named after one of the
/// `.asi` files stays and becomes the mod's, also if the zip doesn't have
/// it. So does one the zip has in a subfolder that only this mod uses, see
/// [`is_in_own_folder`]. Any other is refused. If the old copy was installed by hand, it
/// isn't known which files are its, so any where the new one's go are taken
/// to be, unless they're named after another mod's `.asi` file. The old
/// mod's `.asi` files that the zip has none of the same name for are named
/// in the refusal and in the result.
pub fn install(game: &Game, staging: &Path, replace: bool) -> Result<InstallResult, InstallError> {
    let layout = layout(game, staging)?;
    let plugins: Vec<&str> = layout
        .files
        .iter()
        .map(|(_, rel)| rel.as_str())
        .filter(|rel| is_plugin(rel))
        .collect();
    let stems: HashSet<String> = plugins.iter().map(|p| stem(p).to_lowercase()).collect();
    let (old, others): (Vec<AsiMod>, Vec<AsiMod>) = list(game)?.into_iter().partition(|m| {
        stems.contains(&m.id)
            || m.plugins
                .iter()
                .any(|(p, _)| stems.contains(&stem(p).to_lowercase()))
    });
    // Sharing e.g. a helper doesn't make the zip a version of the old mod.
    if let Some(other) = old.iter().find(|m| !stems.contains(&m.id)) {
        let is_shared = |p: &&&str| {
            other
                .plugins
                .iter()
                .any(|(o, _)| stem(o).to_lowercase() == stem(p).to_lowercase())
        };
        let shared = plugins.iter().find(is_shared).expect("they share one");
        return Err(InstallError::Invalid(anyhow!(
            "{} is also part of the ASI mod {}, and the zip has no {}{ASI}, so it isn't a version of that mod and nothing was installed; delete {} first to install this mod",
            file_name(shared),
            other.name,
            other.name,
            other.name
        )));
    }
    // An update keeps the mod's name, whatever .asi files it adds.
    let primary = plugins
        .iter()
        .min_by_key(|p| {
            let is_new = !old.iter().any(|m| m.id == stem(p).to_lowercase());
            (is_new, p.matches('/').count(), p.to_ascii_lowercase())
        })
        .expect("the layout has an .asi file");
    let id = stem(primary).to_lowercase();
    let name = stem(primary).to_owned();
    // An update may drop an .asi file, but it may also be another mod's main
    // one: a mod that came with a helper that was there first is listed
    // under the helper's name, so any zip with the helper replaces it.
    let removed_plugins: Vec<String> = old
        .iter()
        .flat_map(|m| &m.plugins)
        .map(|(p, _)| p)
        .filter(|p| !stems.contains(&stem(p).to_lowercase()))
        .cloned()
        .collect();
    if !old.is_empty() && !replace {
        return Err(InstallError::Conflicts {
            ids: old.iter().map(|m| m.name.clone()).collect(),
            removes: removed_plugins,
        });
    }

    // Whose each file is, by its path in lower case, and whether that mod
    // is being replaced.
    let mut owners: HashMap<String, (&str, bool)> = HashMap::new();
    for (m, replaced) in old
        .iter()
        .map(|m| (m, true))
        .chain(others.iter().map(|m| (m, false)))
    {
        for rel in m.files() {
            owners.insert(rel.to_ascii_lowercase(), (&m.name, replaced));
        }
    }
    // Without a record, only the old mod's .asi files are known to be its,
    // but files where the new one's go are taken to be its too, unless they
    // look like another mod's.
    let by_hand = old.iter().any(|m| m.record.is_none());
    let recorded: HashMap<String, &str> = old
        .iter()
        .flat_map(|m| m.record.iter().flat_map(|r| &r.files))
        .map(|f| (f.path.to_ascii_lowercase(), f.sha256.as_str()))
        .collect();
    let mut old_files: Vec<String> = old.iter().flat_map(|m| m.files()).collect();
    let own_files = old_files.clone();
    let own_files: Vec<&str> = own_files
        .iter()
        .map(String::as_str)
        .chain(plugins.iter().copied())
        .collect();
    let new_files: Vec<&str> = layout.files.iter().map(|(_, rel)| rel.as_str()).collect();
    let mut carried = carried_settings(game, &old, &new_files)?;
    // Not another mod's.
    carried.retain(|c| !matches!(owners.get(&c.from.to_ascii_lowercase()), Some((_, false))));
    let is_carried_to = |rel: &str| carried.iter().any(|c| c.to.eq_ignore_ascii_case(rel));
    let mut targets = new_files.clone();
    for c in &carried {
        old_files.push(c.from.clone());
        if !new_files.iter().any(|rel| rel.eq_ignore_ascii_case(&c.to)) {
            targets.push(&c.to);
        }
    }
    let mut kept = Vec::new();
    let mut taken_over = Vec::new();
    for rel in targets {
        let dest = path_in(&game.root, rel);
        let there = dest.exists() || (is_plugin(rel) && off(&dest).exists());
        // Also if it's missing: deleting either mod would delete it.
        if let Some((other, false)) = owners.get(&rel.to_ascii_lowercase()) {
            return Err(InstallError::Invalid(if there {
                anyhow!(
                    "{rel} is already in the game's folder, as part of the ASI mod {other}, so nothing was installed"
                )
            } else {
                anyhow!(
                    "{rel} is part of the ASI mod {other}, though it's missing from the game's folder, so nothing was installed; delete {other} first to install this mod"
                )
            }));
        }
        if !there {
            continue;
        }
        if dest.is_dir() {
            return Err(InstallError::Invalid(anyhow!(
                "the game's folder has a folder where the mod's file {rel} goes"
            )));
        }
        match owners.get(&rel.to_ascii_lowercase()) {
            // The old copy's; other mods' were refused above.
            Some(_) => {}
            None if by_hand => {
                let other = others.iter().find(|m| {
                    let stems = m.plugins.iter().map(|(p, _)| stem(p).to_lowercase());
                    is_named_after(rel, &stems.collect())
                });
                if let Some(other) = other {
                    return Err(InstallError::Invalid(anyhow!(
                        "{rel} is already in the game's folder and is named after the ASI mod {}, so it's left alone and nothing was installed",
                        other.name
                    )));
                }
                old_files.push(rel.to_owned());
                taken_over.push(rel.to_owned());
            }
            // The mod wrote it itself when it ran, or it's left from a copy
            // installed by hand. It's kept below.
            None if dest.is_file()
                && is_settings(rel)
                && (is_named_after(rel, &stems)
                    || is_in_own_folder(rel, &stems, &own_files, &others)) =>
            {
                if !old.is_empty() {
                    old_files.push(rel.to_owned());
                }
            }
            None => {
                return Err(InstallError::Invalid(anyhow!(
                    "{rel} is already in the game's folder and isn't part of an ASI mod, so it's left alone and nothing was installed"
                )));
            }
        }
        // The settings the old copy used take the place of any there.
        if is_settings(rel) && dest.is_file() && !is_carried_to(rel) {
            let changed = match recorded.get(&rel.to_ascii_lowercase()) {
                Some(hash) => sha256_hex(&dest)? != *hash,
                None => true,
            };
            if changed {
                kept.push(rel.to_owned());
            }
        }
    }
    let mut record = Record::default();
    for (src, rel) in &layout.files {
        record.files.push(RecordedFile {
            path: rel.clone(),
            sha256: sha256_hex(src)?,
        });
    }
    // Changed settings that the zip doesn't have stay too. They keep their
    // old hash, so that the next update still sees that they were changed.
    for f in old
        .iter()
        .flat_map(|m| m.record.iter().flat_map(|r| &r.files))
    {
        let path = path_in(&game.root, &f.path);
        let goes_along = carried
            .iter()
            .any(|c| c.from.eq_ignore_ascii_case(&f.path) || c.to.eq_ignore_ascii_case(&f.path));
        if is_settings(&f.path)
            && !goes_along
            && !record
                .files
                .iter()
                .any(|n| n.path.eq_ignore_ascii_case(&f.path))
            && path.is_file()
            && sha256_hex(&path)? != f.sha256
        {
            kept.push(f.path.clone());
            record.files.push(f.clone());
        }
    }
    // So do settings next to a new .asi file and named after it that neither
    // the zip nor a record has, e.g. ones the mod wrote when it ran. They're
    // the mod's from now on.
    for plugin in &plugins {
        let folder = folder_of(plugin);
        let dir = path_in(&game.root, folder);
        if !dir.is_dir() {
            continue;
        }
        let stems = HashSet::from([stem(plugin).to_lowercase()]);
        for name in files_in(&dir)? {
            let rel = join(folder, &name);
            if !is_settings_of(&name, &stems)
                || is_loader_settings(&rel)
                || is_carried_to(&rel)
                || owners.contains_key(&rel.to_ascii_lowercase())
                || record
                    .files
                    .iter()
                    .any(|f| f.path.eq_ignore_ascii_case(&rel))
            {
                continue;
            }
            if !old.is_empty() {
                old_files.push(rel.clone());
            }
            kept.push(rel.clone());
            // No file's hash equals this, so updates see it as changed.
            record.files.push(RecordedFile {
                path: rel,
                sha256: String::new(),
            });
        }
    }
    for c in &carried {
        if !new_files.iter().any(|rel| rel.eq_ignore_ascii_case(&c.to)) {
            record.files.push(RecordedFile {
                path: c.to.clone(),
                sha256: c.sha256.clone(),
            });
        }
    }
    let is_kept = |rel: &str| kept.iter().any(|k| k.eq_ignore_ascii_case(rel));
    taken_over.retain(|rel| !is_kept(rel) && !is_carried_to(rel));
    // Off if every .asi file there is off. A missing one says nothing, so a
    // mod uploaded again to bring it back is on.
    let mut old_plugins = old.iter().flat_map(|m| &m.plugins).peekable();
    let all_off = old_plugins.peek().is_some() && old_plugins.all(|(_, on)| !on);

    let mut undo = Undo::default();
    let step = (|| -> Result<()> {
        if !old_files.is_empty() {
            let backup = backup_dir(game, &id)?;
            for rel in &old_files {
                let path = path_in(&game.root, rel);
                let mut forms = vec![(path.clone(), path_in(&backup, rel))];
                if is_plugin(rel) {
                    forms.push((off(&path), off(&path_in(&backup, rel))));
                }
                for (from, to) in forms {
                    if !from.is_file() {
                        continue;
                    }
                    create_parent(&to)?;
                    if is_kept(rel) {
                        fs::copy(&from, &to).with_context(|| {
                            format!("copying {} to {}", from.display(), to.display())
                        })?;
                    } else {
                        mods::rename(&from, &to).with_context(|| {
                            format!("moving {} to {}", from.display(), to.display())
                        })?;
                        undo.moved.push((from, to));
                    }
                }
            }
            for c in &carried {
                let from = path_in(&backup, &c.from);
                let to = path_in(&game.root, &c.to);
                create_parent(&to)?;
                undo.placed.push(to.clone());
                fs::copy(&from, &to)
                    .with_context(|| format!("copying {} to {}", from.display(), to.display()))?;
            }
        }
        for m in &old {
            if let Some(r) = &m.record {
                remove_record(game, &m.id)?;
                undo.records.push((m.id.clone(), r.clone()));
            }
        }
        for (src, rel) in &layout.files {
            if is_kept(rel) || is_carried_to(rel) {
                continue;
            }
            let mut dest = path_in(&game.root, rel);
            if all_off && is_plugin(rel) {
                dest = off(&dest);
            }
            create_parent(&dest)?;
            mods::rename(src, &dest)
                .with_context(|| format!("moving the new file to {}", dest.display()))?;
            undo.placed.push(dest);
        }
        write_record(game, &id, &record)
    })();
    if let Err(e) = step {
        return Err(InstallError::Other(undo.run(game, e)));
    }
    kept.extend(carried.into_iter().map(|c| c.to));
    Ok(InstallResult {
        installed: vec![name],
        replaced: old.iter().map(|m| m.name.clone()).collect(),
        left_out: layout.left_out,
        kept_settings: kept,
        replaced_files: taken_over,
        removed_plugins,
    })
}

/// What a failed install puts back.
#[derive(Default)]
struct Undo {
    /// Old files, and where they were moved.
    moved: Vec<(PathBuf, PathBuf)>,
    /// Old records that were removed.
    records: Vec<(String, Record)>,
    /// New files that were put in place.
    placed: Vec<PathBuf>,
}

impl Undo {
    /// Puts everything back that can be, and says in `e` what couldn't.
    fn run(self, game: &Game, e: anyhow::Error) -> anyhow::Error {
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
            if write_record(game, id, record).is_err() {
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

fn create_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    Ok(())
}

/// A new folder in `mods-backup/` for the old copy of the mod `id`.
fn backup_dir(game: &Game, id: &str) -> Result<PathBuf> {
    let backups = game.backup_dir();
    fs::create_dir_all(&backups).with_context(|| format!("creating {}", backups.display()))?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut dir = backups.join(format!("asi-{id}-{secs}"));
    let mut n = 1;
    while dir.exists() {
        dir = backups.join(format!("asi-{id}-{secs}-{n}"));
        n += 1;
    }
    fs::create_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game() -> (tempfile::TempDir, Game) {
        let tmp = tempfile::tempdir().unwrap();
        let game = Game::new(tmp.path().join("game"));
        fs::create_dir_all(&game.root).unwrap();
        (tmp, game)
    }

    /// Installs the files, as a zip extracted into a folder of its own.
    fn upload(
        game: &Game,
        files: &[(&str, &str)],
        replace: bool,
    ) -> Result<InstallResult, InstallError> {
        let staging = tempfile::tempdir().unwrap();
        for (rel, body) in files {
            let path = path_in(staging.path(), rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        install(game, staging.path(), replace)
    }

    fn read(game: &Game, rel: &str) -> String {
        fs::read_to_string(path_in(&game.root, rel)).unwrap()
    }

    fn exists(game: &Game, rel: &str) -> bool {
        path_in(&game.root, rel).exists()
    }

    fn summary(game: &Game) -> Vec<(String, bool)> {
        list(game)
            .unwrap()
            .iter()
            .map(|m| (m.id.clone(), m.enabled()))
            .collect()
    }

    fn invalid(r: Result<InstallResult, InstallError>) -> String {
        match r {
            Err(InstallError::Invalid(e)) => format!("{e:#}"),
            r => panic!("expected a refusal, got {r:?}"),
        }
    }

    const MOD: &[(&str, &str)] = &[
        ("Example Mod 1.0/Scripts/ExampleMod.asi", "MZ v1"),
        ("Example Mod 1.0/Scripts/ExampleMod.ini", "speed=1"),
        ("Example Mod 1.0/Scripts/ExampleMod/data.bin", "data v1"),
        ("Example Mod 1.0/README.txt", "read me"),
    ];

    #[test]
    fn keeps_the_scripts_folder_in_a_wrapper() {
        let (_tmp, game) = game();
        let r = upload(&game, MOD, false).unwrap();
        assert_eq!(r.installed, ["ExampleMod"]);
        assert!(r.replaced.is_empty());
        assert_eq!(r.left_out, ["Example Mod 1.0/README.txt"]);
        assert_eq!(read(&game, "Scripts/ExampleMod.asi"), "MZ v1");
        assert_eq!(read(&game, "Scripts/ExampleMod.ini"), "speed=1");
        assert_eq!(read(&game, "Scripts/ExampleMod/data.bin"), "data v1");
        assert!(!exists(&game, "README.txt"));
        assert_eq!(summary(&game), [("examplemod".to_owned(), true)]);

        let info = find(&game, "examplemod").unwrap().info();
        assert_eq!(info.kind, ModKind::Asi);
        assert_eq!(info.name, "ExampleMod");
        assert_eq!(info.problem, None);
    }

    #[test]
    fn a_bare_asi_goes_into_scripts_without_the_loader() {
        let (_tmp, game) = game();
        let r = upload(
            &game,
            &[
                ("Example.asi", "MZ"),
                ("Example.ini", "a=1"),
                ("dinput8.dll", "MZ loader"),
                ("global.ini", "[GlobalSets]"),
                ("Readme.txt", "hi"),
                ("Example/strings.json", "{}"),
            ],
            false,
        )
        .unwrap();
        assert_eq!(r.left_out, ["Readme.txt", "dinput8.dll", "global.ini"]);
        assert!(exists(&game, "Scripts/Example.asi"));
        assert!(exists(&game, "Scripts/Example.ini"));
        assert!(exists(&game, "Scripts/Example/strings.json"));
        assert!(!exists(&game, "dinput8.dll"));
        assert!(!exists(&game, "Scripts/dinput8.dll"));
        assert!(!exists(&game, "Scripts/global.ini"));
    }

    #[test]
    fn leaves_out_cxx_files_which_the_loader_would_run() {
        for (files, left_out) in [
            (
                [
                    ("Mod.asi", "MZ"),
                    ("Mod.cxx", "code"),
                    ("src/hook.CXX", "code"),
                ],
                ["Mod.cxx", "src/hook.CXX"],
            ),
            (
                [
                    ("Scripts/Mod.asi", "MZ"),
                    ("Scripts/Mod.cxx", "code"),
                    ("Scripts/Mod/hook.cxx", "code"),
                ],
                ["Scripts/Mod/hook.cxx", "Scripts/Mod.cxx"],
            ),
            (
                [
                    ("Mod.asi", "MZ"),
                    ("Scripts/Mod.cxx", "code"),
                    ("Scripts/global.ini", "x"),
                ],
                ["Scripts/Mod.cxx", "Scripts/global.ini"],
            ),
        ] {
            let (_tmp, game) = game();
            let r = upload(&game, &files, false).unwrap();
            assert_eq!(r.left_out, left_out);
            assert_eq!(
                walk(&game.root.join("Scripts")).unwrap(),
                [["Mod.asi".to_owned()]]
            );
        }
    }

    #[test]
    fn a_mods_own_global_ini_in_its_subfolder_is_installed() {
        for (files, left_out) in [
            (
                [
                    ("Scripts/Mod.asi", "MZ"),
                    ("Scripts/Mod/global.ini", "a=1"),
                    ("Scripts/global.ini", "loader"),
                ],
                "Scripts/global.ini",
            ),
            (
                [
                    ("Mod.asi", "MZ"),
                    ("Mod/global.ini", "a=1"),
                    ("global.ini", "loader"),
                ],
                "global.ini",
            ),
        ] {
            let (_tmp, game) = game();
            let r = upload(&game, &files, false).unwrap();
            assert_eq!(r.left_out, [left_out]);
            assert_eq!(read(&game, "Scripts/Mod/global.ini"), "a=1");
            assert!(!exists(&game, "Scripts/global.ini"));
        }
    }

    #[test]
    fn a_mods_own_global_ini_doesnt_become_the_loaders() {
        let (_tmp, game) = game();
        let v1 = &[
            ("Scripts/Sub/Global.asi", "MZ v1"),
            ("Scripts/Sub/global.ini", "a=1"),
        ];
        upload(&game, v1, false).unwrap();
        fs::write(game.root.join("Scripts/Sub/global.ini"), "a=2").unwrap();
        upload(&game, &[("Scripts/Global.asi", "MZ v2")], true).unwrap();
        assert!(!exists(&game, "Scripts/global.ini"));
        assert_eq!(read(&game, "Scripts/Sub/global.ini"), "a=2");
    }

    #[test]
    fn leaves_out_documents_directly_in_the_plugin_folder() {
        let (_tmp, game) = game();
        for name in ["A", "B"] {
            let asi = format!("Scripts/{name}.asi");
            let own = format!("Scripts/{name}/README.txt");
            let files = &[
                (asi.as_str(), "MZ"),
                (own.as_str(), "read me"),
                ("Scripts/README.txt", "read me"),
                ("Scripts/notes.md", "notes"),
            ];
            let r = upload(&game, files, false).unwrap();
            assert_eq!(r.left_out, ["Scripts/README.txt", "Scripts/notes.md"]);
            assert!(exists(&game, &own));
        }
        assert!(!exists(&game, "Scripts/README.txt"));
        assert_eq!(
            summary(&game),
            [("a".to_owned(), true), ("b".to_owned(), true)]
        );

        // A DLL may be one the mod needs, and neither an .asi file nor its
        // settings are ever a document.
        let files = &[
            ("Scripts/LicenseFix.asi", "MZ"),
            ("Scripts/LicenseFix.ini", "a=1"),
            ("Scripts/helper.dll", "MZ"),
        ];
        let r = upload(&game, files, false).unwrap();
        assert!(r.left_out.is_empty());
        assert!(exists(&game, "Scripts/LicenseFix.asi"));
        assert!(exists(&game, "Scripts/LicenseFix.ini"));
        assert!(exists(&game, "Scripts/helper.dll"));
        delete(&game, "licensefix").unwrap();

        // Nor is any other file named after the .asi file.
        let files = &[
            ("Scripts/LicenseFix.asi", "MZ"),
            ("Scripts/LicenseFix.dll", "MZ"),
            ("Scripts/licensefix.dat", "data"),
            ("Scripts/LICENSE", "x"),
        ];
        let r = upload(&game, files, false).unwrap();
        assert_eq!(r.left_out, ["Scripts/LICENSE"]);
        assert!(exists(&game, "Scripts/LicenseFix.dll"));
        assert!(exists(&game, "Scripts/licensefix.dat"));
    }

    #[test]
    fn leaves_out_generic_files_two_mods_would_share() {
        let (_tmp, game) = game();
        for (a, b, shared) in [
            ("A.asi", "B.asi", "Instructions.txt"),
            ("Scripts/C.asi", "Scripts/D.asi", "Scripts/Install.txt"),
            ("E.asi", "F.asi", "fomod/info.xml"),
            ("Scripts/G.asi", "Scripts/H.asi", "Scripts/FOMod/info.xml"),
        ] {
            for asi in [a, b] {
                let r = upload(&game, &[(asi, "MZ"), (shared, "x")], false).unwrap();
                assert_eq!(r.left_out, [shared], "{asi}");
            }
        }
        assert_eq!(summary(&game).len(), 8);
        assert_eq!(
            files_in(&game.root.join("Scripts")).unwrap(),
            [
                "A.asi", "B.asi", "C.asi", "D.asi", "E.asi", "F.asi", "G.asi", "H.asi"
            ]
        );
        assert!(!exists(&game, "Scripts/fomod"));
        assert!(!exists(&game, "Scripts/FOMod"));
    }

    #[test]
    fn keeps_text_files_that_may_be_the_mods() {
        let (_tmp, game) = game();
        // Named after the .asi file, or in a folder of the mod's.
        for files in [
            &[
                ("Bare.asi", "MZ"),
                ("bare.txt", "x"),
                ("Bare/list.txt", "x"),
            ][..],
            &[
                ("Scripts/LicenseFix.asi", "MZ"),
                ("Scripts/LicenseFix.txt", "x"),
                ("Scripts/LicenseFix/list.txt", "x"),
            ],
        ] {
            let r = upload(&game, files, false).unwrap();
            assert!(r.left_out.is_empty(), "{:?}", r.left_out);
        }
        assert!(exists(&game, "Scripts/bare.txt"));
        assert!(exists(&game, "Scripts/Bare/list.txt"));
        assert!(exists(&game, "Scripts/LicenseFix.txt"));
        assert!(exists(&game, "Scripts/LicenseFix/list.txt"));
    }

    #[test]
    fn ignores_mac_metadata() {
        let (_tmp, game) = game();
        for files in [
            &[
                ("Scripts/Mod.asi", "MZ"),
                ("Scripts/._Mod.asi", "meta"),
                ("Scripts/.DS_Store", "meta"),
                ("__MACOSX/Scripts/._Mod.asi", "meta"),
            ][..],
            &[
                ("Bare.asi", "MZ"),
                (".DS_Store", "meta"),
                ("__MACOSX/._Bare.asi", "meta"),
            ],
        ] {
            let r = upload(&game, files, false).unwrap();
            assert!(r.left_out.is_empty(), "{:?}", r.left_out);
        }
        assert_eq!(
            files_in(&game.root.join("Scripts")).unwrap(),
            ["Bare.asi", "Mod.asi"]
        );
        assert_eq!(
            summary(&game),
            [("bare".to_owned(), true), ("mod".to_owned(), true)]
        );

        // A zip with nothing else has no .asi file.
        let staging = tempfile::tempdir().unwrap();
        fs::create_dir(staging.path().join("__MACOSX")).unwrap();
        fs::write(staging.path().join("__MACOSX/._Mod.asi"), "meta").unwrap();
        assert!(!has_plugin(staging.path()).unwrap());
    }

    #[test]
    fn leaves_out_asi_files_that_are_off() {
        let (_tmp, game) = game();
        for (files, off) in [
            (
                [("Scripts/A.asi", "MZ"), ("Scripts/B.asi.disabled", "MZ")],
                "Scripts/B.asi.disabled",
            ),
            (
                [("C.asi", "MZ"), ("sub/D.ASI.Disabled", "MZ")],
                "sub/D.ASI.Disabled",
            ),
        ] {
            let r = upload(&game, &files, false).unwrap();
            assert_eq!(r.left_out, [off]);
        }
        assert_eq!(
            summary(&game),
            [("a".to_owned(), true), ("c".to_owned(), true)]
        );
    }

    #[test]
    fn an_asi_thats_both_on_and_off_is_a_problem() {
        // Windows doesn't mind the case, and either name can sort first.
        for off_name in ["ExampleMod.asi.disabled", "EXAMPLEMOD.ASI.disabled"] {
            for recorded in [true, false] {
                let (_tmp, game) = game();
                if recorded {
                    upload(&game, MOD, false).unwrap();
                } else {
                    fs::create_dir_all(game.root.join("Scripts")).unwrap();
                    fs::write(game.root.join("Scripts/ExampleMod.asi"), "MZ").unwrap();
                }
                let off_path = game.root.join("Scripts").join(off_name);
                fs::write(&off_path, "MZ old").unwrap();
                let info = find(&game, "examplemod").unwrap().info();
                assert!(info.enabled);
                assert!(info.problem.unwrap().contains("can't be turned off"));

                fs::remove_file(&off_path).unwrap();
                let info = find(&game, "examplemod").unwrap().info();
                assert!(info.enabled);
                assert_eq!(info.problem, None);
            }
        }
    }

    #[test]
    fn uses_the_plugin_folder_that_is_there() {
        let (_tmp, game) = game();
        fs::create_dir_all(game.root.join("scripts")).unwrap();
        upload(&game, &[("SCRIPTS/Example.asi", "MZ")], false).unwrap();
        assert!(game.root.join("scripts/Example.asi").is_file());
        assert!(!game.root.join("SCRIPTS").exists());
        // A plugins folder too.
        upload(&game, &[("mod/plugins/Other.asi", "MZ")], false).unwrap();
        assert!(game.root.join("plugins/Other.asi").is_file());
    }

    #[test]
    fn turns_off_by_renaming_the_asi() {
        let (_tmp, game) = game();
        upload(&game, MOD, false).unwrap();
        set_enabled(&game, "examplemod", false).unwrap();
        assert!(!exists(&game, "Scripts/ExampleMod.asi"));
        assert!(exists(&game, "Scripts/ExampleMod.asi.disabled"));
        assert!(exists(&game, "Scripts/ExampleMod.ini"));
        assert_eq!(summary(&game), [("examplemod".to_owned(), false)]);
        // Again changes nothing.
        set_enabled(&game, "examplemod", false).unwrap();
        set_enabled(&game, "examplemod", true).unwrap();
        assert_eq!(read(&game, "Scripts/ExampleMod.asi"), "MZ v1");
        assert!(!exists(&game, "Scripts/ExampleMod.asi.disabled"));
        assert!(set_enabled(&game, "nothing", true).is_err());
    }

    #[test]
    fn deletes_the_recorded_files() {
        let (_tmp, game) = game();
        upload(&game, MOD, false).unwrap();
        fs::write(game.root.join("Scripts/Unrelated.txt"), "x").unwrap();
        set_enabled(&game, "examplemod", false).unwrap();
        delete(&game, "examplemod").unwrap();
        assert!(!exists(&game, "Scripts/ExampleMod.asi.disabled"));
        assert!(!exists(&game, "Scripts/ExampleMod.ini"));
        assert!(!exists(&game, "Scripts/ExampleMod"));
        assert!(exists(&game, "Scripts/Unrelated.txt"));
        assert!(list(&game).unwrap().is_empty());
        assert!(!record_path(&game, "examplemod").exists());
    }

    #[test]
    fn a_mod_with_two_asi_files_is_one_mod() {
        let (_tmp, game) = game();
        let files = &[("Scripts/Alpha.asi", "MZ a"), ("Scripts/Beta.asi", "MZ b")];
        upload(&game, files, false).unwrap();
        assert_eq!(summary(&game), [("alpha".to_owned(), true)]);

        set_enabled(&game, "alpha", false).unwrap();
        assert!(exists(&game, "Scripts/Alpha.asi.disabled"));
        assert!(exists(&game, "Scripts/Beta.asi.disabled"));
        assert_eq!(summary(&game), [("alpha".to_owned(), false)]);
        assert_eq!(find(&game, "alpha").unwrap().info().problem, None);

        // The same name elsewhere isn't the recorded file.
        fs::create_dir_all(game.root.join("plugins")).unwrap();
        fs::write(game.root.join("plugins/Beta.asi"), "MZ by hand").unwrap();
        assert_eq!(
            summary(&game),
            [("alpha".to_owned(), false), ("beta".to_owned(), true)]
        );

        delete(&game, "alpha").unwrap();
        assert!(!exists(&game, "Scripts/Beta.asi.disabled"));
        assert_eq!(summary(&game), [("beta".to_owned(), true)]);
    }

    #[test]
    fn is_named_after_its_main_asi() {
        let (_tmp, game) = game();
        let files = &[
            ("Scripts/Addons/Extra.asi", "MZ extra"),
            ("Scripts/Main.asi", "MZ"),
        ];
        let r = upload(&game, files, false).unwrap();
        assert_eq!(r.installed, ["Main"]);
        let mods = list(&game).unwrap();
        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].id, "main");
        assert_eq!(mods[0].name, "Main");
        let r = upload(&game, files, true).unwrap();
        assert_eq!(r.replaced, ["Main"]);
    }

    #[test]
    fn an_update_that_adds_an_asi_keeps_the_name() {
        let (_tmp, game) = game();
        upload(&game, &[("Scripts/Main.asi", "MZ v1")], false).unwrap();
        let files = &[("Scripts/Main.asi", "MZ v2"), ("Scripts/Addon.asi", "MZ")];
        let r = upload(&game, files, true).unwrap();
        assert_eq!(r.installed, ["Main"]);
        assert_eq!(r.replaced, ["Main"]);
        assert_eq!(summary(&game), [("main".to_owned(), true)]);
        assert!(exists(&game, "Scripts/Addon.asi"));
    }

    #[test]
    fn a_shared_helper_doesnt_replace_another_mod() {
        let (_tmp, game) = game();
        let a = &[("Scripts/A.asi", "MZ a"), ("Scripts/Common.asi", "MZ")];
        upload(&game, a, false).unwrap();
        for common in ["Scripts/Common.asi", "Scripts/B/common.asi"] {
            let b = &[("Scripts/B.asi", "MZ b"), (common, "MZ")];
            for replace in [false, true] {
                let e = invalid(upload(&game, b, replace));
                assert!(e.contains(file_name(common)), "{e}");
                assert!(e.contains("part of the ASI mod A,"), "{e}");
                assert!(e.contains("delete A first"), "{e}");
            }
        }
        assert_eq!(summary(&game), [("a".to_owned(), true)]);
        assert!(exists(&game, "Scripts/A.asi"));
        assert!(exists(&game, "Scripts/Common.asi"));
        assert!(!exists(&game, "Scripts/B.asi"));
    }

    #[test]
    fn names_the_asi_files_that_replacing_removes() {
        let removes = |r: Result<InstallResult, InstallError>| match r {
            Err(InstallError::Conflicts { ids, removes }) => (ids, removes),
            r => panic!("expected a conflict, got {r:?}"),
        };
        let (common, b) = (("Scripts/Common.asi", "MZ"), ("Scripts/B.asi", "MZ b"));
        for next in [&[("Scripts/A.asi", "MZ a"), common][..], &[common]] {
            // The helper was there first, so B is listed under its name.
            let (_tmp, game) = game();
            upload(&game, &[common], false).unwrap();
            let (ids, removed) = removes(upload(&game, &[b, common], false));
            assert_eq!(ids, ["Common"]);
            assert!(removed.is_empty(), "{removed:?}");
            let r = upload(&game, &[b, common], true).unwrap();
            assert!(r.removed_plugins.is_empty(), "{r:?}");

            let (ids, removed) = removes(upload(&game, next, false));
            assert_eq!(ids, ["Common"]);
            assert_eq!(removed, ["Scripts/B.asi"]);
            assert!(exists(&game, "Scripts/B.asi"));
            let r = upload(&game, next, true).unwrap();
            assert_eq!(r.removed_plugins, ["Scripts/B.asi"]);
            assert!(!exists(&game, "Scripts/B.asi"));
        }

        // One that only goes into another folder isn't removed.
        let (_tmp, game) = game();
        upload(&game, &[common], false).unwrap();
        let moved = &[("plugins/Common.asi", "MZ")];
        assert!(removes(upload(&game, moved, false)).1.is_empty());
    }

    #[test]
    fn a_missing_file_is_still_its_mods() {
        let (_tmp, game) = game();
        let files = &[
            ("Scripts/Alpha.asi", "MZ a"),
            ("Scripts/Beta.asi", "MZ b"),
            ("Scripts/data.bin", "data"),
        ];
        upload(&game, files, false).unwrap();
        fs::remove_file(game.root.join("Scripts/Beta.asi")).unwrap();
        fs::remove_file(game.root.join("Scripts/data.bin")).unwrap();
        for files in [
            &[("Scripts/Beta.asi", "MZ")][..],
            &[("Scripts/Gamma.asi", "MZ"), ("Scripts/data.bin", "x")],
        ] {
            let e = invalid(upload(&game, files, false));
            assert!(e.contains("part of the ASI mod Alpha"), "{e}");
            assert!(e.contains("missing"), "{e}");
        }
        assert_eq!(summary(&game), [("alpha".to_owned(), true)]);

        // The mod itself can still be uploaded again to bring them back.
        upload(&game, files, true).unwrap();
        assert!(exists(&game, "Scripts/Beta.asi"));
        assert!(exists(&game, "Scripts/data.bin"));
    }

    #[test]
    fn turns_off_all_asi_files_or_none() {
        let (_tmp, game) = game();
        let files = &[("Scripts/A.asi", "MZ a"), ("Scripts/B.asi", "MZ b")];
        upload(&game, files, false).unwrap();
        fs::write(game.root.join("Scripts/B.asi.disabled"), "old").unwrap();
        let e = set_enabled(&game, "a", false).unwrap_err();
        assert!(format!("{e:#}").contains("already exists"), "{e:#}");
        assert_eq!(read(&game, "Scripts/A.asi"), "MZ a");
        assert_eq!(read(&game, "Scripts/B.asi"), "MZ b");
        assert!(!exists(&game, "Scripts/A.asi.disabled"));
    }

    #[test]
    fn a_failed_rename_undoes_those_before_it() {
        let (_tmp, game) = game();
        let path = |name: &str| game.root.join(name);
        fs::write(path("a"), "a").unwrap();
        let renames = [(path("a"), path("a2")), (path("missing"), path("b2"))];
        let e = format!("{:#}", rename_all(&renames).unwrap_err());
        assert!(e.contains("missing"), "{e}");
        assert_eq!(read(&game, "a"), "a");
        assert!(!exists(&game, "a2"));
    }

    #[test]
    fn lists_and_deletes_mods_installed_by_hand() {
        let (_tmp, game) = game();
        fs::create_dir_all(game.root.join("Scripts/sub")).unwrap();
        fs::create_dir_all(game.root.join("plugins/a/b")).unwrap();
        fs::write(game.root.join("Hand.asi"), "MZ").unwrap();
        fs::write(game.root.join("Scripts/sub/Deep.ASI"), "MZ").unwrap();
        fs::write(game.root.join("Scripts/Off.asi.disabled"), "MZ").unwrap();
        fs::write(game.root.join("Scripts/Off.ini"), "x").unwrap();
        // Too deep for the loader.
        fs::write(game.root.join("plugins/a/b/Lost.asi"), "MZ").unwrap();
        fs::write(game.root.join("Scripts/notes.txt"), "x").unwrap();
        assert_eq!(
            summary(&game),
            [
                ("deep".to_owned(), true),
                ("hand".to_owned(), true),
                ("off".to_owned(), false),
            ]
        );
        assert_eq!(find(&game, "deep").unwrap().name, "Deep");

        delete(&game, "off").unwrap();
        assert!(!exists(&game, "Scripts/Off.asi.disabled"));
        // Only its .asi file is known to be its.
        assert!(exists(&game, "Scripts/Off.ini"));
    }

    #[test]
    fn replaces_only_when_asked_and_keeps_changed_settings() {
        let (_tmp, game) = game();
        upload(&game, MOD, false).unwrap();
        fs::write(game.root.join("Scripts/ExampleMod.ini"), "speed=9").unwrap();
        set_enabled(&game, "examplemod", false).unwrap();

        let v2 = &[
            ("Scripts/ExampleMod.asi", "MZ v2"),
            ("Scripts/ExampleMod.ini", "speed=1\nnew=1"),
            ("Scripts/ExampleMod/more.bin", "more"),
        ];
        match upload(&game, v2, false) {
            Err(InstallError::Conflicts { ids, .. }) => assert_eq!(ids, ["ExampleMod"]),
            r => panic!("{r:?}"),
        }
        assert_eq!(read(&game, "Scripts/ExampleMod.asi.disabled"), "MZ v1");

        let r = upload(&game, v2, true).unwrap();
        assert_eq!(r.replaced, ["ExampleMod"]);
        assert_eq!(r.kept_settings, ["Scripts/ExampleMod.ini"]);
        // Still off, as the old one was.
        assert_eq!(read(&game, "Scripts/ExampleMod.asi.disabled"), "MZ v2");
        assert_eq!(read(&game, "Scripts/ExampleMod.ini"), "speed=9");
        // What v2 doesn't have is gone.
        assert!(!exists(&game, "Scripts/ExampleMod/data.bin"));
        assert!(exists(&game, "Scripts/ExampleMod/more.bin"));

        // The old copy is in mods-backup, settings included.
        let backups: Vec<_> = fs::read_dir(game.backup_dir())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(backups.len(), 1);
        let backup = &backups[0];
        assert_eq!(
            fs::read_to_string(backup.join("Scripts/ExampleMod.asi.disabled")).unwrap(),
            "MZ v1"
        );
        assert_eq!(
            fs::read_to_string(backup.join("Scripts/ExampleMod.ini")).unwrap(),
            "speed=9"
        );
        assert!(backup.join("Scripts/ExampleMod/data.bin").is_file());

        // Unchanged settings are updated.
        set_enabled(&game, "examplemod", true).unwrap();
        fs::write(game.root.join("Scripts/ExampleMod.ini"), "speed=1\nnew=1").unwrap();
        let v3 = &[
            ("Scripts/ExampleMod.asi", "MZ v3"),
            ("Scripts/ExampleMod.ini", "speed=1\nnew=2"),
        ];
        let r = upload(&game, v3, true).unwrap();
        assert!(r.kept_settings.is_empty());
        assert_eq!(read(&game, "Scripts/ExampleMod.ini"), "speed=1\nnew=2");
        assert_eq!(read(&game, "Scripts/ExampleMod.asi"), "MZ v3");
    }

    #[test]
    fn replaces_a_mod_installed_by_hand_keeping_its_settings() {
        let (_tmp, game) = game();
        fs::create_dir_all(game.root.join("Scripts")).unwrap();
        fs::write(game.root.join("Scripts/ExampleMod.asi"), "MZ by hand").unwrap();
        fs::write(game.root.join("Scripts/ExampleMod.ini"), "speed=5").unwrap();
        fs::write(game.root.join("Scripts/ExampleMod.dat"), "old data").unwrap();
        let v2 = &[
            ("ExampleMod.asi", "MZ v2"),
            ("ExampleMod.ini", "speed=1"),
            ("ExampleMod.dat", "new data"),
        ];
        assert!(matches!(
            upload(&game, v2, false),
            Err(InstallError::Conflicts { .. })
        ));
        let r = upload(&game, v2, true).unwrap();
        assert_eq!(r.kept_settings, ["Scripts/ExampleMod.ini"]);
        assert_eq!(r.replaced_files, ["Scripts/ExampleMod.dat"]);
        assert_eq!(read(&game, "Scripts/ExampleMod.asi"), "MZ v2");
        assert_eq!(read(&game, "Scripts/ExampleMod.ini"), "speed=5");
        assert_eq!(read(&game, "Scripts/ExampleMod.dat"), "new data");
        // It has a record now.
        delete(&game, "examplemod").unwrap();
        assert!(!exists(&game, "Scripts/ExampleMod.ini"));
    }

    #[test]
    fn replacing_a_mod_installed_by_hand_leaves_other_mods_files() {
        let (_tmp, game) = game();
        fs::create_dir_all(game.root.join("Scripts")).unwrap();
        for name in ["Mod.asi", "Other.asi", "Other.ini", "other.dat"] {
            fs::write(game.root.join("Scripts").join(name), "by hand").unwrap();
        }
        for theirs in ["Scripts/Other.ini", "Scripts/other.dat"] {
            let files = &[("Scripts/Mod.asi", "MZ v2"), (theirs, "new")];
            let e = invalid(upload(&game, files, true));
            assert!(e.contains("named after the ASI mod Other"), "{e}");
            assert_eq!(read(&game, "Scripts/Mod.asi"), "by hand");
            assert_eq!(read(&game, theirs), "by hand");
        }

        // Whose another file is isn't known, so it's named.
        fs::write(game.root.join("Scripts/shared.dll"), "by hand").unwrap();
        let files = &[("Scripts/Mod.asi", "MZ v2"), ("Scripts/shared.dll", "new")];
        let r = upload(&game, files, true).unwrap();
        assert_eq!(r.replaced_files, ["Scripts/shared.dll"]);
        assert_eq!(read(&game, "Scripts/shared.dll"), "new");
        // It's the mod's now, which an update doesn't have to say.
        let r = upload(&game, files, true).unwrap();
        assert!(r.replaced_files.is_empty());
        delete(&game, "mod").unwrap();
        assert_eq!(read(&game, "Scripts/Other.ini"), "by hand");
    }

    #[test]
    fn keeps_changed_settings_the_update_doesnt_have() {
        let (_tmp, game) = game();
        let v1 = &[
            ("Scripts/ExampleMod.asi", "MZ v1"),
            ("Scripts/ExampleMod.ini", "speed=1"),
            ("Scripts/ExampleMod.json", "{}"),
        ];
        upload(&game, v1, false).unwrap();
        fs::write(game.root.join("Scripts/ExampleMod.ini"), "speed=9").unwrap();

        let r = upload(&game, &[("Scripts/ExampleMod.asi", "MZ v2")], true).unwrap();
        assert_eq!(r.kept_settings, ["Scripts/ExampleMod.ini"]);
        assert_eq!(read(&game, "Scripts/ExampleMod.ini"), "speed=9");
        // Unchanged settings that the update doesn't have are gone.
        assert!(!exists(&game, "Scripts/ExampleMod.json"));

        // The next update still sees that they were changed.
        let v3 = &[
            ("Scripts/ExampleMod.asi", "MZ v3"),
            ("Scripts/ExampleMod.ini", "speed=1"),
        ];
        let r = upload(&game, v3, true).unwrap();
        assert_eq!(r.kept_settings, ["Scripts/ExampleMod.ini"]);
        assert_eq!(read(&game, "Scripts/ExampleMod.ini"), "speed=9");

        // They're still the mod's.
        upload(&game, &[("Scripts/ExampleMod.asi", "MZ v4")], true).unwrap();
        delete(&game, "examplemod").unwrap();
        assert!(!exists(&game, "Scripts/ExampleMod.ini"));
    }

    #[test]
    fn settings_go_along_from_the_games_own_folder() {
        let (_tmp, game) = game();
        fs::write(game.root.join("Mod.asi"), "MZ by hand").unwrap();
        fs::write(game.root.join("Mod.ini"), "speed=9").unwrap();
        fs::write(game.root.join("Other.ini"), "other").unwrap();
        // Not in use: the .asi file was next to the other one.
        fs::create_dir_all(game.root.join("Scripts")).unwrap();
        fs::write(game.root.join("Scripts/Mod.ini"), "speed=5").unwrap();

        let r = upload(&game, &[("Mod.asi", "MZ v2"), ("Mod.ini", "speed=1")], true).unwrap();
        assert_eq!(r.kept_settings, ["Scripts/Mod.ini"]);
        assert_eq!(read(&game, "Scripts/Mod.asi"), "MZ v2");
        assert_eq!(read(&game, "Scripts/Mod.ini"), "speed=9");
        assert!(!exists(&game, "Mod.asi"));
        assert!(!exists(&game, "Mod.ini"));
        assert_eq!(read(&game, "Other.ini"), "other");
        let backup = fs::read_dir(game.backup_dir()).unwrap().next().unwrap();
        let backup = backup.unwrap().path();
        let backed_up = |rel: &str| fs::read_to_string(path_in(&backup, rel)).unwrap();
        assert_eq!(backed_up("Mod.ini"), "speed=9");
        assert_eq!(backed_up("Scripts/Mod.ini"), "speed=5");
        delete(&game, "mod").unwrap();
        assert!(!exists(&game, "Scripts/Mod.ini"));
    }

    #[test]
    fn changed_settings_go_along_to_another_folder() {
        for in_v2 in [true, false] {
            let (_tmp, game) = game();
            let v1 = &[
                ("plugins/Mod.asi", "MZ v1"),
                ("plugins/Mod.ini", "speed=1"),
                ("plugins/Mod.json", "{}"),
            ];
            upload(&game, v1, false).unwrap();
            fs::write(game.root.join("plugins/Mod.ini"), "speed=9").unwrap();

            let mut v2 = vec![("Mod.asi", "MZ v2"), ("Mod.json", "{2}")];
            if in_v2 {
                v2.push(("Mod.ini", "speed=1"));
            }
            let r = upload(&game, &v2, true).unwrap();
            assert_eq!(r.kept_settings, ["Scripts/Mod.ini"]);
            assert_eq!(read(&game, "Scripts/Mod.ini"), "speed=9");
            assert!(!exists(&game, "plugins/Mod.ini"));
            // Unchanged, so it's the new version's.
            assert_eq!(read(&game, "Scripts/Mod.json"), "{2}");

            // The next update still sees that they were changed.
            let v3 = &[("Mod.asi", "MZ v3"), ("Mod.ini", "speed=1")];
            let r = upload(&game, v3, true).unwrap();
            assert_eq!(r.kept_settings, ["Scripts/Mod.ini"]);
            assert_eq!(read(&game, "Scripts/Mod.ini"), "speed=9");
            delete(&game, "mod").unwrap();
            assert!(!exists(&game, "Scripts/Mod.ini"));
        }
    }

    #[test]
    fn settings_that_went_along_are_the_mods() {
        let (_tmp, game) = game();
        fs::write(game.root.join("Mod.asi"), "MZ by hand").unwrap();
        fs::write(game.root.join("Mod.ini"), "speed=9").unwrap();
        let r = upload(&game, &[("Mod.asi", "MZ v2")], true).unwrap();
        assert_eq!(r.kept_settings, ["Scripts/Mod.ini"]);
        // Updates keep them.
        let v3 = &[("Mod.asi", "MZ v3"), ("Mod.ini", "speed=1")];
        for files in [&v3[..1], &v3[..]] {
            let r = upload(&game, files, true).unwrap();
            assert_eq!(r.kept_settings, ["Scripts/Mod.ini"]);
            assert_eq!(read(&game, "Scripts/Mod.ini"), "speed=9");
        }
        delete(&game, "mod").unwrap();
        assert!(!exists(&game, "Scripts/Mod.ini"));
    }

    #[test]
    fn the_loaders_settings_dont_go_along() {
        for (asi, ini) in [("Global.asi", "global.ini"), ("dinput8.asi", "dinput8.ini")] {
            let (_tmp, game) = game();
            fs::write(game.root.join(asi), "MZ by hand").unwrap();
            fs::write(game.root.join(ini), "loader").unwrap();
            let r = upload(&game, &[(asi, "MZ v2")], true).unwrap();
            assert!(r.kept_settings.is_empty(), "{:?}", r.kept_settings);
            assert_eq!(read(&game, ini), "loader");
            assert!(!exists(&game, &format!("Scripts/{ini}")));
        }
    }

    #[test]
    fn settings_dont_go_along_over_another_mods() {
        let (_tmp, game) = game();
        let other = &[("Scripts/Other.asi", "MZ"), ("Scripts/Mod.ini", "theirs")];
        upload(&game, other, false).unwrap();
        fs::write(game.root.join("Mod.asi"), "MZ by hand").unwrap();
        fs::write(game.root.join("Mod.ini"), "speed=9").unwrap();
        let e = invalid(upload(&game, &[("Mod.asi", "MZ v2")], true));
        assert!(e.contains("part of the ASI mod Other"), "{e}");
        assert_eq!(read(&game, "Mod.asi"), "MZ by hand");
        assert_eq!(read(&game, "Mod.ini"), "speed=9");
        assert_eq!(read(&game, "Scripts/Mod.ini"), "theirs");
    }

    #[test]
    fn leaves_out_asi_files_in_folders_next_to_a_bare_one() {
        let (_tmp, game) = game();
        let files = &[
            ("Mod.asi", "MZ"),
            ("Mod/data.bin", "data"),
            ("Optional/Mod.asi", "MZ variant"),
            ("Extra/Other.asi", "MZ other"),
        ];
        let r = upload(&game, files, false).unwrap();
        assert_eq!(r.left_out, ["Extra/Other.asi", "Optional/Mod.asi"]);
        assert_eq!(read(&game, "Scripts/Mod.asi"), "MZ");
        assert!(exists(&game, "Scripts/Mod/data.bin"));
        assert!(!exists(&game, "Scripts/Optional"));
        assert!(!exists(&game, "Scripts/Extra"));
    }

    #[test]
    fn an_asi_too_deep_for_the_loader_is_a_problem() {
        let (_tmp, game) = game();
        upload(&game, &[("Scripts/a/b/Deep.asi", "MZ")], false).unwrap();
        let info = find(&game, "deep").unwrap().info();
        assert!(info.problem.unwrap().contains("too deep"));
        upload(&game, &[("Scripts/a/Fine.asi", "MZ")], false).unwrap();
        assert_eq!(find(&game, "fine").unwrap().info().problem, None);
    }

    #[test]
    fn keeps_settings_the_mod_wrote_itself() {
        let (_tmp, game) = game();
        upload(&game, &[("Scripts/ExampleMod.asi", "MZ v1")], false).unwrap();
        fs::write(game.root.join("Scripts/ExampleMod.ini"), "speed=9").unwrap();
        let v2 = &[
            ("Scripts/ExampleMod.asi", "MZ v2"),
            ("Scripts/ExampleMod.ini", "speed=1"),
        ];
        let r = upload(&game, v2, true).unwrap();
        assert_eq!(r.kept_settings, ["Scripts/ExampleMod.ini"]);
        assert_eq!(read(&game, "Scripts/ExampleMod.asi"), "MZ v2");
        assert_eq!(read(&game, "Scripts/ExampleMod.ini"), "speed=9");
        // They're the mod's now.
        delete(&game, "examplemod").unwrap();
        assert!(!exists(&game, "Scripts/ExampleMod.ini"));
    }

    #[test]
    fn settings_the_mod_wrote_are_its_even_if_the_zip_lacks_them() {
        let (_tmp, game) = game();
        let files = &[("M.asi", "MZ")];
        upload(&game, files, false).unwrap();
        fs::write(game.root.join("Scripts/M.ini"), "speed=9").unwrap();
        // Not named after the mod, so it isn't known whose it is.
        fs::write(game.root.join("Scripts/shared.ini"), "mine").unwrap();
        // Also on the update after that.
        for _ in 0..2 {
            let r = upload(&game, files, true).unwrap();
            assert_eq!(r.kept_settings, ["Scripts/M.ini"]);
            assert_eq!(read(&game, "Scripts/M.ini"), "speed=9");
        }
        // The old copy in the backup has them too.
        let backups = mods::subdirs(&game.backup_dir()).unwrap();
        assert_eq!(backups.len(), 2);
        for b in backups {
            let ini = game.backup_dir().join(b).join("Scripts/M.ini");
            assert_eq!(fs::read_to_string(ini).unwrap(), "speed=9");
        }
        delete(&game, "m").unwrap();
        assert!(!exists(&game, "Scripts/M.ini"));
        assert_eq!(read(&game, "Scripts/shared.ini"), "mine");
    }

    #[test]
    fn settings_left_there_are_a_new_mods_even_if_the_zip_lacks_them() {
        let (_tmp, game) = game();
        fs::create_dir_all(game.root.join("Scripts")).unwrap();
        fs::write(game.root.join("Scripts/M.ini"), "speed=9").unwrap();
        let r = upload(&game, &[("M.asi", "MZ")], false).unwrap();
        assert_eq!(r.kept_settings, ["Scripts/M.ini"]);
        assert!(!game.backup_dir().exists());
        delete(&game, "m").unwrap();
        assert!(!exists(&game, "Scripts/M.ini"));
    }

    #[test]
    fn another_mods_settings_stay_its_own() {
        let (_tmp, game) = game();
        let other = &[("Scripts/Other.asi", "MZ"), ("Scripts/M.ini", "theirs")];
        upload(&game, other, false).unwrap();
        for replace in [false, true] {
            let r = upload(&game, &[("M.asi", "MZ")], replace).unwrap();
            assert!(r.kept_settings.is_empty());
        }
        delete(&game, "m").unwrap();
        assert_eq!(read(&game, "Scripts/M.ini"), "theirs");
    }

    #[test]
    fn keeps_settings_left_from_a_mod_installed_by_hand() {
        let (_tmp, game) = game();
        fs::create_dir_all(game.root.join("Scripts")).unwrap();
        fs::write(game.root.join("Scripts/ExampleMod.asi"), "MZ by hand").unwrap();
        fs::write(game.root.join("Scripts/ExampleMod.ini"), "speed=9").unwrap();
        delete(&game, "examplemod").unwrap();
        assert!(exists(&game, "Scripts/ExampleMod.ini"));

        let r = upload(&game, MOD, false).unwrap();
        assert!(r.replaced.is_empty());
        assert_eq!(r.kept_settings, ["Scripts/ExampleMod.ini"]);
        assert_eq!(read(&game, "Scripts/ExampleMod.ini"), "speed=9");
        // Nothing was replaced, so there's no old copy.
        assert!(!game.backup_dir().exists());
    }

    #[test]
    fn never_overwrites_files_that_arent_the_mods() {
        let (_tmp, game) = game();
        fs::create_dir_all(game.root.join("Scripts")).unwrap();
        fs::write(game.root.join("Scripts/shared.ini"), "mine").unwrap();
        let e = invalid(upload(
            &game,
            &[("Example.asi", "MZ"), ("shared.ini", "theirs")],
            true,
        ));
        assert!(e.contains("Scripts/shared.ini is already"), "{e}");
        assert_eq!(read(&game, "Scripts/shared.ini"), "mine");
        assert!(!exists(&game, "Scripts/Example.asi"));
        assert!(list(&game).unwrap().is_empty());

        // Nor another mod's.
        upload(&game, MOD, false).unwrap();
        let e = invalid(upload(
            &game,
            &[
                ("Scripts/Other.asi", "MZ"),
                ("Scripts/ExampleMod/data.bin", "x"),
            ],
            true,
        ));
        assert!(e.contains("part of the ASI mod ExampleMod"), "{e}");
        assert_eq!(read(&game, "Scripts/ExampleMod/data.bin"), "data v1");
        assert!(!exists(&game, "Scripts/Other.asi"));
    }

    #[test]
    fn refuses_an_asi_next_to_a_plugin_folder() {
        let (_tmp, game) = game();
        for (files, folder) in [
            (
                [("Mod.asi", "MZ"), ("scripts/Mod.ini", "a=1")],
                "a scripts folder",
            ),
            (
                [("Mod.asi", "MZ"), ("plugins/Addon.asi", "MZ")],
                "a plugins folder",
            ),
            (
                [("Mod 1.0/Mod.asi", "MZ"), ("Mod 1.0/Scripts/a/b.asi", "MZ")],
                "a Scripts folder",
            ),
        ] {
            let e = invalid(upload(&game, &files, false));
            assert!(e.contains("Mod.asi next to"), "{e}");
            assert!(e.contains(folder), "{e}");
            assert!(list(&game).unwrap().is_empty());
            assert!(!exists(&game, "Scripts"));
        }

        // One that isn't next to the folder is just left out.
        let files = &[("Scripts/Mod.asi", "MZ"), ("optional/Mod.asi", "MZ")];
        let r = upload(&game, files, false).unwrap();
        assert_eq!(r.left_out, ["optional/Mod.asi"]);
        // The loader's settings are left out anyway, so they don't count.
        let files = &[("Other.asi", "MZ"), ("scripts/global.ini", "x")];
        let r = upload(&game, files, false).unwrap();
        assert_eq!(r.left_out, ["scripts/global.ini"]);
        assert!(exists(&game, "Scripts/Other.asi"));
    }

    #[test]
    fn refuses_two_files_for_one_place() {
        let (_tmp, game) = game();
        let e = invalid(upload(
            &game,
            &[("a/Scripts/X.asi", "MZ"), ("a/scripts/x.asi", "MZ")],
            false,
        ));
        assert!(e.contains("more than one file"), "{e}");
    }

    #[test]
    fn refuses_variants_in_separate_folders() {
        let (_tmp, game) = game();
        for (a, b) in [
            ("Fast/Scripts/ModFast.asi", "Slow/Scripts/ModSlow.asi"),
            ("Scripts/Mod.asi", "Optional/Scripts/ModAlt.asi"),
            ("a/Scripts/Mod.asi", "b/plugins/Mod.asi"),
        ] {
            let e = invalid(upload(&game, &[(a, "MZ"), (b, "MZ")], false));
            assert!(e.contains("different versions of the mod"), "{e}");
            assert!(e.contains(folder_of(a)) && e.contains(folder_of(b)), "{e}");
            assert!(list(&game).unwrap().is_empty());
            assert!(!exists(&game, "Scripts"));
        }
        // Next to each other they're one mod's.
        let files = &[("m/Scripts/A.asi", "MZ"), ("m/plugins/B.asi", "MZ")];
        upload(&game, files, false).unwrap();
        assert!(exists(&game, "Scripts/A.asi"));
        assert!(exists(&game, "plugins/B.asi"));
    }

    #[test]
    fn refuses_a_bare_variant_as_near_the_top_as_a_plugin_folder() {
        let (_tmp, game) = game();
        for (a, b) in [
            ("Mod.asi", "Optional/Scripts/Mod.asi"),
            ("Fast/Mod.asi", "Slow/Scripts/Mod.asi"),
            ("Slow/Mod.asi", "Fast/plugins/ModFast.asi"),
            ("m/Mod.asi", "m/Optional/Scripts/Mod.asi"),
        ] {
            let e = invalid(upload(&game, &[(a, "MZ"), (b, "MZ")], false));
            assert!(e.contains("different versions of the mod"), "{e}");
            assert!(e.contains(a) && e.contains(b), "{e}");
            assert!(list(&game).unwrap().is_empty());
            assert!(!exists(&game, "Scripts"));
        }
        // Further down it's just left out.
        for (a, b) in [
            ("optional/Mod.asi", "Scripts/Mod.asi"),
            ("m/optional/Mod2.asi", "m/Scripts/Mod2.asi"),
        ] {
            let r = upload(&game, &[(a, "MZ optional"), (b, "MZ")], false).unwrap();
            assert_eq!(r.left_out, [a]);
        }
        assert_eq!(read(&game, "Scripts/Mod.asi"), "MZ");
    }

    #[test]
    fn refuses_two_asi_files_of_the_same_name() {
        let (_tmp, game) = game();
        for (a, b) in [
            ("Scripts/Mod.asi", "Scripts/Optional/Mod.asi"),
            ("Scripts/Mod.asi", "plugins/mod.ASI"),
        ] {
            let e = invalid(upload(&game, &[(a, "MZ"), (b, "MZ")], false));
            assert!(e.contains("different versions of the mod"), "{e}");
            assert!(e.contains(a) && e.contains(b), "{e}");
            assert!(list(&game).unwrap().is_empty());
            assert!(!exists(&game, "Scripts"));
        }
    }

    #[test]
    fn leaves_out_plugin_folders_elsewhere_without_an_asi() {
        let (_tmp, game) = game();
        let files = &[
            ("Main/Scripts/Mod.asi", "MZ"),
            ("main/plugins/Mod.dat", "data"),
            ("Hard preset/Scripts/Mod.ini", "hard=1"),
            ("src/plugins/main.cpp", "int x;"),
        ];
        let mut r = upload(&game, files, false).unwrap();
        r.left_out.sort();
        assert_eq!(
            r.left_out,
            ["Hard preset/Scripts/Mod.ini", "src/plugins/main.cpp"]
        );
        assert!(exists(&game, "Scripts/Mod.asi"));
        assert!(!exists(&game, "Scripts/Mod.ini"));
        // Next to the .asi file's folder, whatever the case.
        assert!(exists(&game, "plugins/Mod.dat"));
        assert!(!exists(&game, "plugins/main.cpp"));
        delete(&game, "mod").unwrap();

        // An optional file for the same place doesn't stop the upload.
        let files = &[
            ("Scripts/Mod.asi", "MZ"),
            ("Scripts/Mod.ini", "hard=0"),
            ("Optional/Scripts/Mod.ini", "hard=1"),
        ];
        let r = upload(&game, files, false).unwrap();
        assert_eq!(r.left_out, ["Optional/Scripts/Mod.ini"]);
        assert_eq!(read(&game, "Scripts/Mod.ini"), "hard=0");
    }

    #[test]
    fn refuses_bare_variants_in_separate_folders() {
        let (_tmp, game) = game();
        for (a, b) in [
            ("Fast/Mod.asi", "Slow/Mod.asi"),
            ("2x/Bag2x.asi", "10x/Bag10x.asi"),
            ("m/Fast/Mod.asi", "m/Slow/Mod.asi"),
        ] {
            let e = invalid(upload(&game, &[(a, "MZ"), (b, "MZ")], false));
            assert!(e.contains("different versions of the mod"), "{e}");
            assert!(e.contains(a) && e.contains(b), "{e}");
            assert!(list(&game).unwrap().is_empty());
            assert!(!exists(&game, "Scripts"));
        }
        // Next to each other they're one mod's.
        let files = &[("m/A.asi", "MZ"), ("m/B.asi", "MZ")];
        upload(&game, files, false).unwrap();
        assert!(exists(&game, "Scripts/A.asi"));
        assert!(exists(&game, "Scripts/B.asi"));
    }

    #[test]
    fn keeps_settings_the_mod_wrote_in_its_own_folder() {
        for (v1, asi, ini) in [
            // With the .asi file.
            (
                &[("Scripts/Mod/Mod.asi", "MZ")][..],
                "Scripts/Mod/Mod.asi",
                "Scripts/Mod/config.ini",
            ),
            // Named after it.
            (
                &[("Scripts/Mod.asi", "MZ")],
                "Scripts/Mod.asi",
                "Scripts/Mod/sub/config.ini",
            ),
            // With another file of the old copy.
            (
                &[("Scripts/Mod.asi", "MZ"), ("Scripts/Data/a.bin", "x")],
                "Scripts/Mod.asi",
                "Scripts/Data/config.ini",
            ),
        ] {
            let (_tmp, game) = game();
            upload(&game, v1, false).unwrap();
            let path = path_in(&game.root, ini);
            create_parent(&path).unwrap();
            fs::write(&path, "speed=9").unwrap();
            let v2 = &[(asi, "MZ v2"), (ini, "speed=1")];
            let r = upload(&game, v2, true).unwrap();
            assert_eq!(r.kept_settings, [ini]);
            assert_eq!(read(&game, asi), "MZ v2");
            assert_eq!(read(&game, ini), "speed=9");
            let backups = mods::subdirs(&game.backup_dir()).unwrap();
            let old = game.backup_dir().join(&backups[0]);
            assert_eq!(fs::read_to_string(path_in(&old, ini)).unwrap(), "speed=9");
            // It's the mod's now.
            delete(&game, "mod").unwrap();
            assert!(!exists(&game, ini));
        }
    }

    #[test]
    fn keeps_settings_a_deleted_mod_left_in_its_own_folder() {
        for asi in ["Scripts/Mod/Mod.asi", "Scripts/Mod.asi"] {
            let (_tmp, game) = game();
            let ini = "Scripts/Mod/config.ini";
            upload(&game, &[(asi, "MZ")], false).unwrap();
            fs::create_dir_all(game.root.join("Scripts/Mod")).unwrap();
            fs::write(path_in(&game.root, ini), "speed=9").unwrap();
            delete(&game, "mod").unwrap();
            assert!(exists(&game, ini));
            let r = upload(&game, &[(asi, "MZ v2"), (ini, "speed=1")], false).unwrap();
            assert_eq!(r.kept_settings, [ini]);
            assert_eq!(read(&game, ini), "speed=9");
        }
    }

    #[test]
    fn settings_in_a_folder_another_mod_uses_are_refused() {
        for other in ["Scripts/Mod/Other.asi", "Scripts/Shared.asi"] {
            let (_tmp, game) = game();
            let folder = if other == "Scripts/Shared.asi" {
                "Scripts/Shared"
            } else {
                "Scripts/Mod"
            };
            let asi = format!("{folder}/Mod.asi");
            let ini = format!("{folder}/config.ini");
            upload(&game, &[(other, "MZ")], false).unwrap();
            upload(&game, &[(&asi, "MZ")], false).unwrap();
            fs::write(path_in(&game.root, &ini), "theirs").unwrap();
            let e = invalid(upload(&game, &[(&asi, "MZ v2"), (&ini, "x")], true));
            assert!(e.contains("config.ini is already"), "{e}");
            assert_eq!(read(&game, &ini), "theirs");
            assert_eq!(read(&game, &asi), "MZ");
        }

        // Nor is a file that isn't settings ever kept.
        let (_tmp, game) = game();
        let v1 = &[("Scripts/Mod/Mod.asi", "MZ")];
        upload(&game, v1, false).unwrap();
        fs::write(game.root.join("Scripts/Mod/data.bin"), "mine").unwrap();
        let v2 = &[v1[0], ("Scripts/Mod/data.bin", "x")];
        let e = invalid(upload(&game, v2, true));
        assert!(e.contains("data.bin is already"), "{e}");
        assert_eq!(read(&game, "Scripts/Mod/data.bin"), "mine");
    }

    #[test]
    fn a_missing_asi_is_a_problem() {
        let (_tmp, game) = game();
        upload(&game, MOD, false).unwrap();
        fs::remove_file(game.root.join("Scripts/ExampleMod.asi")).unwrap();
        let info = find(&game, "examplemod").unwrap().info();
        assert!(info.problem.unwrap().contains("missing"));
        assert!(!info.enabled);

        // Uploading it again brings it back, turned on.
        let r = upload(&game, MOD, true).unwrap();
        assert_eq!(r.replaced, ["ExampleMod"]);
        assert_eq!(read(&game, "Scripts/ExampleMod.asi"), "MZ v1");
        assert_eq!(summary(&game), [("examplemod".to_owned(), true)]);

        fs::remove_file(game.root.join("Scripts/ExampleMod.asi")).unwrap();
        delete(&game, "examplemod").unwrap();
        assert!(list(&game).unwrap().is_empty());
    }

    #[test]
    fn one_of_several_asi_files_missing_is_a_problem() {
        let (_tmp, game) = game();
        let files = &[("Scripts/Alpha.asi", "MZ a"), ("Scripts/Beta.asi", "MZ b")];
        upload(&game, files, false).unwrap();
        let problem = || find(&game, "alpha").unwrap().info().problem;
        // Being off isn't being missing.
        set_enabled(&game, "alpha", false).unwrap();
        assert_eq!(problem(), None);
        set_enabled(&game, "alpha", true).unwrap();

        fs::remove_file(game.root.join("Scripts/Beta.asi")).unwrap();
        let p = problem().unwrap();
        assert!(p.contains("Beta.asi is missing"), "{p}");
        upload(&game, files, true).unwrap();
        assert_eq!(problem(), None);
    }

    #[test]
    fn an_asi_thats_off_counts_even_if_another_is_missing() {
        let (_tmp, game) = game();
        let files = &[("Scripts/Alpha.asi", "MZ a"), ("Scripts/Beta.asi", "MZ b")];
        upload(&game, files, false).unwrap();
        set_enabled(&game, "alpha", false).unwrap();
        fs::remove_file(game.root.join("Scripts/Beta.asi.disabled")).unwrap();
        upload(&game, files, true).unwrap();
        assert!(exists(&game, "Scripts/Alpha.asi.disabled"));
        assert!(exists(&game, "Scripts/Beta.asi.disabled"));
        assert_eq!(summary(&game), [("alpha".to_owned(), false)]);
    }

    #[test]
    fn names_plugin_files() {
        assert_eq!(plugin_file("A.asi"), Some(("A.asi", true)));
        assert_eq!(plugin_file("A.ASI.Disabled"), Some(("A.ASI", false)));
        assert_eq!(plugin_file(".asi"), None);
        assert_eq!(plugin_file("A.asix"), None);
        assert_eq!(plugin_file("A.ini"), None);
        assert!(is_settings("Scripts/A.INI"));
        assert!(!is_settings("Scripts/A.dat"));
        let stems = HashSet::from(["a".to_owned()]);
        assert!(is_document("README.md", &stems));
        assert!(is_document("notes.txt", &stems));
        assert!(!is_document("A.txt", &stems));
        assert!(is_dll_or_program("version.dll"));
        assert!(!is_document("A.ini", &stems));
        assert!(!is_dll_or_program("A.ini"));
    }
}
