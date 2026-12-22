//! The types that the server and the web page exchange as JSON.

use serde::{Deserialize, Serialize};

/// The fewest digits a PIN may have.
pub const MIN_PIN_LEN: usize = 4;
/// The most digits a PIN may have.
pub const MAX_PIN_LEN: usize = 32;
/// The longest mod id accepted, well within Windows' path limit once it is
/// a folder name under the game's folder.
pub const MAX_MOD_ID_LEN: usize = 64;
/// The largest mod zip the server takes, in bytes.
pub const MAX_UPLOAD_BYTES: u64 = 512 << 20;

/// Names Windows reserves for devices, which can't be folder names there,
/// in lower case. They are reserved with any extension too (`con.txt`),
/// but mod ids have no dots. The superscript `COM¹` and the like can't
/// occur in ids, since they are ASCII.
pub const WINDOWS_RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com0", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
    "com8", "com9", "lpt0", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// One installed mod, enabled or not: an EML or Greeneye mod's folder, or an
/// ASI mod's files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModInfo {
    /// Which loader loads it.
    #[serde(default)]
    pub kind: ModKind,
    /// What the API identifies the mod by. For an EML mod, its folder's
    /// name, which EML expects to equal the manifest's `id`, but folders
    /// put there by hand may differ. For an ASI mod, its `.asi` file's
    /// name without the extension, in lower case. For a Greeneye mod, its
    /// folder's name in lower case.
    pub folder: String,
    /// The manifest's `id`, if it could be read.
    pub id: Option<String>,
    /// The manifest's `name`, or the folder's when there is none.
    pub name: String,
    pub version: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub authors: Vec<String>,
    /// Whether the folder is in `mods/`, where EML loads it from, or an ASI
    /// mod's `.asi` files aren't renamed to `.asi.disabled`, or a Greeneye
    /// mod's `mod.json` doesn't say `"enabled": false`.
    pub enabled: bool,
    /// Why the mod might not load, e.g. a missing or broken `mod.json`.
    pub problem: Option<String>,
}

/// The loader a mod is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModKind {
    /// EML: a folder with a `mod.json` in `<game>/mods/`.
    #[default]
    Eml,
    /// The Ultimate ASI Loader: `.asi` files, usually in `<game>/Scripts/`,
    /// with any files of theirs.
    Asi,
    /// The Greeneye Loader: a folder with a `mod.json` and a DLL in
    /// `<game>/greeneye/`, maybe with files in other folders there.
    Greeneye,
}

/// What the page needs before anyone logs in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub logged_in: bool,
    /// No PIN has been set yet.
    pub needs_setup: bool,
    /// The request came from the PC itself, the only place a PIN may be set
    /// up from.
    pub setup_allowed: bool,
    /// The address phones on the home network reach the server at, for
    /// requests from the PC itself.
    pub lan_url: Option<String>,
    /// The page's address on the PC itself, where the PIN is set, e.g.
    /// `http://localhost:8787/`. Another device can't work it out from its
    /// own address, which behind `--proxied-as` has no port.
    #[serde(default)]
    pub local_url: Option<String>,
}

/// The state of the game and its mod loader.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// The game's folder, if it was found.
    pub game_dir: Option<String>,
    /// Which EML, if any, is in the game's folder.
    pub eml: Eml,
    /// The EML version the server installs, e.g. `0.2.0`.
    pub eml_version: String,
    /// Whether the Ultimate ASI Loader, which ASI mods need, is in the
    /// game's folder.
    #[serde(default)]
    pub asi_loader: AsiLoader,
    /// The Ultimate ASI Loader version the server installs, e.g. `10.1.4`.
    #[serde(default)]
    pub asi_loader_version: String,
    /// Whether the Greeneye Loader, which Greeneye mods need, is in the
    /// game's folder.
    #[serde(default)]
    pub greeneye_loader: GreeneyeLoader,
    /// Whether the game is running. It reads mods only when it starts, so
    /// the server refuses changes meanwhile.
    pub game_running: bool,
    /// Whether the server runs on Windows. Elsewhere the game runs under
    /// Proton, where EML needs a Steam launch option.
    pub windows: bool,
    /// The folder on the PC that save backups go into, each in a new
    /// folder of its own.
    #[serde(default)]
    pub save_backups_dir: String,
}

