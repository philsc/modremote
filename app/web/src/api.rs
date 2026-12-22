//! Requests to the server.

use std::future::Future;

use gloo_net::http::{Request, Response};
use modremote_core::{
    ApiError, EmlInstallResult, ExtraFiles, InstallResult, MAX_UPLOAD_BYTES, SavesBackupResult,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::closure::Closure;
use web_sys::{AbortController, AbortSignal};

/// How long a request and its answer may take before the page gives up on
/// it. Without a limit, a request that never ends, e.g. because the PC went
/// to sleep in the middle of it, would stop the polling for good, or leave
/// a change "Working…" until the page is reloaded.
const TIMEOUT_MS: i32 = 20_000;
/// An upload sends up to [`MAX_UPLOAD_BYTES`], maybe over slow Wi-Fi, and
/// the server installs it before it answers.
const UPLOAD_TIMEOUT_MS: i32 = 15 * 60 * 1000;
/// Copying the save games, which can be hundreds of MB with several
/// worlds and Steam Cloud's copies, on a slow disk.
const SAVES_TIMEOUT_MS: i32 = 5 * 60 * 1000;
/// Installing EML or the ASI loader means the PC downloads up to 20 MB
/// first, which curl on the server gives up on after 10 minutes, and then
/// backs up the save games.
const EML_TIMEOUT_MS: i32 = 11 * 60 * 1000 + SAVES_TIMEOUT_MS;

/// A request that failed: the server's error, or the network's (status 0).
#[derive(Clone, Debug)]
pub struct Failure {
    pub status: u16,
    pub message: String,
    pub conflicts: Vec<String>,
    pub removes: Vec<String>,
}

impl Failure {
    fn network(e: impl std::fmt::Display) -> Failure {
        Failure {
            status: 0,
            message: format!("Couldn't reach the server: {e}"),
            conflicts: Vec::new(),
            removes: Vec::new(),
        }
    }

    /// The request was given up on; see [`TIMEOUT_MS`].
    fn timeout() -> Failure {
        Failure {
            status: 0,
            message: "The server didn't answer in time.".into(),
            conflicts: Vec::new(),
            removes: Vec::new(),
        }
    }

    /// Adds `note` to a timeout's message, e.g. that the server may still
    /// finish what it was asked to do.
    fn note_if_timeout(mut self, note: &str) -> Failure {
        if self.status == 0 && self.message == Failure::timeout().message {
            self.message = format!("{} {note}", self.message);
        }
        self
    }

    /// The server answered with success, but its body couldn't be read.
    fn bad_answer(status: u16, e: impl std::fmt::Display) -> Failure {
        Failure {
            status,
            message: format!(
                "The server's answer couldn't be read ({e}). Reload the page in case the server was updated."
            ),
            conflicts: Vec::new(),
            removes: Vec::new(),
        }
    }
}

async fn check(resp: Result<Response, gloo_net::Error>) -> Result<Response, Failure> {
    let resp = resp.map_err(Failure::network)?;
    if resp.ok() {
        return Ok(resp);
    }
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    Err(match serde_json::from_str::<ApiError>(&text) {
        Ok(e) => Failure {
            status,
            message: capitalize(&e.error),
            conflicts: e.conflicts,
            removes: e.removes,
        },
        Err(_) if status == 413 => too_big(),
        Err(_) => Failure {
            status,
            message: format!("The server answered {status} {}", resp.status_text()),
            conflicts: Vec::new(),
            removes: Vec::new(),
        },
    })
}

fn too_big() -> Failure {
    Failure {
        status: 413,
        message: format!(
            "The zip is too big. The server takes zips of up to {} MiB.",
            MAX_UPLOAD_BYTES >> 20
        ),
        conflicts: Vec::new(),
        removes: Vec::new(),
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Aborts a request, and the reading of its answer, once it has taken too
/// long.
struct Deadline {
    controller: AbortController,
    timer: i32,
    _abort: Closure<dyn FnMut()>,
}

impl Deadline {
    fn new(ms: i32) -> Result<Deadline, Failure> {
        let controller = AbortController::new().map_err(js_failure)?;
        let abort = Closure::<dyn FnMut()>::new({
            let controller = controller.clone();
            move || controller.abort()
        });
        let timer = web_sys::window()
            .ok_or_else(|| js_failure("no window".into()))?
            .set_timeout_with_callback_and_timeout_and_arguments_0(
                abort.as_ref().unchecked_ref(),
                ms,
            )
            .map_err(js_failure)?;
        Ok(Deadline {
            controller,
            timer,
            _abort: abort,
        })
    }
}

impl Drop for Deadline {
    fn drop(&mut self) {
        if let Some(w) = web_sys::window() {
            w.clear_timeout_with_handle(self.timer);
        }
    }
}

/// Sends the request `build` makes and reads its answer with `read`, giving
/// up after `ms`.
async fn send<T, F>(
    ms: i32,
    build: impl FnOnce(&AbortSignal) -> Result<Request, gloo_net::Error>,
    read: impl FnOnce(Response) -> F,
) -> Result<T, Failure>
where
    F: Future<Output = Result<T, Failure>>,
{
    let deadline = Deadline::new(ms)?;
    let result = async {
        let req = build(&deadline.controller.signal()).map_err(Failure::network)?;
        let resp = check(req.send().await).await?;
        read(resp).await
    }
    .await;
    // An aborted request fails with the browser's AbortError, which says
    // less than this.
    result.map_err(|f| {
        if deadline.controller.signal().aborted() {
            Failure::timeout()
        } else {
            f
        }
    })
}

async fn read_json<T: DeserializeOwned>(resp: Response) -> Result<T, Failure> {
    resp.json()
        .await
        .map_err(|e| Failure::bad_answer(resp.status(), e))
}

async fn ignore(_: Response) -> Result<(), Failure> {
    Ok(())
}

pub async fn get_json<T: DeserializeOwned>(url: &str) -> Result<T, Failure> {
    send(
        TIMEOUT_MS,
        |s| Request::get(url).abort_signal(Some(s)).build(),
        read_json,
    )
    .await
}

pub async fn post_json(url: &str, body: &impl Serialize) -> Result<(), Failure> {
    send(
        TIMEOUT_MS,
        |s| Request::post(url).abort_signal(Some(s)).json(body),
        ignore,
    )
    .await
}

pub async fn post_empty(url: &str) -> Result<(), Failure> {
    send(
        TIMEOUT_MS,
        |s| Request::post(url).abort_signal(Some(s)).build(),
        ignore,
    )
    .await
}

pub async fn delete(url: &str) -> Result<(), Failure> {
    send(
        TIMEOUT_MS,
        |s| Request::delete(url).abort_signal(Some(s)).build(),
        ignore,
    )
    .await
}

/// Uploads a mod zip. If it has mods that are already installed, asks
/// whether to replace them and uploads it again if so.
pub async fn upload(file: web_sys::File) -> Result<Option<String>, Failure> {
    // Saves sending a zip the server would refuse anyway.
    if file.size() > MAX_UPLOAD_BYTES as f64 {
        return Err(too_big());
    }
    let attempt = |replace: bool| {
        let file = file.clone();
        async move {
            let form = web_sys::FormData::new().map_err(js_failure)?;
            form.append_with_blob_and_filename("file", &file, &file.name())
                .map_err(js_failure)?;
            let url = if replace {
                "/api/upload?replace=true"
            } else {
                "/api/upload"
            };
            send(
                UPLOAD_TIMEOUT_MS,
                |s| Request::post(url).abort_signal(Some(s)).body(form),
                read_json::<InstallResult>,
            )
            .await
        }
    };
    let result = match attempt(false).await {
        Ok(r) => r,
        Err(f) if f.status == 409 && !f.conflicts.is_empty() => {
            if !confirm(&replace_question(&f.conflicts, &f.removes)) {
                return Ok(Some("Nothing was installed.".into()));
            }
            attempt(true).await?
        }
        Err(f) => return Err(f),
    };
    Ok(Some(upload_note(&result)))
}

/// What the page asks before an upload replaces `mods`, which removes the
/// `.asi` files `removes`.
fn replace_question(mods: &[String], removes: &[String]) -> String {
    let mut question = format!(
        "Already installed: {}. Replace with the uploaded version?",
        mods.join(", ")
    );
    if !removes.is_empty() {
        question.push_str(&format!(
            " This removes {}, which the upload doesn't have.",
            removes.join(", ")
        ));
    }
    question.push_str(" The old copy is kept in mods-backup.");
    question
}

/// What the page says about an upload that installed `r`.
fn upload_note(r: &InstallResult) -> String {
    let mut note = format!("Installed {}.", r.installed.join(", "));
    if !r.replaced.is_empty() {
        note.push_str(&format!(" Replaced {}.", r.replaced.join(", ")));
    }
    if !r.removed_plugins.is_empty() {
        note.push_str(&format!(
            " Removed {}, which the upload doesn't have; the old files are in mods-backup.",
            r.removed_plugins.join(", ")
        ));
    }
    if !r.replaced_files.is_empty() {
        note.push_str(&format!(
            " Also replaced {}, which may have been another mod's; the old files are in mods-backup.",
            r.replaced_files.join(", ")
        ));
    }
    if !r.kept_settings.is_empty() {
        note.push_str(&format!(
            " Kept your settings in {}{}.",
            r.kept_settings.join(", "),
            if r.replaced.is_empty() {
                ""
            } else {
                "; the old copy of the mod is in mods-backup"
            }
        ));
    }
    if let Some(version) = &r.greeneye_loader {
        note.push_str(&format!(
            " Installed the Greeneye Loader v{version} from the zip."
        ));
        note.push_str(&saves_note(r.saves_backup.as_deref(), &r.saves_skipped));
    }
    if !r.left_out.is_empty() {
        note.push_str(&format!(
            " Left out of the zip: {}.",
            first_few(&r.left_out)
        ));
    }
    note
}

/// The first of `names`, and how many more there are.
fn first_few(names: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut text = names[..names.len().min(SHOWN)].join(", ");
    if names.len() > SHOWN {
        text.push_str(&format!(" and {} more", names.len() - SHOWN));
    }
    text
}

/// Asks whether to delete the Greeneye mod `id`, called `name`, and has the
/// server do it.
pub async fn delete_greeneye(id: String, name: String) -> Result<Option<String>, Failure> {
    let url = format!("/api/greeneye-mods/{}", encode(&id));
    let extra = get_json::<ExtraFiles>(&format!("{url}/extra-files")).await?;
    if !confirm(&delete_greeneye_question(&name, &extra.files)) {
        return Ok(None);
    }
    delete(&url).await?;
    Ok(Some(format!("Deleted {name}.")))
}

/// What the page asks before it deletes a Greeneye mod, along with the files
/// `extra`, which no upload is known to have put there.
fn delete_greeneye_question(name: &str, extra: &[String]) -> String {
    let mut question = format!("Delete {name}? Its files are removed for good, with its settings.");
    if !extra.is_empty() {
        question.push_str(&format!(
            " This also deletes files that didn't come from an uploaded zip or have changed since: {}. If any of them are another mod's, copied there by hand, move them away first.",
            first_few(extra)
        ));
    }
    question
}

/// Has the server download and install EML. `replace` says the user
/// already agreed to replace another `dbghelp.dll`.
pub async fn install_eml(replace: bool) -> Result<Option<String>, Failure> {
    let url = if replace {
        "/api/eml/install?replace=true"
    } else {
        "/api/eml/install"
    };
    let r = send(
        EML_TIMEOUT_MS,
        |s| Request::post(url).abort_signal(Some(s)).build(),
        read_json::<EmlInstallResult>,
    )
    .await?;
    Ok(Some(installed_note("EML", r)))
}

/// Has the server download and install the Ultimate ASI Loader.
pub async fn install_asi_loader() -> Result<Option<String>, Failure> {
    let r = send(
        EML_TIMEOUT_MS,
        |s| {
            Request::post("/api/asi-loader/install")
                .abort_signal(Some(s))
                .build()
        },
        read_json::<EmlInstallResult>,
    )
    .await?;
    Ok(Some(installed_note("The Ultimate ASI Loader", r)))
}

/// What the page says about installing `name`, e.g. `EML`.
fn installed_note(name: &str, r: EmlInstallResult) -> String {
    if !r.installed {
        return format!("{name} v{} is already installed.", r.version);
    }
    let mut note = format!("Installed {name} v{}.", r.version);
    note.push_str(&saves_note(r.saves_backup.as_deref(), &r.saves_skipped));
    if let Some(backup) = r.backup {
        note.push_str(&format!(" The old dbghelp.dll was moved to {backup}."));
    }
    note
}

/// What the page says about the saves backup made before a loader was
/// installed.
fn saves_note(backup: Option<&str>, skipped: &[String]) -> String {
    match backup {
        Some(saves) => format!(
            " The save games were backed up to {saves} first.{}",
            skipped_note(skipped)
        ),
        None => " No save games were found, so none were backed up.".into(),
    }
}

/// What the page says about the Steam Cloud copies left out of a saves
/// backup, if any were.
fn skipped_note(skipped: &[String]) -> String {
    if skipped.is_empty() {
        return String::new();
    }
    format!(
        " Steam Cloud's copies in {} were left out; skipped.txt in the backup says why. The game's own saves are all there.",
        skipped.join(", ")
    )
}

/// Has the server copy the save games into a new folder in `backups_dir`,
/// the folder the status names.
pub async fn back_up_saves(backups_dir: String) -> Result<Option<String>, Failure> {
    let r = send(
        SAVES_TIMEOUT_MS,
        |s| {
            Request::post("/api/saves/backup")
                .abort_signal(Some(s))
                .build()
        },
        read_json::<SavesBackupResult>,
    )
    .await
    // The server doesn't stop when the page gives up.
    .map_err(|f| {
        f.note_if_timeout(&format!(
            "The backup may still finish on the PC, in a new folder in {backups_dir}."
        ))
    })?;
    Ok(Some(match r.backup {
        Some(dir) => format!(
            "Backed up the save games to {dir}.{}",
            skipped_note(&r.skipped)
        ),
        None => "No save games were found, so there was nothing to back up.".into(),
    }))
}

fn js_failure(e: wasm_bindgen::JsValue) -> Failure {
    Failure {
        status: 0,
        message: format!("The browser refused: {e:?}"),
        conflicts: Vec::new(),
        removes: Vec::new(),
    }
}

pub fn confirm(question: &str) -> bool {
    web_sys::window()
        .and_then(|w| w.confirm_with_message(question).ok())
        .unwrap_or(false)
}

/// Escapes a file or folder name for a URL path segment or a query value.
pub fn encode(segment: &str) -> String {
    let mut out = String::new();
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Undoes [`encode`]. A `%` that no escape follows is kept as it is.
pub fn decode(segment: &str) -> String {
    let hex = |b: Option<&u8>| b.and_then(|b| (*b as char).to_digit(16));
    let bytes = segment.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match (bytes[i], hex(bytes.get(i + 1)), hex(bytes.get(i + 2))) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                i += 3;
            }
            (b, _, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_segments() {
        assert_eq!(encode("better_bags-2"), "better_bags-2");
        assert_eq!(encode("My Mod/1"), "My%20Mod%2F1");
        assert_eq!(encode("é"), "%C3%A9");
    }

    #[test]
    fn decodes_segments() {
        for s in ["better_bags-2", "My Mod/1", "é", "100%", "%zz"] {
            assert_eq!(decode(&encode(s)), s);
        }
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("%zz"), "%zz");
    }

    #[test]
    fn notes_what_an_upload_did() {
        let r = InstallResult {
            installed: vec!["Example".into()],
            replaced: vec!["Example".into()],
            left_out: (1..=7).map(|n| format!("f{n}")).collect(),
            kept_settings: vec!["Scripts/Example.ini".into()],
            ..InstallResult::default()
        };
        assert_eq!(
            upload_note(&r),
            "Installed Example. Replaced Example. Kept your settings in Scripts/Example.ini; the old copy of the mod is in mods-backup. Left out of the zip: f1, f2, f3, f4, f5 and 2 more."
        );
        let r = InstallResult {
            replaced: Vec::new(),
            left_out: Vec::new(),
            ..r
        };
        assert_eq!(
            upload_note(&r),
            "Installed Example. Kept your settings in Scripts/Example.ini."
        );
        let r = InstallResult {
            replaced: vec!["Example".into()],
            kept_settings: Vec::new(),
            replaced_files: vec!["Scripts/shared.dll".into()],
            ..r
        };
        assert_eq!(
            upload_note(&r),
            "Installed Example. Replaced Example. Also replaced Scripts/shared.dll, which may have been another mod's; the old files are in mods-backup."
        );
        let r = InstallResult {
            replaced_files: Vec::new(),
            removed_plugins: vec!["Scripts/Other.asi".into()],
            ..r
        };
        assert_eq!(
            upload_note(&r),
            "Installed Example. Replaced Example. Removed Scripts/Other.asi, which the upload doesn't have; the old files are in mods-backup."
        );
    }

    #[test]
    fn notes_the_greeneye_loader() {
        let r = InstallResult {
            installed: vec!["Example".into()],
            greeneye_loader: Some("1.2.5".into()),
            saves_backup: Some("/saves/1".into()),
            ..InstallResult::default()
        };
        assert_eq!(
            upload_note(&r),
            "Installed Example. Installed the Greeneye Loader v1.2.5 from the zip. The save games were backed up to /saves/1 first."
        );
    }

    #[test]
    fn asks_before_deleting_a_greeneye_mod() {
        assert_eq!(
            delete_greeneye_question("Example", &[]),
            "Delete Example? Its files are removed for good, with its settings."
        );
        let q = delete_greeneye_question("Example", &["greeneye/example/world.pak".into()]);
        assert!(
            q.contains("changed since: greeneye/example/world.pak."),
            "{q}"
        );
    }

    #[test]
    fn asks_before_replacing() {
        let mods = ["Example".to_owned()];
        assert_eq!(
            replace_question(&mods, &[]),
            "Already installed: Example. Replace with the uploaded version? The old copy is kept in mods-backup."
        );
        assert_eq!(
            replace_question(&mods, &["Scripts/Other.asi".to_owned()]),
            "Already installed: Example. Replace with the uploaded version? This removes Scripts/Other.asi, which the upload doesn't have. The old copy is kept in mods-backup."
        );
    }

    #[test]
    fn capitalizes() {
        assert_eq!(capitalize("log in first"), "Log in first");
        assert_eq!(capitalize(""), "");
    }
}
