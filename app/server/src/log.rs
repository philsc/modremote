//! Messages for whoever runs the server: on stderr, or in a file when there
//! is no console, as for the Windows build.

use std::fmt::Display;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

static FILE: Mutex<Option<File>> = Mutex::new(None);

/// Sends later messages to `path` as well, appending.
pub fn to_file(path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    *FILE.lock().unwrap() = Some(file);
    Ok(())
}

pub fn info(msg: impl Display) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("[{secs}] {msg}");
    eprintln!("{line}");
    if let Some(file) = FILE.lock().unwrap().as_mut() {
        let _ = writeln!(file, "{line}");
    }
}