/// EML, the mod loader, in the game's folder: a proxy DLL that the game
/// loads instead of Windows' own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Eml {
    /// Neither `dbghelp.dll` nor `dinput8.dll` is there.
    Missing,
    /// `dbghelp.dll` is the EML version the server installs.
    Current,
    /// `dbghelp.dll` is some other file, e.g. another EML version or
    /// another tool's DLL.
    Other,
    /// `dinput8.dll` is there, the name EML's docs suggest if `dbghelp.dll`
    /// gives trouble or another tool uses it, and `dbghelp.dll` isn't the
    /// pinned EML. The server leaves both alone. The Ultimate ASI Loader,
    /// which also goes by that name, doesn't count.
    Dinput8,
    /// The server couldn't tell, e.g. because `dbghelp.dll` couldn't be
    /// read. Its log says why.
    Unknown,
}

/// The Ultimate ASI Loader in the game's folder: a proxy `dinput8.dll`
/// that loads ASI mods, `.asi` files in the game's `scripts` or `plugins`
/// folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AsiLoader {
    /// There's no `dinput8.dll`.
    #[default]
    Missing,
    /// `dinput8.dll` is the Ultimate ASI Loader, in any version.
    Installed,
    /// `dinput8.dll` is another tool's, e.g. EML or Kiln. The server leaves
    /// it alone, so the ASI loader can't be installed.
    Taken,
    /// The server couldn't tell, e.g. because `dinput8.dll` couldn't be
    /// read. Its log says why.
    Unknown,
}

/// The Greeneye Loader in the game's folder: a proxy DLL that loads the mods
/// in the `greeneye` folder. It comes with each mod's zip.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GreeneyeLoader {
    #[default]
    Missing,
    Installed {
        /// Empty if the file doesn't say.
        version: String,
        /// The name it's there by, e.g. `dbgcore.dll`.
        file: String,
    },
    /// Another tool's DLL, this one, has the name the loader is installed
    /// by. The server leaves it alone.
    Taken { file: String },
    /// The server couldn't tell, e.g. because a DLL couldn't be read. Its
    /// log says why.
    Unknown,
}

/// What installing EML or the Ultimate ASI Loader did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmlInstallResult {
    /// The version installed.
    pub version: String,
    /// Where the `dbghelp.dll` it replaced was moved, if there was one. The
    /// ASI loader never replaces anything.
    pub backup: Option<String>,
    /// Where the save games were backed up first, if any were found.
    #[serde(default)]
    pub saves_backup: Option<String>,
    /// The Steam Cloud copies left out of the saves backup, by their
    /// folder in it, e.g. `steam-userdata-111`. The backup's `skipped.txt`
    /// says why.
    #[serde(default)]
    pub saves_skipped: Vec<String>,
    /// Whether it was installed now, rather than already there, in which
    /// case nothing was backed up.
    #[serde(default)]
    pub installed: bool,
}

/// What backing up the save games did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavesBackupResult {
    /// The folder the saves were copied to, or none if no save folder was
    /// found.
    pub backup: Option<String>,
    /// The Steam Cloud copies left out of the backup, as in
    /// [`EmlInstallResult::saves_skipped`].
    #[serde(default)]
    pub skipped: Vec<String>,
}

/// A file or folder in the save backups.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupEntry {
    pub name: String,
    pub is_dir: bool,
    /// When it last changed, in seconds since 1970, if that's known.
    pub modified: Option<u64>,
    /// In bytes; for a folder, of all the files in it. None if it couldn't
    /// be told, e.g. because a folder can't be read.
    pub size: Option<u64>,
    /// For a whole backup, whether the game started while it was being
    /// made, so that it may hold a half-written save.
    #[serde(default)]
    pub game_started: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinRequest {
    pub pin: String,
}

