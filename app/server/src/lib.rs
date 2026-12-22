//! Mod Remote: a web page for managing the game mods on this PC from a
//! phone. For now the game is Enshrouded, with mods for EML, the
//! Ultimate ASI Loader and the Greeneye Loader.

pub mod asi;
pub mod asi_mods;
pub mod auth;
pub mod backups;
pub mod eml;
pub mod files;
pub mod game;
pub mod gamedir;
pub mod greeneye;
pub mod greeneye_mods;
pub mod install;
pub mod log;
pub mod mods;
pub mod routes;
pub mod saves;

use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};

pub use routes::Asset;

pub struct Options {
    /// The game's folder; found through Steam if not given.
    pub game_dir: Option<PathBuf>,
    pub listen: SocketAddr,
    /// Where the PIN and sessions are kept.
    pub config_dir: PathBuf,
    /// Where the save games are backed up to.
    pub save_backups_dir: PathBuf,
    /// Open the setup page in a browser when no PIN is set yet.
    pub open_browser: bool,
    /// The name a reverse proxy on this PC serves the page under over HTTPS.
    pub proxied_as: Option<String>,
}

/// The folder settings are kept in by default.
pub fn default_config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("modremote")
}

/// The folder save games are backed up to by default. Backups can be large,
/// so on Windows they go in the local app data, which a roaming profile
/// doesn't sync, not next to the settings. Not in its `modremote` folder,
/// which holds the program and which uninstall.ps1 deletes.
pub fn default_save_backups_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("modremote-save-backups")
}

pub fn config_file(config_dir: &std::path::Path) -> PathBuf {
    config_dir.join("config.json")
}

/// Whether a browser opening `localhost` reaches a server listening on `ip`.
fn listens_on_localhost(ip: std::net::IpAddr) -> bool {
    ip.is_unspecified()
        || ip == std::net::Ipv4Addr::LOCALHOST
        || ip == std::net::Ipv6Addr::LOCALHOST
}

pub async fn serve(opts: Options, assets: &'static [Asset]) -> Result<()> {
    let game_dir = match opts.game_dir {
        Some(dir) => {
            if !gamedir::is_game_dir(&dir) {
                log::info(format!(
                    "warning: there is no enshrouded.exe in {}",
                    dir.display()
                ));
            }
            Some(dir)
        }
        None => gamedir::find(),
    };
    match &game_dir {
        Some(dir) => log::info(format!("managing the mods in {}", dir.display())),
        None => {
            log::info("couldn't find Enshrouded in any Steam library; pass --game-dir <folder>")
        }
    }

    let auth = auth::Auth::load(config_file(&opts.config_dir)).map_err(|e| {
        anyhow::anyhow!("{e:#} (run with --reset-pin to start over with a new PIN)")
    })?;
    let needs_setup = auth.needs_setup();
    // Only an address the server listens on is any use to the phone.
    let listen_ip = opts.listen.ip();
    // Behind a proxy only http://localhost counts as the PC (see
    // routes::is_local), so the server has to be reachable there: on an
    // address localhost resolves to (not, say, 127.0.0.2), or on all of
    // them.
    if opts.proxied_as.is_some() && !listens_on_localhost(listen_ip) {
        anyhow::bail!(
            "--proxied-as needs --listen on 127.0.0.1, [::1] or 0.0.0.0, e.g. 127.0.0.1:{}, \
             so that the PIN can be set at http://localhost on this PC",
            opts.listen.port()
        );
    }
    // Behind a proxy, the phone opens the proxy's name.
    let lan_url = match &opts.proxied_as {
        Some(name) => Some(format!("https://{name}/")),
        None => lan_ip()
            .filter(|ip| listen_ip.is_unspecified() || *ip == listen_ip)
            .map(|ip| format!("http://{}:{}", ip, opts.listen.port())),
    };
    // With the server listening on a single address, a browser on the PC
    // has to use that one too; it then counts as the PC, since it connects
    // from that address (see routes::is_local).
    let local_url = if listen_ip.is_unspecified() || listen_ip.is_loopback() {
        format!("http://localhost:{}/", opts.listen.port())
    } else {
        format!("http://{}/", opts.listen)
    };
    let eml_pin = eml::pinned();
    if eml_pin.url != eml::URL {
        log::info(format!("downloading EML from {}", eml_pin.url));
    }
    let asi_loader_pin = asi::pinned();
    if asi_loader_pin.url != asi::URL {
        log::info(format!(
            "downloading the ASI loader from {}",
            asi_loader_pin.url
        ));
    }
    let saves = saves::Locations::for_game(game_dir.as_deref().unwrap_or(std::path::Path::new("")));
    let state = Arc::new(routes::AppState {
        game: game_dir.map(mods::Game::new),
        auth,
        assets,
        lan_url: lan_url.clone(),
        local_url: local_url.clone(),
        game_running: game::running,
        changes: Default::default(),
        eml: Default::default(),
        eml_pin,
        asi_loader_pin,
        download: eml::curl,
        proxied_as: opts.proxied_as,
        saves,
        save_backups_dir: opts.save_backups_dir,
    });

    let listener = tokio::net::TcpListener::bind(opts.listen)
        .await
        .with_context(|| {
            format!(
                "listening on {} (is the server already running?)",
                opts.listen
            )
        })?;
    log::info(format!("listening on {}", opts.listen));
    if let Some(url) = &lan_url {
        log::info(format!("on your phone, open {url}"));
    }
    if needs_setup {
        log::info(format!(
            "no PIN is set yet: open {local_url} on this PC to set one"
        ));
        if opts.open_browser {
            open_browser(&local_url);
        }
    }
    axum::serve(
        listener,
        routes::router(state).into_make_service_with_connect_info::<routes::Peer>(),
    )
    .await
    .context("serving")
}

/// This PC's address on the network that leads to the internet, which is
/// usually the home network. Connecting a UDP socket sends nothing.
fn lan_ip() -> Option<std::net::IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:80").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

fn open_browser(url: &str) {
    #[cfg(windows)]
    let result = {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
    };
    #[cfg(not(windows))]
    let result = std::process::Command::new("xdg-open")
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if let Err(e) = result {
        log::info(format!("couldn't open a browser: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localhost_reaches_only_its_own_addresses() {
        for ok in ["127.0.0.1", "::1", "0.0.0.0", "::"] {
            assert!(listens_on_localhost(ok.parse().unwrap()), "{ok}");
        }
        for bad in ["127.0.0.2", "192.168.1.2", "fe80::1"] {
            assert!(!listens_on_localhost(bad.parse().unwrap()), "{bad}");
        }
    }
}
