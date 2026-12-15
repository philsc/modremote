//! The types that the server and the web page exchange as JSON.

use serde::{Deserialize, Serialize};

/// The fewest digits a PIN may have.
pub const MIN_PIN_LEN: usize = 4;

/// One mod folder, enabled or not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModInfo {
    /// The folder's name, which the API identifies the mod by. EML expects
    /// it to equal the manifest's `id`, but folders put there by hand may
    /// differ.
    pub folder: String,
    /// The manifest's `id`, if it could be read.
    pub id: Option<String>,
    /// The manifest's `name`, or the folder's when there is none.
    pub name: String,
    pub version: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub authors: Vec<String>,
    /// Whether the folder is in `mods/`, where EML loads it from.
    pub enabled: bool,
    /// Why the mod might not load, e.g. a missing or broken `mod.json`.
    pub problem: Option<String>,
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
}

/// The state of the game and its mod loader.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// The game's folder, if it was found.
    pub game_dir: Option<String>,
    /// Whether EML's proxy DLL is in the game's folder.
    pub eml_installed: bool,
    /// Whether the game is running. It reads mods only when it starts, so
    /// the server refuses changes meanwhile.
    pub game_running: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinRequest {
    pub pin: String,
}

/// What an upload installed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallResult {
    /// The folders of the mods installed, in the zip's order.
    pub installed: Vec<String>,
    /// Those of them that replaced a mod with the same id, whose old copy
    /// was moved to `mods-backup/`.
    pub replaced: Vec<String>,
}

/// The body of every failed API request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
    /// For an upload refused because these mods are already installed:
    /// sending it again with `?replace=true` replaces them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
}

/// Whether `pin` is acceptable as a new PIN: only digits, at least
/// [`MIN_PIN_LEN`] of them.
pub fn valid_pin(pin: &str) -> bool {
    pin.len() >= MIN_PIN_LEN && pin.len() <= 32 && pin.bytes().all(|b| b.is_ascii_digit())
}

/// Whether `id` is a valid EML mod id: lowercase letters, digits, `-` and
/// `_`, starting with a letter.
pub fn valid_mod_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z'))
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
    fn pins() {
        assert!(valid_pin("1234"));
        assert!(!valid_pin("123"));
        assert!(!valid_pin("12a4"));
        assert!(!valid_pin(&"1".repeat(33)));
    }

    #[test]
    fn api_error_omits_empty_conflicts() {
        let e = ApiError {
            error: "x".into(),
            conflicts: vec![],
        };
        assert_eq!(serde_json::to_string(&e).unwrap(), r#"{"error":"x"}"#);
        let back: ApiError = serde_json::from_str(r#"{"error":"x"}"#).unwrap();
        assert_eq!(back, e);
    }
}
