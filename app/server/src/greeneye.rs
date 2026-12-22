//! The Greeneye Loader: telling whether it's in the game's folder, and
//! which version.
//!
//! It is a proxy DLL next to `enshrouded.exe` that loads the mods in
//! `<game>/greeneye/`. Unlike EML and the Ultimate ASI Loader, it isn't
//! downloaded: every mod's zip comes with it, and an upload installs that
//! copy (see [`crate::greeneye_mods`]).

use std::cmp::Ordering;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use modremote_core::GreeneyeLoader;

use crate::eml::DINPUT8;
use crate::mods::Game;

/// The names the game or Windows loads the loader by. The first is the one
/// its mods' zips use, the second the only one that works under Proton.
pub const NAMES: [&str; 4] = ["dbgcore.dll", DINPUT8, "umpdc.dll", "cfgmgr32.dll"];

/// What the loader calls itself in its version resource, in every version.
const PRODUCT: &str = "Greeneye Loader";
/// More than the loader's size, which is about 400 KB. Bigger DLLs, such as
/// EML's 20 MB, aren't read.
const MAX_BYTES: u64 = 8 << 20;

/// The name the loader is installed by. Wine never loads `dbgcore.dll`.
pub fn install_name(windows: bool) -> &'static str {
    if windows { NAMES[0] } else { DINPUT8 }
}

/// The version of the Greeneye Loader at `path`, empty if it doesn't say,
/// or `None` if the file is something else.
pub fn loader_version(path: &Path) -> Result<Option<String>> {
    let context = || format!("reading {}", path.display());
    if fs::metadata(path).with_context(context)?.len() > MAX_BYTES {
        return Ok(None);
    }
    let bytes = fs::read(path).with_context(context)?;
    if version_string(&bytes, "ProductName").as_deref() != Some(PRODUCT) {
        return Ok(None);
    }
    Ok(Some(
        version_string(&bytes, "ProductVersion").unwrap_or_default(),
    ))
}

/// The value of `key` in a DLL's version resource. There, each is a `String`
/// structure: its length, its value's length in characters with the final
/// zero, the type 1 for text, the key, zeros up to a multiple of four bytes,
/// and the value, all in UTF-16. The key alone also occurs elsewhere in the
/// loader, which looks for it in other DLLs.
fn version_string(bytes: &[u8], key: &str) -> Option<String> {
    let needle: Vec<u8> = key
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    let u16s = |b: &[u8]| -> Vec<u16> {
        b.as_chunks()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect()
    };
    const HEADER: usize = 6;
    for (at, w) in bytes.windows(needle.len()).enumerate().skip(HEADER) {
        if w != needle {
            continue;
        }
        let [_, len, 1] = u16s(&bytes[at - HEADER..at])[..] else {
            continue;
        };
        let start = (HEADER + needle.len()).next_multiple_of(4) - HEADER + at;
        let Some(value) = bytes.get(start..start + usize::from(len) * 2) else {
            continue;
        };
        let value = String::from_utf16_lossy(&u16s(value));
        return Some(value.trim_end_matches('\0').to_owned());
    }
    None
}

/// Compares versions such as `1.2.10` by their numbers. One that isn't
/// known is older than any other.
pub fn compare(a: &str, b: &str) -> Ordering {
    let numbers = |v: &str| {
        let mut n: Vec<u64> = v
            .split('.')
            .map_while(|part| part.trim().parse().ok())
            .collect();
        while n.last() == Some(&0) {
            n.pop();
        }
        n
    };
    numbers(a).cmp(&numbers(b))
}

/// Which loader is in the game's folder: the newest, since that's the one
/// that runs the mods. `check` tells the version of the file with the
/// `i`th of [`NAMES`], as [`loader_version`], or `None` if there's none.
pub fn find(
    game: &Game,
    windows: bool,
    check: impl Fn(usize, &Path) -> Result<Option<Option<String>>>,
) -> Result<GreeneyeLoader> {
    let mut newest: Option<(String, &str)> = None;
    let mut taken = false;
    for (i, name) in NAMES.into_iter().enumerate() {
        // Under Proton, the others are never loaded.
        if !windows && name != DINPUT8 {
            continue;
        }
        match check(i, &game.root.join(name))? {
            Some(Some(version)) => {
                let is_newer = newest
                    .as_ref()
                    .is_none_or(|(v, _)| compare(&version, v).is_gt());
                if is_newer {
                    newest = Some((version, name));
                }
            }
            Some(None) => taken |= name == install_name(windows),
            None => {}
        }
    }
    Ok(match newest {
        Some((version, file)) => GreeneyeLoader::Installed {
            version,
            file: file.to_owned(),
        },
        None if taken => GreeneyeLoader::Taken {
            file: install_name(windows).to_owned(),
        },
        None => GreeneyeLoader::Missing,
    })
}