/// What an upload installed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallResult {
    /// The folders of the mods installed, in the zip's order.
    pub installed: Vec<String>,
    /// Those of them that replaced a mod with the same id, whose old copy
    /// was moved to `mods-backup/`.
    pub replaced: Vec<String>,
    /// The files in the zip that weren't installed, e.g. a README, or the
    /// ASI loader an ASI mod came with, by their paths in the zip.
    #[serde(default)]
    pub left_out: Vec<String>,
    /// The Greeneye Loader's version, if it was installed or updated from
    /// the zip. The save games are backed up first.
    #[serde(default)]
    pub greeneye_loader: Option<String>,
    /// Where the save games were backed up, as in
    /// [`EmlInstallResult::saves_backup`].
    #[serde(default)]
    pub saves_backup: Option<String>,
    /// As in [`EmlInstallResult::saves_skipped`].
    #[serde(default)]
    pub saves_skipped: Vec<String>,
    /// The settings files of an ASI mod that were kept, because they were
    /// changed or written on the PC, rather than replaced with the zip's or
    /// removed, by their paths in the game's folder.
    #[serde(default)]
    pub kept_settings: Vec<String>,
    /// The other files that were replaced along with an ASI or Greeneye mod
    /// installed by hand, and a Greeneye mod's files that no upload put
    /// there or that have changed since, by their paths in the game's
    /// folder. It isn't known whether they were that mod's.
    #[serde(default)]
    pub replaced_files: Vec<String>,
    /// The `.asi` files of a replaced ASI mod that the zip has none of the
    /// same name for, so that they're only in `mods-backup/` now, by their
    /// paths in the game's folder.
    #[serde(default)]
    pub removed_plugins: Vec<String>,
}

/// What deleting a Greeneye mod deletes besides what an upload installed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtraFiles {
    /// The files that no upload is known to have put there, by their paths in
    /// the game's folder, biggest first: settings and logs the mod wrote in
    /// its own folder, but maybe also another mod's files that were copied
    /// there by hand. Also the mod's files that were there before it or have
    /// changed since, except for changed settings in its own folder.
    pub files: Vec<String>,
}

/// The body of every failed API request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
    /// For an upload refused because these mods are already installed:
    /// sending it again with `?replace=true` replaces them. For an EML
    /// install refused because another `dbghelp.dll` is there, that file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
    /// The `.asi` files that replacing those mods removes, because the zip
    /// has none of the same name. They may be another mod's main file, see
    /// [`InstallResult::removed_plugins`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removes: Vec<String>,
}

/// Whether `pin` is acceptable as a new PIN: only digits,
/// [`MIN_PIN_LEN`] to [`MAX_PIN_LEN`] of them.
pub fn valid_pin(pin: &str) -> bool {
    (MIN_PIN_LEN..=MAX_PIN_LEN).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit())
}

/// Whether `id` is a valid EML mod id: lowercase letters, digits, `-` and
/// `_`, starting with a letter. The server makes it a folder name, so it
/// also mustn't be longer than [`MAX_MOD_ID_LEN`] or a name Windows
/// reserves, like `con` or `nul`.
pub fn valid_mod_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    id.len() <= MAX_MOD_ID_LEN
        && !WINDOWS_RESERVED.contains(&id)
        && matches!(bytes.next(), Some(b'a'..=b'z'))
        && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_ids() {
        assert!(valid_mod_id("a"));
        assert!(valid_mod_id("better_bags-2"));
        assert!(!valid_mod_id(""));
        assert!(!valid_mod_id("2fast"));
        assert!(!valid_mod_id("Caps"));
        assert!(!valid_mod_id("dot.dot"));
        assert!(!valid_mod_id("../evil"));
        assert!(!valid_mod_id("a/b"));
    }

    #[test]
    fn mod_ids_are_valid_folder_names_on_windows() {
        for id in [
            "con", "prn", "aux", "nul", "com0", "com1", "com9", "lpt0", "lpt1", "lpt9",
        ] {
            assert!(!valid_mod_id(id), "{id}");
        }
        assert!(valid_mod_id("console"));
        assert!(valid_mod_id("com10"));
        assert!(valid_mod_id("nul-mod"));
        assert!(valid_mod_id(&"a".repeat(MAX_MOD_ID_LEN)));
        assert!(!valid_mod_id(&"a".repeat(MAX_MOD_ID_LEN + 1)));
    }

    #[test]
    fn pins() {
        assert!(valid_pin("1234"));
        assert!(!valid_pin("123"));
        assert!(!valid_pin("12a4"));
        assert!(valid_pin(&"1".repeat(MAX_PIN_LEN)));
        assert!(!valid_pin(&"1".repeat(MAX_PIN_LEN + 1)));
    }

    #[test]
    fn api_error_omits_empty_conflicts() {
        let e = ApiError {
            error: "x".into(),
            conflicts: vec![],
            removes: vec![],
        };
        assert_eq!(serde_json::to_string(&e).unwrap(), r#"{"error":"x"}"#);
        let back: ApiError = serde_json::from_str(r#"{"error":"x"}"#).unwrap();
        assert_eq!(back, e);
    }
}
