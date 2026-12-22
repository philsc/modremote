//! Greeneye mods: DLLs that the Greeneye Loader loads.
//!
//! The loader loads every folder in `<game>/greeneye/` with a `mod.json`
//! that doesn't say `"enabled": false`, which is how a mod is turned off:
//! no file moves, since a mod can have files in another mod's folder. HD
//! Map's pictures, for one, are in The Worst Map Mod's.
//!
//! What an upload installed is recorded in
//! `<game>/.modremote-greeneye/<id>.json`, so that deleting a mod deletes
//! its files in other folders too, but no other mod's in its own.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use modremote_core::{ExtraFiles, GreeneyeLoader, InstallResult, ModInfo, ModKind, valid_mod_id};
use serde::Deserialize;

use crate::files::{
    Existing, Record, RecordedFile, Records, Undo, backup_dir, create_parent, file_name, folder_of,
    is_settings, join, path_in, sha256_hex, walk,
};
use crate::greeneye;
use crate::install::{Host, InstallError};
use crate::mods::{self, Game};
use crate::saves;

const RECORDS: Records = Records(".modremote-greeneye");
/// The folder the loader loads mods from, in the game's folder and in zips.
const FOLDER: &str = "greeneye";
/// A folder in [`FOLDER`] that zips may have with help for Linux.
const LINUX_HELP: &str = "linux";
/// The folder in zips with settings pages for Kiln, another mod loader.
const KILN: &str = "kiln";
const MANIFEST: &str = "mod.json";

/// The fields of a Greeneye mod's `mod.json` that matter here.
#[derive(Clone, Debug, Deserialize)]
struct Manifest {
    id: Option<String>,
    name: Option<String>,
    version: Option<String>,
    description: Option<String>,
    author: Option<String>,
    dll: Option<String>,
    side: Option<String>,
}

impl Manifest {
    fn parse(text: &str) -> Result<Manifest> {
        Ok(serde_json::from_str(text.trim_start_matches('\u{feff}'))?)
    }

    fn read(dir: &Path) -> Result<Manifest> {
        let path = dir.join(MANIFEST);
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        Manifest::parse(&text).with_context(|| format!("parsing {}", path.display()))
    }

    fn id<'a>(&'a self, folder: &'a str) -> &'a str {
        self.id.as_deref().unwrap_or(folder)
    }

    fn name<'a>(&'a self, folder: &'a str) -> &'a str {
        self.name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| self.id(folder))
    }

    /// The DLL the loader loads from the mod's folder.
    fn dll(&self, folder: &str) -> String {
        self.dll
            .clone()
            .unwrap_or_else(|| format!("{}.dll", self.id(folder)))
    }

    /// Whether only a dedicated server loads the mod.
    fn is_for_servers(&self) -> bool {
        self.side.as_deref() == Some("server")
    }
}

/// Whether the mod in `dir` is for the Greeneye Loader. EML's mods have a
/// `mod.json` too, but no DLL.
pub fn is_greeneye(dir: &Path) -> bool {
    Manifest::read(dir)
        .is_ok_and(|m| m.dll.is_some() || (m.id.is_some() && has_file(dir, &m.dll(""))))
}

/// Whether `dir` has the file `rel`, in whatever case, as Wine looks for it.
fn has_file(dir: &Path, rel: &str) -> bool {
    path_in(dir, rel).is_file()
        || Existing::new(dir)
            .resolve(rel)
            .is_ok_and(|rel| path_in(dir, &rel).is_file())
}

/// The names of the files in `dir` in lower case; none if it can't be read.
fn names_in(dir: &Path) -> HashSet<String> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| !t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().to_ascii_lowercase())
        .collect()
}

/// The name of [`FOLDER`] in the game's folder, in the case it has there.
fn greeneye_folder(game: &Game) -> Result<String> {
    if game.root.join(FOLDER).is_dir() {
        return Ok(FOLDER.to_owned());
    }
    Ok(mods::subdirs(&game.root)?
        .into_iter()
        .find(|n| n.eq_ignore_ascii_case(FOLDER))
        .unwrap_or_else(|| FOLDER.to_owned()))
}

/// Where the value of `"enabled"` is in a `mod.json`, and what it is, if
/// it's `true` or `false`. This looks where the loader looks: at the first
/// `"enabled"` in the text.
fn enabled_value(text: &str) -> Option<(usize, bool)> {
    const KEY: &str = "\"enabled\"";
    let after = text.find(KEY)? + KEY.len();
    let value = after + text[after..].find(':')? + 1;
    let at = value + text[value..].find(|c: char| !matches!(c, ' ' | '\t' | '\r' | '\n'))?;
    if text[at..].starts_with("true") {
        Some((at, true))
    } else if text[at..].starts_with("false") {
        Some((at, false))
    } else {
        None
    }
}

/// Whether the loader loads a mod with this `mod.json`.
fn is_enabled(text: &str) -> bool {
    enabled_value(text).is_none_or(|(_, on)| on)
}

/// `text`, a `mod.json`, with the mod turned on or off and nothing else
/// changed.
fn with_enabled(text: &str, enable: bool) -> Result<String> {
    let new = match enabled_value(text) {
        Some((_, on)) if on == enable => return Ok(text.to_owned()),
        Some((at, on)) => {
            let end = at + on.to_string().len();
            format!("{}{enable}{}", &text[..at], &text[end..])
        }
        None if enable => return Ok(text.to_owned()),
        None => {
            let open = text.find('{').context("mod.json has no {")? + 1;
            let comma = if text[open..].trim_start().starts_with('}') {
                ""
            } else {
                ","
            };
            format!(
                "{}\n  \"enabled\": {enable}{comma}{}",
                &text[..open],
                &text[open..]
            )
        }
    };
    if Manifest::parse(&new).is_err() || is_enabled(&new) != enable {
        bail!("mod.json couldn't be changed");
    }
    Ok(new)
}

/// An installed Greeneye mod.
#[derive(Debug)]
pub struct GreeneyeMod {
    /// Its folder's name in lower case.
    pub id: String,
    /// Its folder's name.
    folder: String,
    /// Its folder's path in the game's folder.
    dir: String,
    /// Its `mod.json`, or why that can't be read.
    manifest: Result<Manifest>,
    enabled: bool,
    record: Option<Record>,
}

impl GreeneyeMod {
    fn name(&self) -> &str {
        match &self.manifest {
            Ok(m) => m.name(&self.folder),
            Err(_) => &self.folder,
        }
    }

    fn path(&self, game: &Game) -> PathBuf {
        path_in(&game.root, &self.dir)
    }

    fn recorded(&self) -> impl Iterator<Item = &RecordedFile> {
        self.record.iter().flat_map(|r| &r.files)
    }

    fn problem(&self, game: &Game) -> Option<String> {
        let shown = |rel: &str| rel.replace('/', std::path::MAIN_SEPARATOR_STR);
        let m = match &self.manifest {
            Ok(m) => m,
            Err(_) if !self.path(game).join(MANIFEST).exists() => {
                return Some("its mod.json is missing; upload the mod again".to_owned());
            }
            Err(e) => return Some(format!("{e:#}")),
        };
        if m.is_for_servers() {
            return Some("it's for dedicated servers, so the game doesn't load it".to_owned());
        }
        let dll = m.dll(&self.folder);
        if !has_file(&self.path(game), &dll) {
            return Some(format!("{dll} is missing; upload the mod again"));
        }
        // Its own folder can have thousands of files, which would be a lot
        // to look for on every poll. In other folders, reading each folder
        // once is much cheaper than looking for each file.
        let mut there: HashMap<&str, HashSet<String>> = HashMap::new();
        self.recorded()
            .map(|f| f.path.as_str())
            .filter(|rel| !is_in_folder(rel, &self.id))
            .find(|rel| {
                let folder = folder_of(rel);
                !there
                    .entry(folder)
                    .or_insert_with(|| names_in(&path_in(&game.root, folder)))
                    .contains(&file_name(rel).to_ascii_lowercase())
            })
            .map(|rel| format!("{} is missing; upload the mod again", shown(rel)))
    }

    pub fn info(&self, game: &Game) -> ModInfo {
        let m = self.manifest.as_ref().ok();
        ModInfo {
            kind: ModKind::Greeneye,
            folder: self.id.clone(),
            id: m.and_then(|m| m.id.clone()),
            name: self.name().to_owned(),
            version: m.and_then(|m| m.version.clone()),
            description: m.and_then(|m| m.description.clone()),
            authors: m.and_then(|m| m.author.clone()).into_iter().collect(),
            enabled: self.enabled,
            problem: self.problem(game),
        }
    }
}

/// Whether `rel`, a path in the game's folder, is in the folder of the mod
/// `id`.
fn is_in_folder(rel: &str, id: &str) -> bool {
    let mut parts = rel.split('/');
    parts
        .next()
        .is_some_and(|top| top.eq_ignore_ascii_case(FOLDER))
        && parts.next().is_some_and(|f| f.eq_ignore_ascii_case(id))
        && parts.next().is_some()
}

/// Every Greeneye mod: each folder with a `mod.json`, and those uploads
/// installed that have lost theirs, sorted by id. A folder without either
/// isn't a mod: it may have only another mod's files.
pub fn list(game: &Game) -> Result<Vec<GreeneyeMod>> {
    let top = greeneye_folder(game)?;
    let root = game.root.join(&top);
    let folders = mods::subdirs(&root)?;
    let mut records: HashMap<String, Record> = RECORDS.list(game)?.into_iter().collect();
    let mut found = Vec::new();
    for folder in &folders {
        let dir = root.join(folder);
        if !dir.join(MANIFEST).is_file() {
            continue;
        }
        let id = folder.to_ascii_lowercase();
        found.push(GreeneyeMod {
            enabled: fs::read_to_string(dir.join(MANIFEST)).is_ok_and(|t| is_enabled(&t)),
            manifest: Manifest::read(&dir),
            record: records.remove(&id),
            id,
            dir: join(&top, folder),
            folder: folder.clone(),
        });
    }
    for (id, record) in records {
        let folder = folders
            .iter()
            .find(|f| f.eq_ignore_ascii_case(&id))
            .unwrap_or(&id)
            .clone();
        found.push(GreeneyeMod {
            dir: join(&top, &folder),
            folder,
            id,
            manifest: Err(anyhow!("there is no mod.json")),
            enabled: false,
            record: Some(record),
        });
    }
    found.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(found)
}

