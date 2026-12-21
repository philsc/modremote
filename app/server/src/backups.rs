//! Looking at the save backups that `saves` made: listing their folders,
//! and sending their files, or a whole backup as a zip.

use std::fs::{self, DirEntry, File};
use std::io::{self, BufWriter, Read as _, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use axum::body::{Body, Bytes};
use modremote_core::BackupEntry;
use tokio::sync::mpsc;
use zip::ZipWriter;
use zip::write::{SimpleFileOptions, StreamWriter};

use crate::saves::{BACKUP_PREFIX, GAME_STARTED_FILE, utc_parts};

/// How much of a file is read, and sent, at a time.
const CHUNK: usize = 64 << 10;
/// How many chunks may wait for a slow client.
const CHUNKS_AHEAD: usize = 4;

#[derive(Debug)]
pub enum OpenError {
    /// There is no such file or folder in the backups.
    NotFound,
    Other(anyhow::Error),
}

impl From<anyhow::Error> for OpenError {
    fn from(e: anyhow::Error) -> Self {
        OpenError::Other(e)
    }
}

/// The folder `path` in the backups, or the backups folder itself if
/// `path` is empty: the backups newest first, and in a backup folders
/// first, each by name.
pub fn list(backups_dir: &Path, path: &str) -> Result<Vec<BackupEntry>, OpenError> {
    if path.is_empty() {
        let mut entries: Vec<_> = backups(backups_dir)?
            .iter()
            .map(|e| BackupEntry {
                game_started: e.path().join(GAME_STARTED_FILE).is_file(),
                ..describe(e)
            })
            .collect();
        // Their names have the time in them, so that they sort by it.
        entries.sort_by(|a, b| b.name.cmp(&a.name));
        return Ok(entries);
    }
    let dir = locate(backups_dir, path)?;
    if !dir.is_dir() {
        return Err(OpenError::NotFound);
    }
    let mut entries: Vec<_> = read_dir(&dir)?.iter().map(describe).collect();
    entries.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase(), e.name.clone()));
    Ok(entries)
}

/// A file on its way to a client.
#[derive(Debug)]
pub struct Download {
    pub name: String,
    pub len: u64,
    pub body: Body,
}

/// Opens the file `path` in the backups. Call it in a tokio runtime, whose
/// blocking threads read the file.
pub fn open_file(backups_dir: &Path, path: &str) -> Result<Download, OpenError> {
    let path = locate(backups_dir, path)?;
    if !path.is_file() {
        return Err(OpenError::NotFound);
    }
    let reading = || format!("reading {}", path.display());
    let file = File::open(&path).with_context(reading)?;
    let len = file.metadata().with_context(reading)?.len();
    let body = stream(reading(), move |out| {
        // No more than the length that was promised.
        io::copy(&mut file.take(len), out)?;
        Ok(())
    });
    Ok(Download {
        name: file_name(&path),
        len,
        body,
    })
}

/// The backup `name` as a zip, made while it's being sent, so that it needs
/// no space on the PC and starts right away. Call it in a tokio runtime.
pub fn zip(backups_dir: &Path, name: &str) -> Result<Body, OpenError> {
    let dir = backups(backups_dir)?
        .into_iter()
        .find(|e| entry_name(e) == name)
        .ok_or(OpenError::NotFound)?
        .path();
    let name = name.to_owned();
    Ok(stream(format!("zipping {}", dir.display()), move |out| {
        write_zip(&dir, &name, out)
    }))
}

/// The folders in the backups folder that are backups: not ones still being
/// copied or cut short, which have another name, and nothing else that may
/// have been put there.
fn backups(backups_dir: &Path) -> Result<Vec<DirEntry>> {
    // It's created by the first backup.
    if !backups_dir.exists() {
        return Ok(Vec::new());
    }
    let mut entries = read_dir(backups_dir)?;
    entries.retain(|e| is_dir(e) && entry_name(e).starts_with(BACKUP_PREFIX));
    Ok(entries)
}

/// The files and folders in `dir`. Links are left out, as they are from
/// backups: one could lead anywhere on the PC.
fn read_dir(dir: &Path) -> Result<Vec<DirEntry>> {
    let reading = || format!("reading {}", dir.display());
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).with_context(reading)? {
        let entry = entry.with_context(reading)?;
        let kind = entry.file_type().with_context(reading)?;
        if kind.is_dir() || kind.is_file() {
            entries.push(entry);
        }
    }
    Ok(entries)
}

