//! The modremote binary: the server with the web page built in.

// On Windows, start without a console window; messages go to a log file.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use modremote_server::{Asset, Options, log};

const ASSETS: &[Asset] = &[
    Asset {
        path: "/",
        content_type: "text/html; charset=utf-8",
        bytes: include_bytes!(env!("MODREMOTE_INDEX_HTML")),
    },
    Asset {
        path: "/style.css",
        content_type: "text/css; charset=utf-8",
        bytes: include_bytes!(env!("MODREMOTE_STYLE_CSS")),
    },
    Asset {
        path: "/favicon.svg",
        content_type: "image/svg+xml",
        bytes: include_bytes!(env!("MODREMOTE_FAVICON_SVG")),
    },
    Asset {
        path: "/modremote_web.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!(env!("MODREMOTE_WEB_JS")),
    },
    Asset {
        path: "/modremote_web_bg.wasm",
        content_type: "application/wasm",
        bytes: include_bytes!(env!("MODREMOTE_WEB_WASM")),
    },
];

/// Manage the game mods on this PC from a phone's browser. For now the
/// game is Enshrouded.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// The Enshrouded folder, the one with enshrouded.exe. Found through
    /// Steam if not given.
    #[arg(long)]
    game_dir: Option<PathBuf>,
    /// The address and port to serve the page on.
    #[arg(long, default_value = "0.0.0.0:8787")]
    listen: SocketAddr,
    /// Where to keep the PIN and sessions, and on Windows the log. Given,
    /// it holds the save backups too.
    #[arg(long)]
    config_dir: Option<PathBuf>,
    /// The name a reverse proxy on this PC serves the page under over
    /// HTTPS on port 443, e.g. modremote.example.home: requests for it are
    /// let through, and phones are told to open https://NAME/. The proxy has to
    /// pass on the Host it was asked for (Caddy does; nginx needs
    /// `proxy_set_header Host $host;`), which is how a phone's request
    /// through it is told from the PC's own. Just the name: no scheme,
    /// port or path, and not localhost or an address. The PC then sets
    /// the PIN only at http://localhost, so --listen has to be on
    /// 127.0.0.1, [::1] or 0.0.0.0. Point the proxy at 127.0.0.1, not at
    /// localhost, or its requests can't be told from the PC's own.
    #[arg(long, value_name = "NAME", value_parser = modremote_server::routes::parse_proxied_as)]
    proxied_as: Option<String>,
    /// Don't open the setup page in a browser when no PIN is set.
    #[arg(long)]
    no_browser: bool,
    /// Forget the PIN and log out every device, then exit. The next visit
    /// from this PC sets a new PIN. A server that is running notices.
    #[arg(long)]
    reset_pin: bool,
}

fn main() {
    let args = Args::try_parse();
    let config_dir = args
        .as_ref()
        .ok()
        .and_then(|a| a.config_dir.clone())
        .unwrap_or_else(modremote_server::default_config_dir);
    if cfg!(windows) {
        let _ = log::to_file(&config_dir.join("server.log"));
    }
    // The Windows build has no console, so --help, --version and mistakes in
    // the arguments would otherwise show nowhere.
    let args = args.unwrap_or_else(|e| {
        if cfg!(windows) {
            log::info(e.render());
        }
        e.exit()
    });
    if let Err(e) = run(args, config_dir) {
        log::info(format!("error: {e:#}"));
        std::process::exit(1);
    }
}

fn run(args: Args, config_dir: PathBuf) -> Result<()> {
    if args.reset_pin {
        modremote_server::auth::Auth::reset(&modremote_server::config_file(&config_dir))?;
        log::info("the PIN is reset; open the page on this PC to set a new one");
        return Ok(());
    }
    // An explicit config folder holds the backups too, so that one folder
    // holds everything.
    let save_backups_dir = match &args.config_dir {
        Some(dir) => dir.join("save-backups"),
        None => modremote_server::default_save_backups_dir(),
    };
    let opts = Options {
        game_dir: args.game_dir,
        listen: args.listen,
        config_dir,
        save_backups_dir,
        open_browser: !args.no_browser,
        proxied_as: args.proxied_as,
    };
    tokio::runtime::Runtime::new()?.block_on(modremote_server::serve(opts, ASSETS))
}