/// The Greeneye mod `id`.
pub fn find(game: &Game, id: &str) -> Result<GreeneyeMod> {
    list(game)?
        .into_iter()
        .find(|m| m.id == id)
        .ok_or_else(|| anyhow!("there is no Greeneye mod {id:?}"))
}

/// Turns the mod on or off in its `mod.json`.
pub fn set_enabled(game: &Game, id: &str, enable: bool) -> Result<()> {
    let path = find(game, id)?.path(game).join(MANIFEST);
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let new = with_enabled(&text, enable).with_context(|| format!("in {}", path.display()))?;
    if new == text {
        return Ok(());
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, new).with_context(|| format!("writing {}", tmp.display()))?;
    mods::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
}

/// The files that records of other mods than `ids` list, by their paths in
/// lower case, with each mod's id and the file's hash.
fn files_of_others(game: &Game, ids: &[&str]) -> Result<HashMap<String, (String, String)>> {
    let mut files = HashMap::new();
    for (id, record) in RECORDS.list(game)? {
        if ids.contains(&id.as_str()) {
            continue;
        }
        for f in record.files {
            files.insert(f.path.to_ascii_lowercase(), (id.clone(), f.sha256));
        }
    }
    Ok(files)
}

/// The files in the mod's own folder, by their paths in the game's folder.
fn own_files(game: &Game, m: &GreeneyeMod) -> Result<Vec<String>> {
    let dir = m.path(game);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    Ok(walk(&dir)?
        .iter()
        .map(|parts| join(&m.dir, &parts.join("/")))
        .collect())
}