/// Finds `path`, the names on the way from the backups folder joined with
/// `/`. Each name is looked up among what's in the folder before it, rather
/// than joined to its path, so nothing but what the listings show can be
/// reached: not `..`, nor on Windows `C:`, `file:stream` or `con`.
fn locate(backups_dir: &Path, path: &str) -> Result<PathBuf, OpenError> {
    let mut found = None::<PathBuf>;
    for name in path.split('/') {
        let entries = match &found {
            None => backups(backups_dir)?,
            Some(dir) if dir.is_dir() => read_dir(dir)?,
            Some(_) => return Err(OpenError::NotFound),
        };
        let entry = entries.into_iter().find(|e| entry_name(e) == name);
        found = Some(entry.ok_or(OpenError::NotFound)?.path());
    }
    found.ok_or(OpenError::NotFound)
}

fn describe(entry: &DirEntry) -> BackupEntry {
    let meta = entry.metadata().ok();
    let is_dir = is_dir(entry);
    BackupEntry {
        name: entry_name(entry),
        is_dir,
        modified: meta.as_ref().and_then(modified),
        size: if is_dir {
            dir_size(&entry.path()).ok()
        } else {
            meta.map(|m| m.len())
        },
        game_started: false,
    }
}

fn dir_size(dir: &Path) -> Result<u64> {
    let mut size = 0;
    for entry in read_dir(dir)? {
        size += if is_dir(&entry) {
            dir_size(&entry.path())?
        } else {
            entry.metadata()?.len()
        };
    }
    Ok(size)
}

fn is_dir(entry: &DirEntry) -> bool {
    entry.file_type().is_ok_and(|t| t.is_dir())
}

fn entry_name(entry: &DirEntry) -> String {
    entry.file_name().to_string_lossy().into_owned()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn modified(meta: &fs::Metadata) -> Option<u64> {
    let since = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(since.as_secs())
}

/// A body of what `write` writes, on a blocking thread, as the client takes
/// it. If `write` fails, so does the body, which breaks off the connection:
/// the client can tell that it doesn't have everything. `what` is for the
/// log then.
fn stream(what: String, write: impl FnOnce(&mut dyn Write) -> Result<()> + Send + 'static) -> Body {
    let (tx, mut rx) = mpsc::channel::<io::Result<Bytes>>(CHUNKS_AHEAD);
    tokio::task::spawn_blocking(move || {
        let mut out = BufWriter::with_capacity(CHUNK, Chunks(tx.clone()));
        let result = write(&mut out).and_then(|()| Ok(out.flush()?));
        if let Err(e) = result
            // Otherwise the client went away, which is no news.
            && !tx.is_closed()
        {
            crate::log::info(format!("{what}: {e:#}"));
            let _ = tx.blocking_send(Err(io::Error::other(format!("{e:#}"))));
        }
    });
    Body::from_stream(futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx)))
}

/// Sends what is written to it, waiting while the client is behind. Fails
/// once the client is gone.
struct Chunks(mpsc::Sender<io::Result<Bytes>>);

impl Write for Chunks {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .blocking_send(Ok(Bytes::copy_from_slice(buf)))
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Writes the folder `dir` to `out` as a zip, in a folder `name`.
fn write_zip(dir: &Path, name: &str, out: &mut dyn Write) -> Result<()> {
    // Dropping a ZipWriter finishes the zip, which must not happen after an
    // error: it would make a zip that opens fine but lacks files. So what
    // it writes from then on is discarded.
    let failed = std::cell::Cell::new(false);
    let mut zip = ZipWriter::new_stream(Until {
        out,
        failed: &failed,
    });
    let result = add_dir(&mut zip, dir, name);
    if result.is_err() {
        failed.set(true);
        return result;
    }
    zip.finish().context("finishing the zip")?;
    Ok(())
}

/// Writes to `out` until something `failed`.
struct Until<'a> {
    out: &'a mut dyn Write,
    failed: &'a std::cell::Cell<bool>,
}

impl Write for Until<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.failed.get() {
            return Ok(buf.len());
        }
        self.out.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.failed.get() {
            return Ok(());
        }
        self.out.flush()
    }
}