/// [`find`], reading the files anew.
pub fn find_now(game: &Game, windows: bool) -> Result<GreeneyeLoader> {
    find(game, windows, |_, path| {
        if path.exists() {
            loader_version(path).map(Some)
        } else {
            Ok(None)
        }
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use modremote_core::{AsiLoader, Eml};

    use super::*;
    use crate::eml::{self, Checker};

    /// A stand-in for the loader, with the parts of its version resource
    /// that matter, after the keys in its code.
    pub fn fake_loader(version: &str) -> Vec<u8> {
        let utf16 = |s: &str| {
            s.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<u8>>()
        };
        let mut dll = b"MZ fake!".to_vec();
        dll.extend(utf16("\\ProductName\0\\ProductVersion\0.dll\0"));
        for (key, value) in [("ProductName", PRODUCT), ("ProductVersion", version)] {
            let mut entry = vec![0, 0, value.len() as u8 + 1, 0, 1, 0];
            entry.extend(utf16(&format!("{key}\0")));
            entry.resize(entry.len().next_multiple_of(4), 0);
            entry.extend(utf16(&format!("{value}\0")));
            dll.extend(entry);
        }
        dll
    }

    fn game() -> (tempfile::TempDir, Game) {
        let tmp = tempfile::tempdir().unwrap();
        let game = Game::new(tmp.path());
        (tmp, game)
    }

    fn installed(version: &str, file: &str) -> GreeneyeLoader {
        GreeneyeLoader::Installed {
            version: version.into(),
            file: file.into(),
        }
    }

    #[test]
    fn reads_the_version() {
        let (_tmp, game) = game();
        let path = game.root.join("x.dll");
        fs::write(&path, fake_loader("1.2.5")).unwrap();
        assert_eq!(loader_version(&path).unwrap().as_deref(), Some("1.2.5"));
        // A mod's DLL mentions the loader, but isn't it.
        fs::write(&path, "MZ Greeneye Loader 1.2.5").unwrap();
        assert_eq!(loader_version(&path).unwrap(), None);
        fs::write(&path, "").unwrap();
        assert_eq!(loader_version(&path).unwrap(), None);
    }

    /// Bazel fetches v1.2.4 as `@greeneye_loader`.
    #[test]
    fn recognizes_the_real_loader() {
        let path = std::env::var("GREENEYE_LOADER")
            .expect("run with bazel test, which sets GREENEYE_LOADER");
        let version = loader_version(Path::new(&path)).unwrap();
        assert_eq!(version.as_deref(), Some("1.2.4"));
        // EML's DLL isn't it.
        let eml = std::env::var("EML_DBGHELP").unwrap();
        assert_eq!(loader_version(Path::new(&eml)).unwrap(), None);
    }

    #[test]
    fn compares_versions_by_number() {
        assert!(compare("1.2.10", "1.2.9").is_gt());
        assert!(compare("1.2", "1.2.0").is_eq());
        assert!(compare("1.2.0.0", "1.2.1").is_lt());
        assert!(compare("", "0.1").is_lt());
    }

    #[test]
    fn finds_the_newest_loader() {
        let (_tmp, game) = game();
        let checker = Checker::default();
        let both = |windows| {
            let now = find_now(&game, windows).unwrap();
            assert_eq!(checker.greeneye_loader(&game, windows).unwrap(), now);
            now
        };
        assert_eq!(both(true), GreeneyeLoader::Missing);

        fs::write(game.root.join("dbgcore.dll"), "MZ other").unwrap();
        let taken = |file: &str| GreeneyeLoader::Taken { file: file.into() };
        assert_eq!(both(true), taken("dbgcore.dll"));
        // Proton doesn't load that name at all.
        assert_eq!(both(false), GreeneyeLoader::Missing);

        fs::write(game.root.join("umpdc.dll"), fake_loader("1.2.4")).unwrap();
        assert_eq!(both(true), installed("1.2.4", "umpdc.dll"));
        fs::write(game.root.join(DINPUT8), fake_loader("1.2.10")).unwrap();
        assert_eq!(both(true), installed("1.2.10", DINPUT8));
        assert_eq!(both(false), installed("1.2.10", DINPUT8));
    }

    #[test]
    fn as_dinput8_it_is_neither_eml_nor_the_asi_loader() {
        let (_tmp, game) = game();
        let checker = Checker::default();
        fs::write(game.root.join(DINPUT8), fake_loader("1.2.5")).unwrap();
        assert_eq!(checker.asi_loader(&game).unwrap(), AsiLoader::Taken);
        let pin = eml::tests::fake_pin();
        assert_eq!(checker.check(&game, &pin).unwrap(), Eml::Missing);

        // The ASI loader is in the way of the Greeneye Loader under Proton
        // only.
        fs::write(game.root.join(DINPUT8), crate::asi::tests::FAKE_LOADER).unwrap();
        assert_eq!(
            find_now(&game, false).unwrap(),
            GreeneyeLoader::Taken {
                file: DINPUT8.into()
            }
        );
        assert_eq!(find_now(&game, true).unwrap(), GreeneyeLoader::Missing);
    }
}
