//! Finding where Steam installed Enshrouded.

use std::path::{Path, PathBuf};

/// The folder Steam installs Enshrouded (app 1203620) in, under a library's
/// `steamapps/common`.
const GAME_FOLDER: &str = "Enshrouded";

/// The game's folder in the first Steam library that has it.
pub fn find() -> Option<PathBuf> {
    steam_roots()
        .iter()
        .flat_map(|root| libraries(root))
        .map(|lib| lib.join("steamapps").join("common").join(GAME_FOLDER))
        .find(|dir| is_game_dir(dir))
}

/// Whether `dir` looks like an Enshrouded installation.
pub fn is_game_dir(dir: &Path) -> bool {
    dir.join("enshrouded.exe").is_file()
}

/// Where Steam itself may be installed.
pub(crate) fn steam_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(windows)]
    {
        if let Some(p) = registry_steam_path() {
            roots.push(p);
        }
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Some(p) = std::env::var_os(var) {
                roots.push(PathBuf::from(p).join("Steam"));
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = dirs::home_dir() {
            roots.push(home.join(".local/share/Steam"));
            roots.push(home.join(".steam/steam"));
            roots.push(home.join(".steam/root"));
            roots.push(home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"));
            roots.push(home.join("snap/steam/common/.local/share/Steam"));
        }
    }
    roots
}

/// Steam's own record of where it's installed, which it keeps up to date.
#[cfg(windows)]
fn registry_steam_path() -> Option<PathBuf> {
    use std::os::windows::process::CommandExt as _;
    // Not a console app, so `reg` mustn't flash a window.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("reg")
        .args(["query", r"HKCU\Software\Valve\Steam", "/v", "SteamPath"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    // Piped, `reg` writes in the console's OEM code page, not UTF-8, so a
    // path with non-ASCII characters comes out garbled. It then isn't found,
    // and the search falls back to the usual places; --game-dir (or
    // install.ps1 -GameDir) covers that case.
    let text = String::from_utf8_lossy(&out.stdout);
    // "    SteamPath    REG_SZ    c:/program files (x86)/steam"
    let line = text.lines().find(|l| l.contains("SteamPath"))?;
    let (_, value) = line.split_once("REG_SZ")?;
    Some(PathBuf::from(value.trim()))
}

/// Every library of the Steam installed at `root`: itself, and those
/// listed in its `steamapps/libraryfolders.vdf`.
fn libraries(root: &Path) -> Vec<PathBuf> {
    let mut libs = vec![root.to_path_buf()];
    if let Ok(vdf) = std::fs::read_to_string(root.join("steamapps").join("libraryfolders.vdf")) {
        for lib in library_paths(&vdf) {
            if !libs.contains(&lib) {
                libs.push(lib);
            }
        }
    }
    libs
}

/// The `"path"` values in a `libraryfolders.vdf`, which look like
/// `"path" "D:\\SteamLibrary"`, with tabs between.
fn library_paths(vdf: &str) -> Vec<PathBuf> {
    vdf.lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("\"path\"")?;
            let value = rest.trim().strip_prefix('"')?.strip_suffix('"')?;
            Some(PathBuf::from(value.replace("\\\\", "\\")))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_library_folders() {
        let vdf = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"label"		""
		"apps"
		{
			"228980"		"401368093"
		}
	}
	"1"
	{
		"path"		"/home/me/Games/SteamLibrary"
		"apps"
		{
			"1203620"		"52934759012"
		}
	}
}
"#;
        assert_eq!(
            library_paths(vdf),
            [
                PathBuf::from(r"C:\Program Files (x86)\Steam"),
                PathBuf::from("/home/me/Games/SteamLibrary"),
            ]
        );
    }

    #[test]
    fn finds_the_game_in_a_second_library() {
        let tmp = tempfile::tempdir().unwrap();
        let steam = tmp.path().join("steam");
        let lib = tmp.path().join("lib");
        let game = lib.join("steamapps/common/Enshrouded");
        std::fs::create_dir_all(steam.join("steamapps")).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("enshrouded.exe"), "").unwrap();
        std::fs::write(
            steam.join("steamapps/libraryfolders.vdf"),
            format!(
                "\"libraryfolders\"\n{{\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
                lib.display()
            ),
        )
        .unwrap();
        let libs = libraries(&steam);
        assert_eq!(libs, [steam.clone(), lib]);
        let found = libs
            .iter()
            .map(|l| l.join("steamapps/common").join(GAME_FOLDER))
            .find(|d| is_game_dir(d));
        assert_eq!(found, Some(game));
    }
}