/// Adds the files in `dir` as `name/...`, but no entries for the folders
/// themselves: the zip crate writes those wrongly when it can't seek (they
/// say that their size follows, and it doesn't), and then e.g. `unzip`
/// refuses the whole zip. So empty folders are left out.
fn add_dir<W: Write>(zip: &mut ZipWriter<StreamWriter<W>>, dir: &Path, name: &str) -> Result<()> {
    let mut entries = read_dir(dir)?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let name = format!("{name}/{}", entry_name(&entry));
        if is_dir(&entry) {
            add_dir(zip, &path, &name)?;
            continue;
        }
        let reading = || format!("reading {}", path.display());
        let mut file = File::open(&path).with_context(reading)?;
        let meta = file.metadata().with_context(reading)?;
        let mut options =
            SimpleFileOptions::default().large_file(meta.len() >= u64::from(u32::MAX));
        if let Some(time) = modified(&meta).and_then(zip_time) {
            options = options.last_modified_time(time);
        }
        zip.start_file(name, options)?;
        io::copy(&mut file, zip).with_context(reading)?;
    }
    Ok(())
}

/// `secs` since 1970 as a zip has it, or None before 1980, where its times
/// start. Zips don't say which time zone they're in; this is UTC, like the
/// backups' names.
fn zip_time(secs: u64) -> Option<zip::DateTime> {
    let (year, month, day, h, m, s) = utc_parts(secs);
    zip::DateTime::from_date_and_time(
        year.try_into().ok()?,
        month as u8,
        day as u8,
        h as u8,
        m as u8,
        s as u8,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use axum::body::to_bytes;

    use super::*;

    const OLD: &str = "saves-2026-12-12_20-41-17Z";
    const NEW: &str = "saves-2026-12-19_14-03-05Z";

    /// Two backups, and other things that aren't.
    fn fake_backups() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("save-backups");
        for path in [
            format!("{OLD}/saved-games/3ad85aea"),
            format!("{NEW}/saved-games/3ad85aea"),
            format!("{NEW}/saved-games/Index"),
            format!("{NEW}/steam-userdata-111/remote/3ad85aea-1"),
            format!("{NEW}/skipped.txt"),
            ".partial-saves-2026-12-20_08-00-00Z/saved-games/3ad85aea".to_owned(),
            "other/file".to_owned(),
            "saves-file".to_owned(),
        ] {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "0123456789").unwrap();
        }
        fs::create_dir(dir.join(NEW).join("empty")).unwrap();
        fs::write(tmp.path().join("secret"), "secret").unwrap();
        tmp
    }

    fn names(entries: &[BackupEntry]) -> Vec<&str> {
        entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn lists_complete_backups_newest_first() {
        let tmp = fake_backups();
        let entries = list(&tmp.path().join("save-backups"), "").unwrap();
        assert_eq!(names(&entries), [NEW, OLD]);
        assert_eq!(entries[0].size, Some(40));
        assert!(entries[0].is_dir && entries[0].modified.is_some());
        assert_eq!(entries[1].size, Some(10));
    }

    #[test]
    fn tells_which_backups_the_game_started_during() {
        let tmp = fake_backups();
        let dir = tmp.path().join("save-backups");
        fs::write(dir.join(OLD).join(GAME_STARTED_FILE), "").unwrap();
        let entries = list(&dir, "").unwrap();
        assert_eq!(names(&entries), [NEW, OLD]);
        assert!(!entries[0].game_started);
        assert!(entries[1].game_started);
    }

    #[test]
    fn lists_folders_first() {
        let tmp = fake_backups();
        let dir = tmp.path().join("save-backups");
        let entries = list(&dir, NEW).unwrap();
        assert_eq!(
            names(&entries),
            ["empty", "saved-games", "steam-userdata-111", "skipped.txt"]
        );
        assert_eq!(entries[0].size, Some(0));
        assert_eq!(entries[1].size, Some(20));
        assert!(!entries[3].is_dir);
        let entries = list(&dir, &format!("{NEW}/saved-games")).unwrap();
        assert_eq!(names(&entries), ["3ad85aea", "Index"]);
    }

    #[test]
    fn no_backups_yet_is_an_empty_list() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(list(&tmp.path().join("missing"), "").unwrap(), []);
    }

    #[tokio::test]
    async fn stays_in_the_backups() {
        let tmp = fake_backups();
        let dir = tmp.path().join("save-backups");
        let secret = tmp.path().join("secret").display().to_string();
        for path in [
            "..",
            "../secret",
            "/",
            "//",
            &secret,
            "C:",
            "C:\\",
            "other",
            "other/file",
            "saves-file",
            ".partial-saves-2026-12-20_08-00-00Z",
            &format!("{NEW}/"),
            &format!("{NEW}/."),
            &format!("{NEW}/../../secret"),
            &format!("{NEW}\\saved-games"),
            &format!("{NEW}/skipped.txt/x"),
            &format!("{NEW}/skipped.txt::$DATA"),
            &format!("{NEW}/missing"),
        ] {
            assert!(
                matches!(list(&dir, path), Err(OpenError::NotFound)),
                "{path}"
            );
            assert!(
                matches!(open_file(&dir, path), Err(OpenError::NotFound)),
                "{path}"
            );
            assert!(
                matches!(zip(&dir, path), Err(OpenError::NotFound)),
                "{path}"
            );
        }
        // A file isn't listed, a folder isn't sent as a file, and only a
        // whole backup is zipped.
        let file = format!("{NEW}/skipped.txt");
        assert!(matches!(list(&dir, &file), Err(OpenError::NotFound)));
        assert!(matches!(open_file(&dir, NEW), Err(OpenError::NotFound)));
        let folder = format!("{NEW}/saved-games");
        assert!(matches!(zip(&dir, &folder), Err(OpenError::NotFound)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn follows_no_links() {
        let tmp = fake_backups();
        let dir = tmp.path().join("save-backups");
        let link = |to: &Path, at: &str| std::os::unix::fs::symlink(to, dir.join(at)).unwrap();
        link(tmp.path(), &format!("{OLD}/link"));
        link(&tmp.path().join("secret"), &format!("{OLD}/file-link"));
        link(tmp.path(), "saves-link");

        assert_eq!(names(&list(&dir, "").unwrap()), [NEW, OLD]);
        assert_eq!(names(&list(&dir, OLD).unwrap()), ["saved-games"]);
        for path in ["file-link", "link/secret"] {
            let path = format!("{OLD}/{path}");
            assert!(matches!(open_file(&dir, &path), Err(OpenError::NotFound)));
        }
        let body = to_bytes(zip(&dir, OLD).unwrap(), usize::MAX).await.unwrap();
        let zip = zip::ZipArchive::new(io::Cursor::new(body)).unwrap();
        assert!(zip.file_names().all(|n| !n.contains("link")));
    }

    #[tokio::test]
    async fn sends_a_file() {
        let tmp = fake_backups();
        let dir = tmp.path().join("save-backups");
        // More than the chunks that wait for the client.
        let big: Vec<u8> = (0..CHUNK * (CHUNKS_AHEAD + 3) + 7)
            .map(|i| (i % 251) as u8)
            .collect();
        fs::write(dir.join(OLD).join("saved-games/b\u{e9} g"), &big).unwrap();
        let file = open_file(&dir, &format!("{OLD}/saved-games/b\u{e9} g")).unwrap();
        assert_eq!(file.name, "b\u{e9} g");
        assert_eq!(file.len, big.len() as u64);
        assert_eq!(to_bytes(file.body, usize::MAX).await.unwrap(), big);
    }

    #[tokio::test]
    async fn zips_a_backup() {
        let tmp = fake_backups();
        let dir = tmp.path().join("save-backups");
        let body = to_bytes(zip(&dir, NEW).unwrap(), usize::MAX).await.unwrap();
        let mut zip = zip::ZipArchive::new(io::Cursor::new(body)).unwrap();
        let names: Vec<_> = zip.file_names().map(str::to_owned).collect();
        assert_eq!(
            names,
            [
                "saved-games/3ad85aea",
                "saved-games/Index",
                "skipped.txt",
                "steam-userdata-111/remote/3ad85aea-1",
            ]
            .map(|n| format!("{NEW}/{n}"))
        );
        let mut file = zip.by_name(&format!("{NEW}/saved-games/Index")).unwrap();
        assert!(file.last_modified().unwrap().year() >= 2024);
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        assert_eq!(text, "0123456789");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_zip_breaks_off() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = fake_backups();
        let dir = tmp.path().join("save-backups");
        let unreadable = dir.join(NEW).join("skipped.txt");
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
        // Root can still read it, in which case there is nothing to test.
        if File::open(&unreadable).is_ok() {
            return;
        }
        assert!(to_bytes(zip(&dir, NEW).unwrap(), usize::MAX).await.is_err());

        // What was written is not a zip that opens without the file.
        let mut out = Vec::new();
        write_zip(&dir.join(NEW), NEW, &mut out).unwrap_err();
        assert!(!out.is_empty());
        assert!(zip::ZipArchive::new(io::Cursor::new(out)).is_err());
    }
}
