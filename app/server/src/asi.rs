//! The Ultimate ASI Loader: telling whether it's in the game's folder, and
//! installing the version pinned here.
//!
//! It is a proxy `dinput8.dll` next to `enshrouded.exe`, which the game
//! loads instead of Windows' own, and which then loads ASI mods: DLLs named
//! `*.asi`, in the game's folder, its `scripts` and `plugins` folders, and
//! their direct subfolders. Like EML, exactly one release is downloaded,
//! checked against the hash below. Any version of the loader counts as
//! installed, since ASI mods don't depend on one.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use modremote_core::{AsiLoader, EmlInstallResult};

use crate::eml::{self, BackUpSaves, Checker, DINPUT8, Download, InstallError, Pin};
use crate::mods::Game;

/// The Ultimate ASI Loader v10.1.4's x64 build without debug symbols, as
/// published on GitHub on 2026-12-19: a zip holding just `dinput8.dll`. To
/// move to a newer one, change all three, taking the hash from the
/// release's assets (`gh api repos/ThirteenAG/Ultimate-ASI-Loader/releases/latest`),
/// and change `asi_loader_zip` in MODULE.bazel to match: the tests install
/// that copy.
const VERSION: &str = "10.1.4";
pub const URL: &str = "https://github.com/ThirteenAG/Ultimate-ASI-Loader/releases/download/v10.1.4/Ultimate-ASI-Loader-NoPDB_x64.zip";
const SHA256: [u8; 32] =
    eml::hex32("d16e0fccf13b92c07baf41ef5b3394a085a03027f07186a1fc44085c574ca461");

/// Downloads the loader from this URL instead of GitHub, as
/// [`eml::URL_VAR`] does for EML.
pub const URL_VAR: &str = "MODREMOTE_ASI_LOADER_URL";

/// A name the loader exports, in every build of it: its other DLLs and
/// ASI mods call it to find it.
const MARKER: &[u8] = b"IsUltimateASILoader";

/// The pinned loader, downloaded from [`URL_VAR`] if that's set.
pub fn pinned() -> Pin {
    pinned_from(std::env::var(URL_VAR).ok())
}

/// The pinned loader, downloaded from `url` unless that's missing or empty.
pub fn pinned_from(url: Option<String>) -> Pin {
    Pin {
        name: "the Ultimate ASI Loader",
        version: VERSION,
        url: url
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| URL.to_owned()),
        sha256: SHA256,
    }
}

/// Whether the file at `path` is the Ultimate ASI Loader, in any version.
pub fn is_loader(path: &Path) -> Result<bool> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    contains(file, MARKER).with_context(|| format!("reading {}", path.display()))
}

/// Whether `needle` occurs in what `r` reads, without holding all of it.
fn contains(mut r: impl Read, needle: &[u8]) -> io::Result<bool> {
    let mut buf = vec![0; 1 << 16];
    // The end of the previous chunk, which a match may start in.
    let mut kept = 0;
    loop {
        let n = r.read(&mut buf[kept..])?;
        if n == 0 {
            return Ok(false);
        }
        let end = kept + n;
        if buf[..end].windows(needle.len()).any(|w| w == needle) {
            return Ok(true);
        }
        kept = (needle.len() - 1).min(end);
        buf.copy_within(end - kept..end, 0);
    }
}

/// Installs the pinned loader as `dinput8.dll`, unless a loader is already
/// there. Another tool's `dinput8.dll` is never replaced. See
/// [`eml::install_file`] for the rest.
pub fn install(
    game: &Game,
    checker: &Checker,
    pin: &Pin,
    download: Download,
    running: &dyn Fn() -> bool,
    back_up_saves: BackUpSaves,
) -> Result<EmlInstallResult, InstallError> {
    match checker.asi_loader(game)? {
        AsiLoader::Installed => return Ok(eml::already_installed(pin)),
        AsiLoader::Taken => return Err(InstallError::Taken),
        AsiLoader::Missing => {}
        // `asi_loader` reports what it can't tell as an error instead.
        AsiLoader::Unknown => {
            return Err(anyhow::anyhow!("couldn't tell what {DINPUT8} is").into());
        }
    }
    eml::install_file(
        game,
        pin,
        download,
        running,
        back_up_saves,
        DINPUT8,
        &unzip,
        Some(|| InstallError::Taken),
    )
}