/// What deleting the mod deletes that no upload is known to have installed:
/// files in its folder, and those of its files that were there before it or
/// have changed since, e.g. because another mod was extracted over them.
/// Settings in its folder, `mod.json` among them, change in normal use, so
/// changed ones aren't listed.
pub fn extra_files(game: &Game, id: &str) -> Result<ExtraFiles> {
    let m = find(game, id)?;
    let others = files_of_others(game, &[id])?;
    let changed =
        |rel: &str, hash: &str| !sha256_hex(&path_in(&game.root, rel)).is_ok_and(|now| now == hash);
    let installed: HashMap<String, &str> = m
        .recorded()
        .filter(|f| !f.already_there)
        .map(|f| (f.path.to_ascii_lowercase(), f.sha256.as_str()))
        .collect();
    let in_folder = own_files(game, &m)?.into_iter().filter(|rel| {
        installed
            .get(&rel.to_ascii_lowercase())
            .is_none_or(|hash| !is_settings(rel) && changed(rel, hash))
    });
    let elsewhere = m
        .recorded()
        .filter(|f| !is_in_folder(&f.path, id))
        .filter(|f| {
            path_in(&game.root, &f.path).is_file()
                && (f.already_there || changed(&f.path, &f.sha256))
        })
        .map(|f| f.path.clone());
    let mut files: Vec<(u64, String)> = in_folder
        .chain(elsewhere)
        .filter(|rel| !others.contains_key(&rel.to_ascii_lowercase()))
        .map(|rel| {
            let size = fs::metadata(path_in(&game.root, &rel)).map_or(0, |m| m.len());
            (size, rel)
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(ExtraFiles {
        files: files.into_iter().map(|(_, rel)| rel).collect(),
    })
}

/// Removes the folder `rel` in the game's folder and those it's in, as long
/// as they are empty, up to [`FOLDER`].
fn remove_empty(game: &Game, rel: &str) {
    let mut folder = rel;
    while folder.contains('/') && fs::remove_dir(path_in(&game.root, folder)).is_ok() {
        folder = folder_of(folder);
    }
}

/// Deletes the mod's folder and its files in others, but not files in them
/// that other mods' records list. As with [`Game::delete`], they are first
/// moved out of the way, `mod.json` first, so that a delete that stops
/// partway doesn't leave half a mod for the loader. The record goes last:
/// until then the mod is still listed and can be deleted again.
pub fn delete(game: &Game, id: &str) -> Result<()> {
    let m = find(game, id)?;
    let others = files_of_others(game, &[id])?;
    let staging_root = game.staging_dir();
    fs::create_dir_all(&staging_root)
        .with_context(|| format!("creating {}", staging_root.display()))?;
    let trash = tempfile::Builder::new()
        .prefix("delete-")
        .tempdir_in(&staging_root)
        .context("creating a folder to delete from")?;
    let moved = (|| -> Result<()> {
        let discard = |from: &Path, name: &str| {
            mods::rename(from, &trash.path().join(name))
                .with_context(|| format!("moving {} out of the way", from.display()))
        };
        let dir = m.path(game);
        let mut files = own_files(game, &m)?;
        if files
            .iter()
            .any(|rel| others.contains_key(&rel.to_ascii_lowercase()))
        {
            let manifest = join(&m.dir, MANIFEST);
            files.sort_by_key(|rel| *rel != manifest);
        } else {
            if dir.is_dir() {
                discard(&dir, "folder")?;
            }
            files.clear();
        }
        files.extend(
            m.recorded()
                .filter(|f| !is_in_folder(&f.path, id))
                .map(|f| f.path.clone()),
        );
        for (i, rel) in files.iter().enumerate() {
            let path = path_in(&game.root, rel);
            if others.contains_key(&rel.to_ascii_lowercase()) || !path.is_file() {
                continue;
            }
            discard(&path, &i.to_string())?;
            remove_empty(game, folder_of(rel));
        }
        RECORDS.remove(game, id)
    })();
    if let Err(e) = trash.close() {
        crate::log::info(format!("deleting {id}: {e:#}"));
    }
    let _ = fs::remove_dir(&staging_root);
    moved
}

/// A mod in a zip.
struct ZipMod {
    /// Its folder's name in [`FOLDER`].
    id: String,
    manifest: Manifest,
    /// Each file, where it was extracted to, and where it goes, as a path in
    /// the game's folder.
    files: Vec<(PathBuf, String)>,
}

impl ZipMod {
    fn name(&self) -> &str {
        self.manifest.name(&self.id)
    }
}

/// A zip with Greeneye mods, extracted into a folder.
pub struct Zip {
    mods: Vec<ZipMod>,
    /// The newest loader next to its `greeneye` folder, and its version.
    loader: Option<(PathBuf, String)>,
    left_out: Vec<String>,
}

fn invalid(message: String) -> InstallError {
    InstallError::Invalid(anyhow!(message))
}

/// What a zip extracted into `staging` installs, or `None` if it has no
/// Greeneye mod.
///
/// The mods are the folders with a `mod.json` in the zip's `greeneye`
/// folder, which may itself be in another folder. The other folders there
/// go along, e.g. HD Map's pictures. A zip without one, of just the mod's
/// own folder or what's in it, works too. The rest is left out: the zips
/// come with help files and with settings pages for Kiln.
pub fn read_zip(staging: &Path) -> Result<Option<Zip>, InstallError> {
    let all = walk(staging)?;
    let is_mod = |parts: &&Vec<String>| {
        parts
            .last()
            .is_some_and(|n| n.eq_ignore_ascii_case(MANIFEST))
            && is_greeneye(&path_in(staging, &parts[..parts.len() - 1].join("/")))
    };
    // The folders of the mods.
    let found: Vec<&[String]> = all
        .iter()
        .filter(is_mod)
        .map(|parts| &parts[..parts.len() - 1])
        .collect();
    let in_greeneye =
        |dir: &&[String]| dir.len() >= 2 && dir[dir.len() - 2].eq_ignore_ascii_case(FOLDER);
    let laid_out: Vec<&[String]> = found.iter().copied().filter(in_greeneye).collect();

    let mut mods: Vec<ZipMod> = Vec::new();
    let mut add = |dir: &[String], id: String| -> Result<(), InstallError> {
        let manifest =
            Manifest::read(&path_in(staging, &dir.join("/"))).map_err(InstallError::Invalid)?;
        let name = manifest.name(&id).to_owned();
        if !valid_mod_id(&id) || id == LINUX_HELP {
            return Err(invalid(format!("{id:?} in the zip isn't a valid mod id")));
        }
        if manifest.is_for_servers() {
            return Err(invalid(format!(
                "{name} in the zip is for dedicated servers, and the game wouldn't load it. If the mod's page has another download, for the game, upload that one instead"
            )));
        }
        let same = mods
            .iter()
            .any(|m| m.id == id || m.manifest.id(&m.id) == manifest.id(&id));
        if same {
            return Err(invalid(format!(
                "the zip has two mods with the id {:?}",
                manifest.id(&id)
            )));
        }
        mods.push(ZipMod {
            id,
            manifest,
            files: Vec::new(),
        });
        Ok(())
    };
    // The id of a mod whose folder isn't in a `greeneye` folder. In lower
    // case like the names of those that are, as the loader's ids can have
    // capitals.
    let own_id = |manifest: &Manifest, dir: &[String]| {
        let id = manifest.id.as_ref().or(dir.last());
        id.map(|id| id.to_ascii_lowercase()).unwrap_or_default()
    };
    // What the loader and the `greeneye` folder are in.
    let base: &[String] = if let Some(first) = laid_out.first() {
        let base = &first[..first.len() - 2];
        for dir in &laid_out {
            if !dir[..dir.len() - 2]
                .join("/")
                .eq_ignore_ascii_case(&base.join("/"))
            {
                return Err(invalid(format!(
                    "the zip has a greeneye folder in more than one place, for {} and {}, which may be variants of a mod; upload a zip with just one of them",
                    first.join("/"),
                    dir.join("/")
                )));
            }
            add(dir, dir[dir.len() - 1].to_ascii_lowercase())?;
        }
        base
    } else {
        for dir in &found {
            if !found
                .iter()
                .any(|d| d.len() < dir.len() && dir.starts_with(d))
            {
                let manifest = Manifest::read(&path_in(staging, &dir.join("/")))
                    .map_err(InstallError::Invalid)?;
                add(dir, own_id(&manifest, dir))?;
            }
        }
        &[]
    };
    if mods.is_empty() {
        return Ok(None);
    }

    let mut left_out: Vec<String> = Vec::new();
    let mut loader: Option<(PathBuf, String)> = None;
    let mut seen = HashSet::new();
    let base_text = base.join("/");
    for parts in &all {
        let src = path_in(staging, &parts.join("/"));
        let rest = (parts.len() > base.len()
            && parts[..base.len()]
                .join("/")
                .eq_ignore_ascii_case(&base_text))
        .then(|| &parts[base.len()..]);
        // Which mod's it is, and where it goes.
        let place = match rest {
            Some([top, folder, inner @ ..])
                if !laid_out.is_empty()
                    && top.eq_ignore_ascii_case(FOLDER)
                    && !inner.is_empty()
                    && !folder.eq_ignore_ascii_case(LINUX_HELP) =>
            {
                let own = mods.iter().position(|m| m.id.eq_ignore_ascii_case(folder));
                let folder = own.map_or(folder.as_str(), |i| &mods[i].id);
                let rel = join(&join(FOLDER, folder), &inner.join("/"));
                match own {
                    Some(i) => Some((i, rel)),
                    None if mods.len() == 1 => Some((0, rel)),
                    None => {
                        return Err(invalid(format!(
                            "the zip has more than one mod, and it isn't clear which of them {} belongs to",
                            parts.join("/")
                        )));
                    }
                }
            }
            _ if laid_out.is_empty() => found
                .iter()
                .filter(|dir| parts.starts_with(dir))
                .min_by_key(|dir| dir.len())
                .and_then(|dir| {
                    let manifest = Manifest::read(&path_in(staging, &dir.join("/"))).ok()?;
                    let id = own_id(&manifest, dir);
                    let i = mods.iter().position(|m| m.id == id)?;
                    let inner = parts[dir.len()..].join("/");
                    Some((i, join(&join(FOLDER, &id), &inner)))
                }),
            _ => None,
        };
        let is_loader_name =
            |name: &str| greeneye::NAMES.iter().any(|n| n.eq_ignore_ascii_case(name));
        if let Some([name]) = rest
            && is_loader_name(name)
            && let Some(version) = greeneye::loader_version(&src)?
        {
            let is_newer = loader
                .as_ref()
                .is_none_or(|(_, v)| greeneye::compare(&version, v).is_gt());
            if is_newer {
                loader = Some((src, version));
            }
            continue;
        }
        if let Some((i, rel)) = place {
            if !seen.insert(rel.to_ascii_lowercase()) {
                return Err(invalid(format!("the zip has more than one file for {rel}")));
            }
            mods[i].files.push((src, rel));
            continue;
        }
        // Kiln's pages are many files that belong together.
        let shown = match rest {
            Some([top, _, ..]) if top.eq_ignore_ascii_case(KILN) => {
                format!("{}/", join(&base_text, top))
            }
            _ => parts.join("/"),
        };
        if !left_out.contains(&shown) {
            left_out.push(shown);
        }
    }
    for m in &mods {
        let dll = join(&join(FOLDER, &m.id), &m.manifest.dll(&m.id));
        if !m
            .files
            .iter()
            .any(|(_, rel)| rel.eq_ignore_ascii_case(&dll))
        {
            return Err(invalid(format!(
                "{} in the zip has no {}, so it wouldn't load",
                m.name(),
                m.manifest.dll(&m.id)
            )));
        }
    }
    Ok(Some(Zip {
        mods,
        loader,
        left_out,
    }))
}

/// What installing one mod changes in the game's folder.
#[derive(Default)]
struct Plan {
    /// The new files that go in place, as in [`ZipMod::files`].
    place: Vec<(PathBuf, String)>,
    /// The old files that go to `mods-backup/`.
    remove: Vec<String>,
    /// The changed settings that stay.
    kept: Vec<String>,
    /// Those of `remove` that may not have been the mod's.
    taken_over: Vec<String>,
    record: Record,
}

/// Works out what installing `new` over `old` changes. Files that are the
/// same stay in place, which for HD Map's 400 MB of pictures matters, and
/// so do settings that were changed. Files that other mods' records list
/// (`others`, see [`files_of_others`]) or that may be another mod's are
/// never changed, except to repair one that the zip and the other mod's
/// record have the same version of. Files that another mod in the zip has
/// now (`in_zip` has the paths of all its files, in lower case) are left to
/// that mod's plan. `olds` has the old versions of all the zip's mods, whose
/// records tell whether settings that moved from one to another were changed.
fn plan(
    game: &Game,
    new: &ZipMod,
    old: Option<&GreeneyeMod>,
    others: &HashMap<String, (String, String)>,
    in_zip: &HashSet<String>,
    olds: &[(Option<&GreeneyeMod>, Option<bool>)],
    enable: Option<bool>,
) -> Result<Plan, InstallError> {
    let mut plan = Plan::default();
    let manifest = join(&join(FOLDER, &new.id), MANIFEST);
    let recorded: HashMap<String, &str> = old
        .iter()
        .flat_map(|m| m.recorded())
        .map(|f| (f.path.to_ascii_lowercase(), f.sha256.as_str()))
        .collect();
    let by_hand = old.is_some_and(|m| m.record.is_none());
    // The files that uploads put there, for any mod.
    let uploaded: HashSet<String> = RECORDS
        .list(game)?
        .into_iter()
        .flat_map(|(_, record)| record.files)
        .filter(|f| !f.already_there)
        .map(|f| f.path.to_ascii_lowercase())
        .collect();
    for (src, rel) in &new.files {
        let key = rel.to_ascii_lowercase();
        let is_manifest = rel.eq_ignore_ascii_case(&manifest);
        let mut hash = sha256_hex(src)?;
        let zip_hash = hash.clone();
        if is_manifest && let Some(enable) = enable {
            let text = fs::read_to_string(src).context("reading the zip's mod.json")?;
            let text = with_enabled(&text, enable).map_err(InstallError::Invalid)?;
            fs::write(src, text).context("changing the zip's mod.json")?;
            hash = sha256_hex(src)?;
        }
        let dest = path_in(&game.root, rel);
        if dest.is_dir() {
            return Err(invalid(format!(
                "the game's folder has a folder where the mod's file {rel} goes"
            )));
        }
        let there = dest.is_file();
        let now = if there {
            sha256_hex(&dest)?
        } else {
            String::new()
        };
        let same = there && now == hash;
        let in_folder = is_in_folder(rel, &new.id);
        // Whether it's still as an upload put it there.
        let unchanged = match recorded.get(&key) {
            Some(hash) => now == **hash,
            None => olds
                .iter()
                .filter_map(|(m, _)| *m)
                .flat_map(GreeneyeMod::recorded)
                .any(|f| f.path.eq_ignore_ascii_case(rel) && f.sha256 == now),
        };
        // Nearly everything in the folder of a mod installed by hand is its
        // own, so only its files elsewhere count as maybe another mod's.
        let maybe_anothers = there && !uploaded.contains(&key) && !(by_hand && in_folder);
        let at = plan.record.files.len();
        plan.record.files.push(RecordedFile {
            path: rel.clone(),
            sha256: zip_hash,
            // Or another mod with the same file was extracted over the old
            // version's, unless it's as another mod's upload put it there.
            already_there: maybe_anothers
                || (same
                    && !unchanged
                    && !in_folder
                    && others.get(&key).is_none_or(|(_, hash)| *hash != now)),
        });
        // Two mods can come with the same file.
        let shared = others.get(&key);
        if let Some((other, other_hash)) = shared
            && !same
            && *other_hash != hash
        {
            return Err(invalid(format!(
                "{rel} is part of the Greeneye mod {other}, and the zip has a different one, so nothing was installed; delete {other} first to install this mod"
            )));
        }
        if same {
            continue;
        }
        if !there {
            plan.place.push((src.clone(), rel.clone()));
            continue;
        }
        let is_own = in_folder || recorded.contains_key(&key) || shared.is_some();
        if is_own && is_settings(rel) && !is_manifest && !unchanged {
            plan.kept.push(rel.clone());
            continue;
        }
        // Which files of a mod installed by hand are its isn't known.
        if !is_own && !by_hand {
            return Err(invalid(format!(
                "{rel} is already in the game's folder and isn't known to be part of this mod, so it's left alone and nothing was installed"
            )));
        }
        // A shared file that is neither mod's version is damaged, or from
        // another mod that was installed by hand. So is one that changed
        // since it was uploaded, except for mod.json, which turning the mod
        // off changes.
        let changed = !unchanged && !is_manifest && !(by_hand && in_folder);
        if maybe_anothers || shared.is_some() || changed {
            plan.taken_over.push(rel.clone());
        }
        plan.record.files[at].already_there = false;
        plan.remove.push(rel.clone());
        plan.place.push((src.clone(), rel.clone()));
    }
    // What the old version had and the new one doesn't. Files the mod wrote
    // aren't recorded, so they stay. So do files that were there before the
    // mod or have changed since, as another mod installed by hand may need
    // them. At worst that leaves an unused file behind.
    for f in old.iter().flat_map(|m| m.recorded()) {
        let key = f.path.to_ascii_lowercase();
        let path = path_in(&game.root, &f.path);
        if in_zip.contains(&key) || others.contains_key(&key) || !path.is_file() {
            continue;
        }
        let changed = sha256_hex(&path)? != f.sha256;
        if changed && is_settings(&f.path) {
            plan.kept.push(f.path.clone());
            plan.record.files.push(f.clone());
        } else if !changed && !f.already_there {
            plan.remove.push(f.path.clone());
        }
    }
    Ok(plan)
}

/// Points the files of `new` at the folders and files that are already in
/// the game's folder, in whatever case those are. Otherwise, on Linux, the
/// mod would get a second copy next to the old one.
fn use_existing(
    existing: &mut Existing,
    new: &mut ZipMod,
    old: Option<&GreeneyeMod>,
) -> Result<()> {
    for (_, rel) in &mut new.files {
        let own = old.filter(|_| is_in_folder(rel, &new.id));
        if let Some(m) = own
            && let Some(inner) = rel.splitn(3, '/').nth(2)
        {
            *rel = join(&m.dir, inner);
        }
        let folder = folder_of(rel);
        // The loader's own name for it, which `list` looks for.
        *rel = if rel[folder.len()..].eq_ignore_ascii_case("/mod.json") {
            join(&existing.resolve(folder)?, MANIFEST)
        } else {
            existing.resolve(rel)?
        };
    }
    Ok(())
}

/// The copies of a mod in `mods/` and `mods-disabled/`, and whether each is
/// enabled. The Greeneye Loader doesn't load them, and neither does EML:
/// Mod Remote put them there before it knew Greeneye mods.
fn misplaced(game: &Game, m: &ZipMod) -> Result<Vec<(PathBuf, bool)>> {
    let mut copies = Vec::new();
    for (dir, enabled) in [(game.enabled_dir(), true), (game.disabled_dir(), false)] {
        for folder in mods::subdirs(&dir)? {
            let path = dir.join(&folder);
            let is_same =
                Manifest::read(&path).is_ok_and(|o| o.id(&folder) == m.manifest.id(&m.id));
            if is_same && is_greeneye(&path) {
                copies.push((path, enabled));
            }
        }
    }
    Ok(copies)
}

/// The loader in the zip that is going to be installed.
struct NewLoader {
    src: PathBuf,
    version: String,
    /// Its name in the game's folder. An older loader there is replaced
    /// under the name it has.
    file: String,
}

/// Which loader to install: the zip's, unless there's one that is as new.
fn new_loader(
    game: &Game,
    zip: Option<(PathBuf, String)>,
    windows: bool,
) -> Result<Option<NewLoader>, InstallError> {
    let Some((src, version)) = zip else {
        return Ok(None);
    };
    let file = match greeneye::find_now(game, windows)? {
        GreeneyeLoader::Installed {
            version: old, file, ..
        } => {
            if greeneye::compare(&version, &old).is_le() {
                return Ok(None);
            }
            file
        }
        GreeneyeLoader::Missing => greeneye::install_name(windows).to_owned(),
        GreeneyeLoader::Taken { file } => {
            return Err(invalid(format!(
                "the mod needs the Greeneye Loader as {file}, but the game's folder has another tool's {file}, {}. It's left alone and nothing was installed",
                if windows {
                    "which isn't the Greeneye Loader"
                } else {
                    "e.g. the Ultimate ASI Loader's or EML's"
                }
            )));
        }
        GreeneyeLoader::Unknown => {
            return Err(anyhow!("couldn't tell which Greeneye Loader is installed").into());
        }
    };
    Ok(Some(NewLoader { src, version, file }))
}

/// Installs the mods in `zip`. One that is already installed is refused
/// unless `replace`, in which case what changes goes to `mods-backup/`, and
/// it stays on or off as it was. The zip's loader is installed too if
/// there's none or an older one, after the save games are backed up.
/// Another tool's DLL in its place is left alone, and refuses the upload.
pub fn install(
    game: &Game,
    mut zip: Zip,
    replace: bool,
    host: &Host,
) -> Result<InstallResult, InstallError> {
    let installed = list(game)?;
    let mut conflicts = Vec::new();
    let mut misplaced_copies = Vec::new();
    // The old copy of each mod, and whether the new one is to be on, if
    // there's an old one to go by.
    let mut olds = Vec::new();
    for m in &zip.mods {
        let same_id = |o: &&GreeneyeMod| {
            o.id != m.id
                && o.manifest
                    .as_ref()
                    .is_ok_and(|x| x.id(&o.folder) == m.manifest.id(&m.id))
        };
        if let Some(o) = installed.iter().find(same_id) {
            return Err(invalid(format!(
                "{} is already installed in another folder, {}, so nothing was installed; delete that one first",
                m.name(),
                o.dir
            )));
        }
        let old = installed.iter().find(|o| o.id == m.id);
        let copies = misplaced(game, m)?;
        let enable = match old {
            // Without a mod.json, nobody turned it off.
            Some(o) => Some(o.enabled || o.manifest.is_err()),
            None if copies.is_empty() => None,
            None => Some(copies.iter().any(|(_, on)| *on)),
        };
        if old.is_some() || !copies.is_empty() {
            conflicts.push(m.name().to_owned());
        }
        misplaced_copies.extend(copies.into_iter().map(|(path, _)| path));
        olds.push((old, enable));
    }
    if !conflicts.is_empty() && !replace {
        return Err(InstallError::Conflicts {
            ids: conflicts,
            removes: Vec::new(),
        });
    }
    let mut existing = Existing::new(&game.root);
    for (m, (old, _)) in zip.mods.iter_mut().zip(&olds) {
        use_existing(&mut existing, m, *old)?;
    }
    let in_zip: HashSet<String> = zip
        .mods
        .iter()
        .flat_map(|m| &m.files)
        .map(|(_, rel)| rel.to_ascii_lowercase())
        .collect();
    let ids: Vec<&str> = zip.mods.iter().map(|m| m.id.as_str()).collect();
    let others = files_of_others(game, &ids)?;
    let mut plans = Vec::new();
    for (m, (old, enable)) in zip.mods.iter().zip(&olds) {
        plans.push(plan(game, m, *old, &others, &in_zip, &olds, *enable)?);
    }
    let loader = new_loader(game, zip.loader, host.windows)?;

    // As for the other loaders, before anything changes.
    let saves_backup = match &loader {
        Some(_) => back_up_saves(host)?,
        None => None,
    };
    let mut undo = Undo::new(RECORDS);
    let step = (|| -> Result<()> {
        let mut backup: Option<PathBuf> = None;
        let mut move_away = |undo: &mut Undo, from: PathBuf, rel: &str| -> Result<()> {
            let dir = match &backup {
                Some(dir) => dir.clone(),
                None => backup.insert(backup_dir(game, "greeneye", ids[0])?).clone(),
            };
            let to = path_in(&dir, rel);
            create_parent(&to)?;
            mods::rename(&from, &to)
                .with_context(|| format!("moving {} to {}", from.display(), to.display()))?;
            undo.moved.push((from, to));
            Ok(())
        };
        for path in misplaced_copies {
            let rel: Vec<_> = path
                .strip_prefix(&game.root)
                .unwrap_or(&path)
                .iter()
                .map(|p| p.to_string_lossy())
                .collect();
            let rel = rel.join("/");
            move_away(&mut undo, path, &rel)?;
        }
        // Two mods' records can list the same file, so it may be in two
        // plans. If one of them keeps it, it stays.
        let mut done: HashSet<String> = plans
            .iter()
            .flat_map(|p| &p.kept)
            .map(|rel| rel.to_ascii_lowercase())
            .collect();
        for rel in plans.iter().flat_map(|p| &p.remove) {
            if done.insert(rel.to_ascii_lowercase()) {
                move_away(&mut undo, path_in(&game.root, rel), rel)?;
            }
        }
        if let Some(l) = &loader {
            let path = game.root.join(&l.file);
            if path.exists() {
                move_away(&mut undo, path, &l.file)?;
            }
        }
        let new_loader = loader.iter().map(|l| (&l.src, &l.file));
        let new_files = plans.iter().flat_map(|p| &p.place).map(|(s, r)| (s, r));
        for (src, rel) in new_loader.chain(new_files) {
            let dest = path_in(&game.root, rel);
            create_parent(&dest)?;
            mods::rename(src, &dest)
                .with_context(|| format!("moving the new file to {}", dest.display()))?;
            undo.placed.push(dest);
        }
        for (m, (p, (old, _))) in zip.mods.iter().zip(plans.iter().zip(&olds)) {
            match old.and_then(|o| o.record.clone()) {
                Some(r) => undo.records.push((m.id.clone(), r)),
                None => undo.placed.push(RECORDS.path(game, &m.id)),
            }
            RECORDS.write(game, &m.id, &p.record)?;
        }
        Ok(())
    })();
    if let Err(e) = step {
        // A record that wasn't written yet is no loss.
        undo.placed
            .retain(|p| p.exists() || p.extension().is_none_or(|x| x != "json"));
        let e = undo.run(game, e);
        return Err(InstallError::Other(match saves_backup {
            Some(b) => e.context(format!(
                "the save games were backed up to {}, but the install failed",
                b.dir.display()
            )),
            None => e,
        }));
    }
    let mut result = InstallResult {
        installed: zip.mods.iter().map(|m| m.name().to_owned()).collect(),
        replaced: conflicts,
        left_out: zip.left_out,
        greeneye_loader: loader.map(|l| l.version),
        ..InstallResult::default()
    };
    for p in plans {
        for rel in p.kept {
            if !result.kept_settings.contains(&rel) {
                result.kept_settings.push(rel);
            }
        }
        result.replaced_files.extend(p.taken_over);
    }
    if let Some(b) = saves_backup {
        result.saves_backup = Some(b.dir.display().to_string());
        result.saves_skipped = b.skipped;
    }
    Ok(result)
}

/// Backs up the save games before a loader is installed. The upload checked
/// that the game isn't running, but the copy can take a while.
fn back_up_saves(host: &Host) -> Result<Option<saves::Backup>, InstallError> {
    let backup = (host.back_up_saves)()
        .context("backing up the save games failed, so nothing was installed")?;
    if backup.as_ref().is_some_and(|b| b.game_started) || (host.running)() {
        return Err(InstallError::Running {
            saves_backup: backup,
        });
    }
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asi::tests::FAKE_LOADER as ASI_LOADER;
    use crate::greeneye::tests::fake_loader;

    fn game() -> (tempfile::TempDir, Game) {
        let tmp = tempfile::tempdir().unwrap();
        let game = Game::new(tmp.path().join("game"));
        fs::create_dir_all(&game.root).unwrap();
        (tmp, game)
    }

    fn write(root: &Path, rel: &str, body: impl AsRef<[u8]>) {
        let path = path_in(root, rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn read(game: &Game, rel: &str) -> String {
        fs::read_to_string(path_in(&game.root, rel)).unwrap()
    }

    fn exists(game: &Game, rel: &str) -> bool {
        path_in(&game.root, rel).exists()
    }

    fn manifest(id: &str, version: &str) -> String {
        format!(
            r#"{{"id":"{id}","name":"The {id}","version":"{version}","dll":"{id}.dll","side":"client","author":"Someone"}}"#
        )
    }

    /// A zip like HD Map's: a mod with pictures in the folder of another
    /// mod, `markers`.
    fn photos(version: &str) -> Vec<(String, Vec<u8>)> {
        let text = |rel: &str, body: &str| (rel.to_owned(), body.as_bytes().to_vec());
        vec![
            ("dbgcore.dll".to_owned(), fake_loader("1.2.5")),
            text("README.txt", "read me"),
            text("greeneye/photos/mod.json", &manifest("photos", version)),
            text("greeneye/photos/photos.dll", &format!("MZ {version}")),
            text("greeneye/photos/icon.png", "icon"),
            text("greeneye/markers/world.pak", "pictures"),
            text("greeneye/linux/LINUX.txt", "help"),
            text("kiln/mods/photos/kiln.mod.json", "{}"),
            text("kiln/mods/photos/Photos.dll", "MZ kiln"),
        ]
    }

    fn markers() -> Vec<(String, Vec<u8>)> {
        let text = |rel: &str, body: &str| (rel.to_owned(), body.as_bytes().to_vec());
        vec![
            text("greeneye/markers/mod.json", &manifest("markers", "1")),
            text("greeneye/markers/markers.dll", "MZ markers"),
            text("greeneye/markers/markers.json", "defaults"),
        ]
    }

    /// Installs the files, as a zip extracted into a folder of its own.
    fn upload_on(
        game: &Game,
        files: &[(String, Vec<u8>)],
        replace: bool,
        host: &Host,
    ) -> Result<InstallResult, InstallError> {
        // On the game's filesystem, as the real one, so files can be moved.
        let staging = tempfile::tempdir_in(game.root.parent().unwrap()).unwrap();
        for (rel, body) in files {
            write(staging.path(), rel, body);
        }
        let zip = read_zip(staging.path())?.expect("a Greeneye mod");
        install(game, zip, replace, host)
    }

    fn host(windows: bool) -> Host<'static> {
        Host {
            windows,
            running: &|| false,
            back_up_saves: &|| Ok(None),
        }
    }

    fn upload(
        game: &Game,
        files: &[(String, Vec<u8>)],
        replace: bool,
    ) -> Result<InstallResult, InstallError> {
        upload_on(game, files, replace, &host(true))
    }

    fn refusal(r: Result<InstallResult, InstallError>) -> String {
        match r {
            Err(InstallError::Invalid(e)) => format!("{e:#}"),
            r => panic!("expected a refusal, got {r:?}"),
        }
    }

    fn not_a_greeneye_zip(files: &[(String, Vec<u8>)]) -> bool {
        let staging = tempfile::tempdir().unwrap();
        for (rel, body) in files {
            write(staging.path(), rel, body);
        }
        read_zip(staging.path()).unwrap().is_none()
    }

    fn summary(game: &Game) -> Vec<(String, bool, Option<String>)> {
        list(game)
            .unwrap()
            .iter()
            .map(|m| {
                let i = m.info(game);
                (i.folder, i.enabled, i.problem)
            })
            .collect()
    }

    /// The files in `mods-backup/`, without the names of its folders.
    fn backups(game: &Game) -> Vec<String> {
        if !game.backup_dir().exists() {
            return Vec::new();
        }
        let mut files: Vec<String> = walk(&game.backup_dir())
            .unwrap()
            .iter()
            .map(|p| p[1..].join("/"))
            .collect();
        files.sort();
        files
    }

    /// Every file in the game's folder, with its content.
    fn snapshot(game: &Game) -> Vec<(String, Vec<u8>)> {
        walk(&game.root)
            .unwrap()
            .iter()
            .map(|p| p.join("/"))
            .map(|rel| (rel.clone(), fs::read(path_in(&game.root, &rel)).unwrap()))
            .collect()
    }

    #[test]
    fn installs_everything_in_its_place() {
        for wrapper in ["", "Photos 1.0/"] {
            let (_tmp, game) = game();
            let files: Vec<_> = photos("1.0")
                .into_iter()
                .map(|(rel, body)| (format!("{wrapper}{rel}"), body))
                .collect();
            let r = upload(&game, &files, false).unwrap();
            assert_eq!(r.installed, ["The photos"]);
            assert!(r.replaced.is_empty());
            assert_eq!(r.greeneye_loader.as_deref(), Some("1.2.5"));
            let left_out: Vec<String> = ["README.txt", "greeneye/linux/LINUX.txt", "kiln/"]
                .iter()
                .map(|n| format!("{wrapper}{n}"))
                .collect();
            assert_eq!(r.left_out, left_out);

            assert_eq!(read(&game, "greeneye/photos/photos.dll"), "MZ 1.0");
            assert_eq!(read(&game, "greeneye/markers/world.pak"), "pictures");
            assert!(exists(&game, "dbgcore.dll"));
            assert!(!exists(&game, "mods") && !exists(&game, "kiln"));
            // `markers` has only this mod's file, so it isn't a mod.
            assert_eq!(summary(&game), [("photos".to_owned(), true, None)]);
            let info = find(&game, "photos").unwrap().info(&game);
            assert_eq!(info.kind, ModKind::Greeneye);
            assert_eq!(info.name, "The photos");
            assert_eq!(info.version.as_deref(), Some("1.0"));
            assert_eq!(info.authors, ["Someone"]);
        }
    }

    #[test]
    fn installs_a_zip_of_just_the_mods_folder() {
        for wrapper in ["", "photos-1.0/"] {
            let (_tmp, game) = game();
            let files: Vec<_> = photos("1.0")
                .into_iter()
                .filter_map(|(rel, body)| {
                    let rel = rel.strip_prefix("greeneye/photos/")?.to_owned();
                    Some((format!("{wrapper}{rel}"), body))
                })
                .collect();
            let r = upload(&game, &files, false).unwrap();
            assert_eq!(r.greeneye_loader, None);
            assert_eq!(summary(&game), [("photos".to_owned(), true, None)]);
            assert!(exists(&game, "greeneye/photos/icon.png"));
        }
    }

    #[test]
    fn installs_a_mod_with_capitals_in_its_id() {
        for wrapper in ["", "HdMap/", "greeneye/HdMap/"] {
            let (_tmp, game) = game();
            let files = [
                (format!("{wrapper}mod.json"), manifest("HdMap", "1").into()),
                (format!("{wrapper}HdMap.dll"), b"MZ".to_vec()),
            ];
            upload(&game, &files, false).unwrap();
            assert_eq!(summary(&game), [("hdmap".to_owned(), true, None)]);
            upload(&game, &files, true).unwrap();
            assert_eq!(summary(&game), [("hdmap".to_owned(), true, None)]);
        }
    }

    #[test]
    fn other_zips_are_not_its_business() {
        let eml = r#"{"id":"bags","name":"Bags","version":"1","capabilities":["patch"]}"#;
        let file = |rel: &str, body: &str| (rel.to_owned(), body.as_bytes().to_vec());
        assert!(not_a_greeneye_zip(&[
            file("bags/mod.json", eml),
            file("bags/src/mod.lua", "--")
        ]));
        assert!(not_a_greeneye_zip(&[file("Scripts/M.asi", "MZ")]));
        assert!(not_a_greeneye_zip(&[file(
            "kiln/mods/x/kiln.mod.json",
            "{}"
        )]));
    }

    #[test]
    fn refuses_zips_the_game_would_not_load() {
        let (_tmp, game) = game();
        let mut server = photos("1");
        server[2].1 = manifest("photos", "1")
            .replace("\"client\"", "\"server\"")
            .into_bytes();
        let e = refusal(upload(&game, &server, false));
        assert!(e.contains("dedicated servers"), "{e}");

        let mut no_dll = photos("1");
        no_dll.remove(3);
        let e = refusal(upload(&game, &no_dll, false));
        assert!(e.contains("no photos.dll"), "{e}");

        let mut variants = photos("1");
        for (rel, body) in photos("2") {
            variants.push((format!("Other/{rel}"), body));
        }
        let e = refusal(upload(&game, &variants, false));
        assert!(e.contains("more than one place"), "{e}");

        // Whose world.pak is depends on the zip having one mod.
        let mut two = photos("1");
        two.push((
            "greeneye/other/mod.json".into(),
            manifest("other", "1").into_bytes(),
        ));
        two.push(("greeneye/other/other.dll".into(), b"MZ".to_vec()));
        let e = refusal(upload(&game, &two, false));
        assert!(e.contains("world.pak"), "{e}");
        assert!(snapshot(&game).is_empty());

        two.retain(|(rel, _)| !rel.contains("markers"));
        upload(&game, &two, false).unwrap();
        assert_eq!(summary(&game).len(), 2);
    }

    #[test]
    fn turns_mods_off_in_their_manifest() {
        let (_tmp, game) = game();
        upload(&game, &photos("1.0"), false).unwrap();
        let on = read(&game, "greeneye/photos/mod.json");
        set_enabled(&game, "photos", false).unwrap();
        let off = read(&game, "greeneye/photos/mod.json");
        assert!(off.contains("\"enabled\": false"), "{off}");
        assert_eq!(summary(&game), [("photos".to_owned(), false, None)]);
        // Again is fine.
        set_enabled(&game, "photos", false).unwrap();
        assert_eq!(read(&game, "greeneye/photos/mod.json"), off);
        set_enabled(&game, "photos", true).unwrap();
        assert_eq!(summary(&game), [("photos".to_owned(), true, None)]);
        assert_eq!(
            read(&game, "greeneye/photos/mod.json").replace("\n  \"enabled\": true,", ""),
            on
        );
        assert!(set_enabled(&game, "nope", true).is_err());
        assert!(set_enabled(&game, "../photos", true).is_err());
    }

    #[test]
    fn changes_only_the_enabled_field() {
        for (text, off) in [
            (r#"{"id":"a"}"#, "{\n  \"enabled\": false,\"id\":\"a\"}"),
            ("{ }", "{\n  \"enabled\": false }"),
            (
                "{\"id\":\"a\", \"enabled\" : true , \"x\":1}",
                "{\"id\":\"a\", \"enabled\" : false , \"x\":1}",
            ),
            // Not true or false, so the loader takes it as on.
            (
                r#"{"enabled":"no"}"#,
                "{\n  \"enabled\": false,\"enabled\":\"no\"}",
            ),
            (
                "\u{feff}{\"id\":\"a\"}",
                "\u{feff}{\n  \"enabled\": false,\"id\":\"a\"}",
            ),
        ] {
            assert!(is_enabled(text), "{text}");
            assert_eq!(with_enabled(text, false).unwrap(), off);
            assert!(!is_enabled(off));
            assert!(is_enabled(&with_enabled(off, true).unwrap()));
            assert_eq!(with_enabled(text, true).unwrap(), text);
        }
        assert!(with_enabled("not json", false).is_err());
    }

    #[test]
    fn an_update_keeps_settings_and_what_the_mod_wrote() {
        let (_tmp, game) = game();
        let mut v1 = photos("1");
        v1.push(("greeneye/photos/keys.ini".into(), b"key=A".to_vec()));
        v1.push(("greeneye/photos/look.ini".into(), b"look=1".to_vec()));
        v1.push(("greeneye/photos/old.bin".into(), b"old".to_vec()));
        upload(&game, &v1, false).unwrap();
        set_enabled(&game, "photos", false).unwrap();
        write(&game.root, "greeneye/photos/keys.ini", "key=B");
        write(&game.root, "greeneye/photos/photos.log", "log");
        write(&game.root, "greeneye/photos/bases/1.png", "a base");

        let mut v2 = photos("2");
        v2.push(("greeneye/photos/keys.ini".into(), b"key=C".to_vec()));
        v2.push(("greeneye/photos/look.ini".into(), b"look=2".to_vec()));
        match upload(&game, &v2, false) {
            Err(InstallError::Conflicts { ids, removes }) => {
                assert_eq!(ids, ["The photos"]);
                assert!(removes.is_empty());
            }
            r => panic!("{r:?}"),
        }
        assert_eq!(read(&game, "greeneye/photos/photos.dll"), "MZ 1");

        let r = upload(&game, &v2, true).unwrap();
        assert_eq!(r.replaced, ["The photos"]);
        assert_eq!(r.kept_settings, ["greeneye/photos/keys.ini"]);
        assert!(r.replaced_files.is_empty());
        // The loader is there already.
        assert_eq!(r.greeneye_loader, None);
        assert_eq!(read(&game, "greeneye/photos/keys.ini"), "key=B");
        assert_eq!(read(&game, "greeneye/photos/look.ini"), "look=2");
        assert_eq!(read(&game, "greeneye/photos/photos.dll"), "MZ 2");
        assert_eq!(read(&game, "greeneye/photos/bases/1.png"), "a base");
        assert!(exists(&game, "greeneye/photos/photos.log"));
        assert!(!exists(&game, "greeneye/photos/old.bin"));
        // Still off, in the new version's manifest.
        let info = find(&game, "photos").unwrap().info(&game);
        assert_eq!((info.enabled, info.version.as_deref()), (false, Some("2")));
        // Files that didn't change, like the pictures, weren't touched.
        assert_eq!(
            backups(&game),
            [
                "greeneye/photos/look.ini",
                "greeneye/photos/mod.json",
                "greeneye/photos/old.bin",
                "greeneye/photos/photos.dll",
            ]
        );
        // A third version still sees that the settings were changed.
        let r = upload(&game, &v1, true).unwrap();
        assert_eq!(r.kept_settings, ["greeneye/photos/keys.ini"]);
    }

    #[test]
    fn repairs_a_copy_in_emls_folders() {
        for (folder, enabled) in [("mods", true), ("mods-disabled", false)] {
            let (_tmp, game) = game();
            for (rel, body) in photos("1") {
                if let Some(rel) = rel.strip_prefix("greeneye/") {
                    write(&game.root, &format!("{folder}/{rel}"), body);
                }
            }
            fs::remove_dir_all(game.root.join(folder).join("markers")).unwrap();
            // An EML mod of the same id is none of its business.
            write(
                &game.root,
                "mods/eml/mod.json",
                r#"{"id":"photos","name":"x","version":"1"}"#,
            );
            let listed = game.list().unwrap();
            let m = listed.iter().find(|m| m.folder == "photos").unwrap();
            let problem = m.problem.as_deref().unwrap();
            assert!(problem.contains("Greeneye"), "{problem}");

            assert!(matches!(
                upload(&game, &photos("1"), false),
                Err(InstallError::Conflicts { .. })
            ));
            upload(&game, &photos("1"), true).unwrap();
            assert_eq!(summary(&game), [("photos".to_owned(), enabled, None)]);
            assert!(!exists(&game, &format!("{folder}/photos")));
            assert!(exists(&game, "mods/eml/mod.json"));
            assert!(exists(&game, "greeneye/markers/world.pak"));
            assert!(backups(&game).contains(&format!("{folder}/photos/photos.dll")));
        }
    }

    #[test]
    fn deletes_a_mod_but_not_anothers_files() {
        let (_tmp, game) = game();
        upload(&game, &photos("1"), false).unwrap();
        upload(&game, &markers(), false).unwrap();
        write(&game.root, "greeneye/markers/markers.ini", "x=1");
        write(&game.root, "greeneye/markers/big.bin", "not recorded");
        assert_eq!(
            extra_files(&game, "markers").unwrap().files,
            ["greeneye/markers/big.bin", "greeneye/markers/markers.ini"]
        );

        delete(&game, "markers").unwrap();
        assert_eq!(summary(&game), [("photos".to_owned(), true, None)]);
        let left = walk(&game.root.join("greeneye/markers")).unwrap();
        assert_eq!(left, [["world.pak"]]);

        // Its own folder goes, and its file in the other one.
        write(&game.root, "greeneye/photos/photos.ini", "x=1");
        delete(&game, "photos").unwrap();
        assert!(summary(&game).is_empty());
        assert!(!exists(&game, "greeneye/markers"));
        assert!(!exists(&game, "greeneye/photos"));
        assert!(!exists(&game, ".modremote-greeneye/photos.json"));
        assert!(exists(&game, "dbgcore.dll"));
        assert!(!game.staging_dir().exists());
        assert!(delete(&game, "photos").is_err());
    }

    #[test]
    fn deletes_a_mod_and_leaves_the_other_whole() {
        let (_tmp, game) = game();
        upload(&game, &markers(), false).unwrap();
        upload(&game, &photos("1"), false).unwrap();
        delete(&game, "photos").unwrap();
        assert_eq!(summary(&game), [("markers".to_owned(), true, None)]);
        assert!(!exists(&game, "greeneye/markers/world.pak"));
        assert!(exists(&game, "greeneye/markers/markers.json"));
    }

    #[test]
    fn never_overwrites_another_mods_file() {
        let (_tmp, game) = game();
        upload(&game, &photos("1"), false).unwrap();
        let before = snapshot(&game);
        let mut other = markers();
        other.push(("greeneye/markers/world.pak".into(), b"others".to_vec()));
        let e = refusal(upload(&game, &other, false));
        assert!(e.contains("part of the Greeneye mod photos"), "{e}");
        assert_eq!(snapshot(&game), before);

        // The same file is fine, and stays until neither has it.
        other.last_mut().unwrap().1 = b"pictures".to_vec();
        upload(&game, &other, false).unwrap();
        delete(&game, "photos").unwrap();
        assert!(exists(&game, "greeneye/markers/world.pak"));
        delete(&game, "markers").unwrap();
        assert!(!exists(&game, "greeneye/markers"));

        // A file of nobody's in another mod's folder.
        write(&game.root, "greeneye/markers/world.pak", "whose?");
        let e = refusal(upload(&game, &photos("1"), false));
        assert!(e.contains("left alone"), "{e}");
        assert_eq!(read(&game, "greeneye/markers/world.pak"), "whose?");
    }

    #[test]
    fn keeps_changed_settings_that_two_mods_share() {
        let keys = "greeneye/shared/keys.ini";
        let with_keys = |mut files: Vec<(String, Vec<u8>)>, body: &str| {
            files.push((keys.into(), body.into()));
            files
        };
        let (_tmp, game) = game();
        upload(&game, &with_keys(photos("1"), "default"), false).unwrap();
        write(&game.root, keys, "mine");
        // Another mod with the same file, and updates of both.
        for (files, replace) in [(markers(), false), (markers(), true), (photos("2"), true)] {
            let r = upload(&game, &with_keys(files, "default"), replace).unwrap();
            assert_eq!(r.kept_settings, [keys]);
            assert_eq!(read(&game, keys), "mine");
        }
        // Different defaults are still refused.
        let e = refusal(upload(&game, &with_keys(photos("3"), "new"), true));
        assert!(e.contains("part of the Greeneye mod markers"), "{e}");
        assert_eq!(read(&game, keys), "mine");
    }

    #[test]
    fn repairs_a_damaged_file_that_two_mods_share() {
        let pak = "greeneye/markers/world.pak";
        let mut with_pak = markers();
        with_pak.push((pak.into(), b"pictures".to_vec()));
        let mut third = vec![(pak.to_owned(), b"pictures".to_vec())];
        for (rel, body) in [
            ("mod.json", manifest("third", "1")),
            ("third.dll", "MZ".into()),
        ] {
            third.push((format!("greeneye/third/{rel}"), body.into_bytes()));
        }
        for (files, replace) in [
            (photos("1"), true),
            (with_pak.clone(), true),
            (third, false),
        ] {
            let (_tmp, game) = game();
            upload(&game, &photos("1"), false).unwrap();
            upload(&game, &with_pak, false).unwrap();
            write(&game.root, pak, "pict");
            let r = upload(&game, &files, replace).unwrap();
            assert_eq!(r.replaced_files, [pak]);
            assert_eq!(read(&game, pak), "pictures");
            assert_eq!(backups(&game), [pak]);
        }
    }

    #[test]
    fn names_files_elsewhere_that_may_be_another_mods_before_deleting() {
        let pak = "greeneye/markers/world.pak";
        let extra = |game: &Game, id: &str| extra_files(game, id).unwrap().files;
        let by_hand = |game: &Game, files: Vec<(String, Vec<u8>)>| {
            for (rel, body) in files {
                write(&game.root, &rel, body);
            }
        };
        let mut with_pak = markers();
        with_pak.push((pak.into(), b"pictures".to_vec()));

        // Another mod extracted over it.
        let (_tmp, game1) = game();
        upload(&game1, &photos("1"), false).unwrap();
        assert!(extra(&game1, "photos").is_empty());
        write(&game1.root, pak, "other pictures");
        assert_eq!(extra(&game1, "photos"), [pak]);

        // Another mod that had the same file before, also after an update.
        let (_tmp, game2) = game();
        by_hand(&game2, with_pak.clone());
        upload(&game2, &photos("1"), false).unwrap();
        assert_eq!(extra(&game2, "photos"), [pak]);
        upload(&game2, &photos("2"), true).unwrap();
        assert_eq!(extra(&game2, "photos"), [pak]);
        // Once the other mod is known to have it, it stays.
        upload(&game2, &with_pak, true).unwrap();
        assert!(extra(&game2, "photos").is_empty());
        delete(&game2, "photos").unwrap();
        assert!(exists(&game2, pak));

        // The other way around: the file is in the uploaded mod's folder.
        let (_tmp, game3) = game();
        by_hand(&game3, photos("1"));
        upload(&game3, &with_pak, false).unwrap();
        assert_eq!(extra(&game3, "markers"), [pak]);

        // A new version of the file is the upload's.
        let mut v2 = photos("2");
        v2[5].1 = b"new pictures".to_vec();
        let (_tmp, game4) = game();
        write(&game4.root, pak, "pictures");
        upload(&game4, &photos("1"), false).unwrap();
        let r = upload(&game4, &v2, true).unwrap();
        assert_eq!(r.replaced_files, [pak]);
        assert!(extra(&game4, "photos").is_empty());
    }

    #[test]
    fn a_file_another_upload_put_there_is_not_taken_for_one_by_hand() {
        let pak = "greeneye/shared/x.pak";
        let with_pak = |mut files: Vec<(String, Vec<u8>)>, body: &str| {
            files.push((pak.into(), body.into()));
            files
        };
        let (_tmp, game) = game();
        upload(&game, &with_pak(photos("1"), "x"), false).unwrap();
        upload(&game, &with_pak(markers(), "x"), false).unwrap();
        delete(&game, "photos").unwrap();
        assert!(exists(&game, pak));
        assert!(extra_files(&game, "markers").unwrap().files.is_empty());
        // So updates change and drop it as the mod's own.
        let r = upload(&game, &with_pak(markers(), "new x"), true).unwrap();
        assert!(r.replaced_files.is_empty());
        assert_eq!(read(&game, pak), "new x");
        upload(&game, &markers(), true).unwrap();
        assert!(!exists(&game, pak));

        // One that was there before both mods still may be another's.
        write(&game.root, pak, "x");
        upload(&game, &with_pak(photos("1"), "x"), false).unwrap();
        upload(&game, &with_pak(markers(), "x"), true).unwrap();
        delete(&game, "photos").unwrap();
        assert_eq!(extra_files(&game, "markers").unwrap().files, [pak]);
    }

    #[test]
    fn names_changed_files_in_its_folder_before_deleting() {
        let pak = "greeneye/markers/world.pak";
        let mut with_pak = markers();
        with_pak.push((pak.into(), b"pictures".to_vec()));
        let (_tmp, game) = game();
        upload(&game, &with_pak, false).unwrap();
        // These change in normal use.
        set_enabled(&game, "markers", false).unwrap();
        write(&game.root, "greeneye/markers/markers.json", "mine");
        assert!(extra_files(&game, "markers").unwrap().files.is_empty());
        // Another mod extracted over it.
        write(&game.root, pak, "other pictures");
        assert_eq!(extra_files(&game, "markers").unwrap().files, [pak]);
    }

    #[test]
    fn names_replaced_files_that_no_upload_put_there() {
        let pak = "greeneye/markers/world.pak";
        let mut with_pak = markers();
        with_pak.push((pak.into(), b"other pictures".to_vec()));
        for installed in [false, true] {
            let (_tmp, game) = game();
            if installed {
                upload(&game, &markers(), false).unwrap();
            }
            for (rel, body) in photos("1") {
                write(&game.root, &rel, body);
            }
            let r = upload(&game, &with_pak, installed).unwrap();
            assert_eq!(r.replaced_files, [pak]);
            assert_eq!(read(&game, pak), "other pictures");
            assert_eq!(backups(&game), [pak]);
        }
    }

    #[test]
    fn an_update_leaves_dropped_files_that_may_be_another_mods() {
        let pak = "greeneye/markers/world.pak";
        let mut dropped = photos("2");
        dropped.retain(|(rel, _)| rel != pak);
        // There before the mod, changed since, and neither.
        for (before, after, stays) in [
            (Some("pictures"), None, true),
            (None, Some("other pictures"), true),
            (None, None, false),
        ] {
            let (_tmp, game) = game();
            if let Some(body) = before {
                write(&game.root, pak, body);
            }
            upload(&game, &photos("1"), false).unwrap();
            if let Some(body) = after {
                write(&game.root, pak, body);
            }
            let r = upload(&game, &dropped, true).unwrap();
            assert!(r.replaced_files.is_empty());
            assert_eq!(exists(&game, pak), stays);
            assert_eq!(backups(&game).contains(&pak.to_owned()), !stays);
            // It isn't the mod's anymore.
            delete(&game, "photos").unwrap();
            assert_eq!(exists(&game, pak), stays);
        }
    }

    #[test]
    fn an_update_names_files_another_mod_was_extracted_over() {
        let pak = "greeneye/markers/world.pak";
        let mut both = photos("2");
        both.extend(markers());
        // Also if the file moves to another mod in the zip.
        for files in [photos("1"), photos("2"), both] {
            let (_tmp, game) = game();
            upload(&game, &photos("1"), false).unwrap();
            // Turning it off changes its mod.json, which isn't named.
            set_enabled(&game, "photos", false).unwrap();
            write(&game.root, pak, "other pictures");
            let r = upload(&game, &files, true).unwrap();
            assert_eq!(r.replaced_files, [pak]);
            assert_eq!(read(&game, pak), "pictures");
            assert!(backups(&game).contains(&pak.to_owned()));
        }

        // The new version has the same file as the other mod, so it stays,
        // and deleting the mod still names it.
        let (_tmp, game) = game();
        upload(&game, &photos("1"), false).unwrap();
        write(&game.root, pak, "new pictures");
        let mut v2 = photos("2");
        v2[5].1 = b"new pictures".to_vec();
        let r = upload(&game, &v2, true).unwrap();
        assert!(r.replaced_files.is_empty());
        assert_eq!(extra_files(&game, "photos").unwrap().files, [pak]);
    }

    #[test]
    fn updates_a_mod_installed_by_hand() {
        let (_tmp, game) = game();
        for (rel, body) in photos("1") {
            write(&game.root, &rel, body);
        }
        write(&game.root, "greeneye/photos/keys.ini", "mine");
        assert_eq!(summary(&game), [("photos".to_owned(), true, None)]);
        // It isn't known whose anything is.
        assert_eq!(extra_files(&game, "photos").unwrap().files.len(), 4);

        let mut v2 = photos("2");
        v2[5].1 = b"new pictures".to_vec();
        v2.push(("greeneye/photos/keys.ini".into(), b"default".to_vec()));
        let r = upload(&game, &v2, true).unwrap();
        assert_eq!(r.kept_settings, ["greeneye/photos/keys.ini"]);
        assert_eq!(r.replaced_files, ["greeneye/markers/world.pak"]);
        assert_eq!(read(&game, "greeneye/markers/world.pak"), "new pictures");
        assert!(backups(&game).contains(&"greeneye/markers/world.pak".to_owned()));
        delete(&game, "photos").unwrap();
        assert!(!exists(&game, "greeneye/markers"));
    }

    #[test]
    fn says_what_is_missing() {
        let (_tmp, game) = game();
        upload(&game, &photos("1"), false).unwrap();
        let problem = || summary(&game)[0].2.clone().unwrap();
        fs::remove_file(game.root.join("greeneye/markers/world.pak")).unwrap();
        assert!(problem().contains("world.pak is missing"), "{}", problem());
        fs::remove_file(game.root.join("greeneye/photos/photos.dll")).unwrap();
        assert!(problem().contains("photos.dll is missing"), "{}", problem());
        fs::remove_dir_all(game.root.join("greeneye/photos")).unwrap();
        assert!(problem().contains("mod.json is missing"), "{}", problem());
        // Uploading it again brings it back, on.
        upload(&game, &photos("1"), true).unwrap();
        assert_eq!(summary(&game), [("photos".to_owned(), true, None)]);
        // Or it can be deleted, also without its files.
        fs::remove_dir_all(game.root.join("greeneye")).unwrap();
        delete(&game, "photos").unwrap();
        assert!(summary(&game).is_empty());
    }

    #[test]
    fn updates_only_an_older_loader() {
        for (there, file, after) in [
            ("1.2.4", "dbgcore.dll", Some("1.2.5")),
            ("1.2.4", "umpdc.dll", Some("1.2.5")),
            ("1.2.5", "dbgcore.dll", None),
            ("1.2.10", "dbgcore.dll", None),
        ] {
            let (_tmp, game) = game();
            write(&game.root, file, fake_loader(there));
            let r = upload(&game, &photos("1"), false).unwrap();
            assert_eq!(r.greeneye_loader.as_deref(), after, "{there}");
            assert_eq!(
                greeneye::find_now(&game, true).unwrap(),
                GreeneyeLoader::Installed {
                    version: after.unwrap_or(there).into(),
                    file: file.into()
                }
            );
            let backed_up: &[&str] = if after.is_some() { &[file] } else { &[] };
            assert_eq!(backups(&game), backed_up);
        }
    }

    #[test]
    fn leaves_another_tools_dll_alone() {
        let (_tmp, game) = game();
        write(&game.root, "dbgcore.dll", "MZ other");
        let e = refusal(upload(&game, &photos("1"), false));
        assert!(e.contains("another tool's dbgcore.dll"), "{e}");
        assert_eq!(snapshot(&game).len(), 1);
    }

    #[test]
    fn under_proton_the_loader_is_dinput8() {
        let (_tmp, game) = game();
        write(&game.root, "dinput8.dll", ASI_LOADER);
        let e = refusal(upload_on(&game, &photos("1"), false, &host(false)));
        assert!(e.contains("another tool's dinput8.dll"), "{e}");
        assert_eq!(snapshot(&game).len(), 1);
        // On Windows it isn't in the way.
        upload(&game, &photos("1"), false).unwrap();
        assert!(exists(&game, "dbgcore.dll"));
        assert_eq!(fs::read(game.root.join("dinput8.dll")).unwrap(), ASI_LOADER);

        let (_tmp, game) = self::game();
        upload_on(&game, &photos("1"), false, &host(false)).unwrap();
        assert!(exists(&game, "dinput8.dll") && !exists(&game, "dbgcore.dll"));
    }

    #[test]
    fn backs_up_the_saves_before_the_loader() {
        let (_tmp, game) = game();
        let backup = |game_started| saves::Backup {
            dir: PathBuf::from("/saves/1"),
            skipped: vec!["steam-userdata-111".into()],
            game_started,
        };
        let failing = Host {
            back_up_saves: &|| bail!("disk full"),
            ..host(true)
        };
        match upload_on(&game, &photos("1"), false, &failing) {
            Err(InstallError::Other(e)) => assert!(format!("{e:#}").contains("disk full")),
            r => panic!("{r:?}"),
        }
        let started = Host {
            back_up_saves: &|| Ok(Some(backup(true))),
            ..host(true)
        };
        let running = Host {
            running: &|| true,
            back_up_saves: &|| Ok(Some(backup(false))),
            ..host(true)
        };
        for h in [&started, &running] {
            match upload_on(&game, &photos("1"), false, h) {
                Err(InstallError::Running { saves_backup }) => assert!(saves_backup.is_some()),
                r => panic!("{r:?}"),
            }
        }
        assert!(snapshot(&game).is_empty());

        let fine = Host {
            back_up_saves: &|| Ok(Some(backup(false))),
            ..host(true)
        };
        let r = upload_on(&game, &photos("1"), false, &fine).unwrap();
        assert_eq!(r.saves_backup.as_deref(), Some("/saves/1"));
        assert_eq!(r.saves_skipped, ["steam-userdata-111"]);
        // Without a new loader, there's no need to.
        let r = upload_on(&game, &photos("2"), true, &failing).unwrap();
        assert_eq!(r.saves_backup, None);
    }

    #[test]
    fn a_file_can_move_to_another_mod_in_the_zip() {
        for pictures in ["pictures", "new pictures"] {
            let (_tmp, game) = game();
            upload(&game, &photos("1"), false).unwrap();
            upload(&game, &markers(), false).unwrap();
            let mut both = photos("2");
            both[5].1 = pictures.into();
            both.extend(markers());
            let r = upload(&game, &both, true).unwrap();
            assert!(r.replaced_files.is_empty());
            assert_eq!(read(&game, "greeneye/markers/world.pak"), pictures);
            assert_eq!(
                summary(&game),
                [
                    ("markers".to_owned(), true, None),
                    ("photos".to_owned(), true, None)
                ]
            );
            // It's the other mod's now.
            delete(&game, "photos").unwrap();
            assert!(exists(&game, "greeneye/markers/world.pak"));
        }
    }

    #[test]
    fn an_update_can_drop_a_file_two_mods_had() {
        let map = "greeneye/markers/map.json";
        let with_map = |mut files: Vec<(String, Vec<u8>)>| {
            files.push((map.into(), b"default".to_vec()));
            files
        };
        for changed in [false, true] {
            let (_tmp, game) = game();
            upload(&game, &with_map(photos("1")), false).unwrap();
            let mut m = with_map(markers());
            m.push(("greeneye/markers/world.pak".into(), b"pictures".to_vec()));
            upload(&game, &m, false).unwrap();
            if changed {
                write(&game.root, map, "mine");
            }

            let mut both = photos("2");
            both.retain(|(rel, _)| !rel.contains("world.pak"));
            both.extend(markers());
            let r = upload(&game, &both, true).unwrap();
            assert!(!exists(&game, "greeneye/markers/world.pak"));
            assert!(backups(&game).contains(&"greeneye/markers/world.pak".to_owned()));
            assert_eq!(exists(&game, map), changed);
            let kept: &[&str] = if changed { &[map] } else { &[] };
            assert_eq!(r.kept_settings, kept);
            assert!(summary(&game).iter().all(|(_, _, p)| p.is_none()));
        }
    }

    #[test]
    fn settings_can_move_to_another_mod_in_the_zip() {
        let map = "greeneye/markers/map.json";
        for changed in [false, true] {
            let (_tmp, game) = game();
            let mut v1 = photos("1");
            v1.push((map.into(), b"old".to_vec()));
            upload(&game, &v1, false).unwrap();
            upload(&game, &markers(), false).unwrap();
            if changed {
                write(&game.root, map, "mine");
            }

            let mut both = photos("2");
            both.extend(markers());
            both.push((map.into(), b"new".to_vec()));
            let r = upload(&game, &both, true).unwrap();
            assert_eq!(read(&game, map), if changed { "mine" } else { "new" });
            let kept: &[&str] = if changed { &[map] } else { &[] };
            assert_eq!(r.kept_settings, kept);
        }
    }

    #[test]
    fn notices_any_missing_file_in_another_mods_folder() {
        let (_tmp, game) = game();
        let mut files = photos("1");
        files.push(("greeneye/markers/tiles/1.png".into(), b"1".to_vec()));
        files.push(("greeneye/markers/tiles/2.png".into(), b"2".to_vec()));
        upload(&game, &files, false).unwrap();
        assert_eq!(summary(&game), [("photos".to_owned(), true, None)]);
        fs::remove_file(path_in(&game.root, "greeneye/markers/tiles/2.png")).unwrap();
        let problem = summary(&game)[0].2.clone().unwrap();
        assert!(problem.contains("2.png is missing"), "{problem}");
    }

    #[test]
    fn updates_folders_in_whatever_case_they_have() {
        for top in ["greeneye", "Greeneye"] {
            let (_tmp, game) = game();
            let at = |rel: &str| format!("{top}/{rel}");
            write(&game.root, &at("Photos/mod.json"), manifest("photos", "1"));
            write(&game.root, &at("Photos/Photos.dll"), "MZ 1");
            write(&game.root, &at("Photos/Keys.ini"), "mine");
            write(&game.root, &at("Markers/World.pak"), "old pictures");
            assert_eq!(summary(&game), [("photos".to_owned(), true, None)]);

            let mut v2 = photos("2");
            v2.push(("greeneye/photos/keys.ini".into(), b"default".to_vec()));
            v2.push(("greeneye/photos/Data/a.bin".into(), b"a".to_vec()));
            v2.push(("greeneye/photos/data/b.bin".into(), b"b".to_vec()));
            let r = upload(&game, &v2, true).unwrap();
            assert_eq!(r.replaced, ["The photos"]);
            assert_eq!(r.kept_settings, [at("Photos/Keys.ini")]);
            assert_eq!(summary(&game), [("photos".to_owned(), true, None)]);
            let files: Vec<String> = snapshot(&game)
                .into_iter()
                .map(|(rel, _)| rel)
                .filter(|rel| rel.to_ascii_lowercase().starts_with("greeneye/"))
                .collect();
            assert_eq!(
                files,
                [
                    "Markers/World.pak",
                    "Photos/Data/a.bin",
                    "Photos/Data/b.bin",
                    "Photos/Keys.ini",
                    "Photos/Photos.dll",
                    "Photos/icon.png",
                    "Photos/mod.json",
                ]
                .map(at)
            );
            assert_eq!(read(&game, &at("Photos/Photos.dll")), "MZ 2");
            assert_eq!(read(&game, &at("Markers/World.pak")), "pictures");

            set_enabled(&game, "photos", false).unwrap();
            assert_eq!(summary(&game), [("photos".to_owned(), false, None)]);
            delete(&game, "photos").unwrap();
            assert!(summary(&game).is_empty());
            assert!(!exists(&game, &at("Photos")) && !exists(&game, &at("Markers")));
        }
    }

    #[test]
    fn finds_the_dll_in_whatever_case() {
        let (_tmp, game) = game();
        let mut files = markers();
        files[1].0 = "greeneye/markers/Markers.dll".into();
        upload(&game, &files, false).unwrap();
        assert_eq!(summary(&game), [("markers".to_owned(), true, None)]);

        // Also if the manifest leaves the name to the loader.
        files[0].1 = br#"{"id":"markers","version":"2"}"#.to_vec();
        upload(&game, &files, true).unwrap();
        assert_eq!(summary(&game), [("markers".to_owned(), true, None)]);
    }

    #[test]
    fn a_failed_install_changes_nothing() {
        let (_tmp, game) = game();
        upload(&game, &photos("1"), false).unwrap();
        let mut v2 = photos("2");
        v2[0].1 = fake_loader("1.2.6");
        // A file where the new version needs a folder, found last.
        v2.push(("greeneye/photos/zz/x.bin".into(), b"x".to_vec()));
        write(&game.root, "greeneye/photos/zz", "a file");
        let before = snapshot(&game);
        match upload(&game, &v2, true) {
            Err(InstallError::Other(e)) => {
                let e = format!("{e:#}");
                assert!(e.contains("nothing was installed"), "{e}");
            }
            r => panic!("{r:?}"),
        }
        assert_eq!(snapshot(&game), before);
    }
}