/// Extracts `dinput8.dll` from the release's zip into `dest`.
fn unzip(zip: &Path, dest: &Path) -> Result<PathBuf> {
    let file = File::open(zip).with_context(|| format!("opening {}", zip.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("the download isn't a valid zip")?;
    let mut entry = archive
        .by_name(DINPUT8)
        .with_context(|| format!("the download has no {DINPUT8}"))?;
    let out = dest.join(DINPUT8);
    let mut writer = File::create(&out).with_context(|| format!("creating {}", out.display()))?;
    io::copy(&mut (&mut entry).take(eml::MAX_DOWNLOAD_BYTES), &mut writer)
        .with_context(|| format!("extracting {DINPUT8}"))?;
    drop(writer);
    if !is_loader(&out)? {
        bail!("the download's {DINPUT8} isn't the Ultimate ASI Loader");
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::io::{Cursor, Write as _};

    use modremote_core::Eml;
    use sha2::{Digest, Sha256};

    use super::*;

    /// A stand-in for the loader, which [`fake_download`] serves zipped.
    pub const FAKE_LOADER: &[u8] = b"MZ fake loader IsUltimateASILoader";

    fn zip_of(name: &str, body: &[u8]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        w.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(body).unwrap();
        w.finish().unwrap().into_inner()
    }

    fn fake_zip() -> Vec<u8> {
        zip_of(DINPUT8, FAKE_LOADER)
    }

    /// A pin for the zip that [`fake_download`] serves.
    pub fn fake_pin() -> Pin {
        Pin {
            name: "the Ultimate ASI Loader",
            version: "8.8.8",
            url: "https://example.invalid/loader.zip".to_owned(),
            sha256: Sha256::digest(fake_zip()).into(),
        }
    }

    pub fn fake_download(_url: &str, dest: &Path, _max: u64) -> Result<()> {
        fs::write(dest, fake_zip())?;
        Ok(())
    }

    fn no_saves() -> Result<Option<crate::saves::Backup>> {
        Ok(None)
    }

    fn stopped() -> bool {
        false
    }

    fn game() -> (tempfile::TempDir, Game) {
        let tmp = tempfile::tempdir().unwrap();
        let game = Game::new(tmp.path());
        (tmp, game)
    }

    #[test]
    fn the_pinned_hash_parses() {
        assert_eq!(
            eml::hex(&SHA256),
            "d16e0fccf13b92c07baf41ef5b3394a085a03027f07186a1fc44085c574ca461"
        );
        assert!(URL.contains(&format!("/v{VERSION}/")));
    }

    #[test]
    fn finds_the_marker_across_chunks() {
        assert!(contains(&b"abc"[..], b"abc").unwrap());
        assert!(!contains(&b"ab"[..], b"abc").unwrap());
        assert!(!contains(&b""[..], b"abc").unwrap());
        // A reader that returns a byte at a time splits every match.
        struct Trickle<'a>(&'a [u8]);
        impl Read for Trickle<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let Some((first, rest)) = self.0.split_first() else {
                    return Ok(0);
                };
                buf[0] = *first;
                self.0 = rest;
                Ok(1)
            }
        }
        assert!(contains(Trickle(b"xxIsUltimateASILoaderyy"), MARKER).unwrap());
        assert!(!contains(Trickle(b"xxIsUltimateASILoadeyy"), MARKER).unwrap());
        // Across the 64 KiB buffer's end.
        let mut big = vec![b'x'; (1 << 16) - 5];
        big.extend_from_slice(MARKER);
        assert!(contains(&big[..], MARKER).unwrap());
        big.truncate(big.len() - 1);
        assert!(!contains(&big[..], MARKER).unwrap());
    }

    #[test]
    fn tells_the_loader_from_other_dinput8s() {
        let (_tmp, game) = game();
        let checker = Checker::default();
        let eml_pin = eml::tests::fake_pin();
        assert_eq!(checker.asi_loader(&game).unwrap(), AsiLoader::Missing);

        fs::write(game.root.join(DINPUT8), "MZ EML or Kiln").unwrap();
        assert_eq!(checker.asi_loader(&game).unwrap(), AsiLoader::Taken);
        assert_eq!(checker.check(&game, &eml_pin).unwrap(), Eml::Dinput8);

        // A different size, so the cache sees the change.
        fs::write(game.root.join(DINPUT8), FAKE_LOADER).unwrap();
        assert_eq!(checker.asi_loader(&game).unwrap(), AsiLoader::Installed);
        // The loader isn't EML.
        assert_eq!(checker.check(&game, &eml_pin).unwrap(), Eml::Missing);
        fs::write(game.root.join(eml::DBGHELP), "MZ other").unwrap();
        assert_eq!(checker.check(&game, &eml_pin).unwrap(), Eml::Other);
    }

    #[test]
    fn eml_installs_next_to_the_loader() {
        let (_tmp, game) = game();
        fs::write(game.root.join(DINPUT8), FAKE_LOADER).unwrap();
        let checker = Checker::default();
        let pin = eml::tests::fake_pin();
        eml::install(
            &game,
            &checker,
            &pin,
            eml::tests::fake_download,
            &stopped,
            &no_saves,
            false,
        )
        .unwrap();
        assert_eq!(checker.check(&game, &pin).unwrap(), Eml::Current);
        assert_eq!(fs::read(game.root.join(DINPUT8)).unwrap(), FAKE_LOADER);
    }

    #[test]
    fn installs_when_missing() {
        let (_tmp, game) = game();
        let checker = Checker::default();
        let r = install(
            &game,
            &checker,
            &fake_pin(),
            fake_download,
            &stopped,
            &no_saves,
        )
        .unwrap();
        assert!(r.installed);
        assert_eq!(r.version, "8.8.8");
        assert_eq!(r.backup, None);
        assert_eq!(fs::read(game.root.join(DINPUT8)).unwrap(), FAKE_LOADER);
        assert_eq!(checker.asi_loader(&game).unwrap(), AsiLoader::Installed);
        assert!(!game.staging_dir().exists());

        // Again, it's already there, and nothing is downloaded.
        let r = install(
            &game,
            &checker,
            &fake_pin(),
            |_, _, _| bail!("no network"),
            &stopped,
            &no_saves,
        )
        .unwrap();
        assert!(!r.installed);
    }

    #[test]
    fn leaves_another_dinput8_alone() {
        let (_tmp, game) = game();
        fs::write(game.root.join(DINPUT8), "MZ EML").unwrap();
        let e = install(
            &game,
            &Checker::default(),
            &fake_pin(),
            fake_download,
            &stopped,
            &no_saves,
        )
        .unwrap_err();
        assert!(matches!(e, InstallError::Taken), "{e:?}");
        assert_eq!(fs::read(game.root.join(DINPUT8)).unwrap(), b"MZ EML");
    }

    fn download_while_another_dll_turns_up(url: &str, dest: &Path, max: u64) -> Result<()> {
        let root = dest.ancestors().find(|d| d.join("game-root").exists());
        fs::write(root.unwrap().join(DINPUT8), "MZ EML")?;
        fake_download(url, dest, max)
    }

    #[test]
    fn leaves_a_dinput8_that_turns_up_during_the_install_alone() {
        // During the download, before the saves are backed up.
        let (_tmp, game) = game();
        fs::write(game.root.join("game-root"), "").unwrap();
        let e = install(
            &game,
            &Checker::default(),
            &fake_pin(),
            download_while_another_dll_turns_up,
            &stopped,
            &|| panic!("the saves were backed up"),
        )
        .unwrap_err();
        assert!(matches!(e, InstallError::Taken), "{e:?}");
        assert_eq!(fs::read(game.root.join(DINPUT8)).unwrap(), b"MZ EML");

        // During the saves backup.
        fs::remove_file(game.root.join(DINPUT8)).unwrap();
        let e = install(
            &game,
            &Checker::default(),
            &fake_pin(),
            fake_download,
            &stopped,
            &|| {
                fs::write(game.root.join(DINPUT8), "MZ EML")?;
                Ok(None)
            },
        )
        .unwrap_err();
        assert!(format!("{e:?}").contains("turned up"), "{e:?}");
        assert_eq!(fs::read(game.root.join(DINPUT8)).unwrap(), b"MZ EML");
        assert!(!game.backup_dir().exists());
    }

    fn readme_only(_url: &str, dest: &Path, _max: u64) -> Result<()> {
        Ok(fs::write(dest, zip_of("readme.txt", b"hi"))?)
    }

    fn another_dll(_url: &str, dest: &Path, _max: u64) -> Result<()> {
        Ok(fs::write(dest, zip_of(DINPUT8, b"MZ other"))?)
    }

    #[test]
    fn refuses_a_zip_without_the_loader() {
        let (_tmp, game) = game();
        let cases: [(Download, Vec<u8>, &str); 2] = [
            (
                readme_only,
                zip_of("readme.txt", b"hi"),
                "has no dinput8.dll",
            ),
            (
                another_dll,
                zip_of(DINPUT8, b"MZ other"),
                "isn't the Ultimate ASI Loader",
            ),
        ];
        for (serve, zip, expected) in cases {
            // The pin matches, so only the zip's own checks are left.
            let pin = Pin {
                sha256: Sha256::digest(&zip).into(),
                ..fake_pin()
            };
            let e =
                install(&game, &Checker::default(), &pin, serve, &stopped, &no_saves).unwrap_err();
            assert!(format!("{e:?}").contains(expected), "{e:?}");
            assert!(!game.root.join(DINPUT8).exists());
            assert!(!game.staging_dir().exists());
        }
    }

    #[test]
    fn refuses_a_download_that_isnt_the_pinned_file() {
        let (_tmp, game) = game();
        let e = install(
            &game,
            &Checker::default(),
            &fake_pin(),
            |_, dest, _| Ok(fs::write(dest, "not a zip")?),
            &stopped,
            &no_saves,
        )
        .unwrap_err();
        let InstallError::Download(e) = e else {
            panic!("{e:?}")
        };
        assert!(
            format!("{e:#}").contains("isn't the Ultimate ASI Loader v8.8.8"),
            "{e:#}"
        );
        assert!(!game.root.join(DINPUT8).exists());
    }

    #[test]
    fn takes_the_url_from_the_variable() {
        assert_eq!(pinned_from(None).url, URL);
        assert_eq!(pinned_from(Some(String::new())).url, URL);
        assert_eq!(
            pinned_from(Some("http://x/l.zip".into())).url,
            "http://x/l.zip"
        );
    }

    /// Installs the real pinned loader with curl, downloaded from a local
    /// server as [`URL_VAR`] would. Bazel fetches the zip, checked against
    /// its own copy of the hash, as `@asi_loader_zip`; the test gets its
    /// path from `ASI_LOADER_ZIP`.
    #[test]
    fn installs_the_pinned_loader_with_curl() {
        let path = std::env::var("ASI_LOADER_ZIP")
            .expect("run with bazel test, which sets ASI_LOADER_ZIP");
        let zip = fs::read(&path).unwrap();
        let port = eml::tests::serve(zip);
        let pin = pinned_from(Some(format!("http://127.0.0.1:{port}/loader.zip")));

        let (_tmp, game) = game();
        let checker = Checker::default();
        let r = install(&game, &checker, &pin, eml::curl, &stopped, &no_saves).unwrap();
        assert!(r.installed);
        assert_eq!(checker.asi_loader(&game).unwrap(), AsiLoader::Installed);
    }
}
