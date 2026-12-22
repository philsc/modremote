//! The HTTP API and the page's files.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::connect_info::Connected;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Multipart, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header, uri::Authority};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::serve::IncomingStream;
use axum::{Json, Router};
use modremote_core::{
    ApiError, BackupEntry, EmlInstallResult, ExtraFiles, InstallResult, MAX_PIN_LEN,
    MAX_UPLOAD_BYTES, MIN_PIN_LEN, ModInfo, ModKind, PinRequest, SavesBackupResult, Session,
    Status, valid_pin,
};
use serde::Deserialize;

use crate::asi;
use crate::asi_mods;
use crate::auth::{Auth, LoginError, SetupError};
use crate::backups::{self, OpenError};
use crate::eml;
use crate::greeneye_mods;
use crate::install::{self, InstallError};
use crate::mods::Game;
use crate::saves;

const COOKIE: &str = "modremote_session";

/// The most an upload's body may be: the zip, plus room for the multipart
/// boundaries and headers around it, so that every zip the page lets
/// through (up to [`MAX_UPLOAD_BYTES`]) fits.
const MAX_UPLOAD_BODY: usize = MAX_UPLOAD_BYTES as usize + (64 << 10);

/// A file of the page, built into the binary.
pub struct Asset {
    pub path: &'static str,
    pub content_type: &'static str,
    pub bytes: &'static [u8],
}

pub struct AppState {
    /// None if the game's folder wasn't found.
    pub game: Option<Game>,
    pub auth: Auth,
    pub assets: &'static [Asset],
    /// The address phones reach the server at, shown on the PC.
    pub lan_url: Option<String>,
    /// The page's address on the PC itself, where the PIN is set.
    pub local_url: String,
    /// Whether the game is running. Tests replace the real check.
    pub game_running: fn() -> bool,
    /// Held while mods or EML are changed, so that changes don't
    /// interleave.
    pub changes: Arc<tokio::sync::Mutex<()>>,
    pub eml: Arc<eml::Checker>,
    /// The EML release that is installed. Tests use a fake one.
    pub eml_pin: eml::Pin,
    /// The Ultimate ASI Loader release that is installed.
    pub asi_loader_pin: eml::Pin,
    /// How EML and the ASI loader are downloaded. Tests don't use the
    /// network.
    pub download: eml::Download,
    /// The name a reverse proxy on this PC serves the page under over
    /// HTTPS (`--proxied-as`), which the host check then lets through.
    pub proxied_as: Option<String>,
    /// Where the game's saves may be.
    pub saves: saves::Locations,
    /// Where save backups go: by default `modremote-save-backups` in the
    /// local app data (see `default_save_backups_dir`), or `save-backups/`
    /// in the config folder with `--config-dir`. Unlike the game's folder,
    /// uninstalling the game doesn't delete it.
    pub save_backups_dir: std::path::PathBuf,
}

pub fn router(state: Arc<AppState>) -> Router {
    let mut router = Router::new()
        .route("/api/session", get(session))
        .route("/api/setup", post(setup))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/status", get(status))
        .route("/api/mods", get(list_mods))
        .route("/api/mods/{folder}/enable", post(enable))
        .route("/api/mods/{folder}/disable", post(disable))
        .route("/api/mods/{folder}", delete(delete_mod))
        .route("/api/asi-mods/{id}/enable", post(enable_asi))
        .route("/api/asi-mods/{id}/disable", post(disable_asi))
        .route("/api/asi-mods/{id}", delete(delete_asi))
        .route("/api/greeneye-mods/{id}/enable", post(enable_greeneye))
        .route("/api/greeneye-mods/{id}/disable", post(disable_greeneye))
        .route("/api/greeneye-mods/{id}/extra-files", get(greeneye_extras))
        .route("/api/greeneye-mods/{id}", delete(delete_greeneye))
        .route("/api/eml/install", post(install_eml))
        .route("/api/asi-loader/install", post(install_asi_loader))
        .route("/api/saves/backup", post(back_up_saves))
        .route("/api/backups", get(list_backups))
        .route("/api/backups/file", get(download_backup_file))
        .route("/api/backups/zip", get(download_backup_zip))
        .route(
            "/api/upload",
            post(upload).layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY)),
        );
    for asset in state.assets {
        router = router.route(
            asset.path,
            get(move || async move {
                (
                    [
                        (header::CONTENT_TYPE, asset.content_type),
                        (header::CACHE_CONTROL, "no-cache"),
                    ],
                    asset.bytes,
                )
            }),
        );
    }
    router
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(state, check_host))
}

/// Refuses requests for any host but `localhost` or an IP address, which
/// is how the page is opened, or the `--proxied-as` name. Otherwise a web
/// page the user visits could point its own name at 127.0.0.1 (DNS
/// rebinding) and send requests that look as if they came from the PC,
/// e.g. to set the PIN.
///
/// Also refuses changes sent from another origin. `SameSite` cookies ignore
/// the port, so a page served by another program on the same address would
/// otherwise get to send the session cookie with an upload or a delete,
/// which need no CORS preflight.
async fn check_host(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let host = request_host(req.headers(), req.uri());
    let proxied_as = state.proxied_as.as_deref();
    let Some(host) = host.filter(|h| host_allowed(h.host(), proxied_as)) else {
        let message = match proxied_as {
            Some(name) => {
                format!("open the page as https://{name}/, by the PC's IP address or as localhost")
            }
            None => "open the page by the PC's IP address or as localhost".into(),
        };
        return AppError::new(StatusCode::FORBIDDEN, message).into_response();
    };
    let reads = req.method() == Method::GET || req.method() == Method::HEAD;
    if !reads && !origin_matches(req.headers(), &host, proxied_as) {
        return AppError::new(
            StatusCode::FORBIDDEN,
            "changes are only accepted from this server's own page",
        )
        .into_response();
    }
    next.run(req).await
}

/// The host a request is for: its `Host`, or for a request without one, the
/// authority of an absolute-form request line. The host check and
/// [`is_local`] both use this, so they always agree on it.
fn request_host(headers: &HeaderMap, uri: &Uri) -> Option<Authority> {
    headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.parse::<Authority>().ok())
        .or_else(|| uri.authority().cloned())
}

/// Whether the request has no `Origin` (it isn't from a browser) or one
/// for `host`. The `--proxied-as` name is only served over HTTPS, so for
/// it the origin has to be `https://` as well.
fn origin_matches(headers: &HeaderMap, host: &Authority, proxied_as: Option<&str>) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Some(origin) = origin
        .to_str()
        .ok()
        .and_then(|o| o.parse::<axum::http::Uri>().ok())
    else {
        return false;
    };
    let Some(authority) = origin.authority() else {
        return false;
    };
    if is_proxied_name(host.host(), proxied_as) {
        return origin.scheme_str() == Some("https")
            && authority.as_str().eq_ignore_ascii_case(host.as_str());
    }
    authority.as_str().eq_ignore_ascii_case(host.as_str())
}

/// `localhost`, an IP address, or the `--proxied-as` name. Like the others,
/// with any port: it is the name a rebinding page can't take.
fn host_allowed(host: &str, proxied_as: Option<&str>) -> bool {
    is_local_name(host) || is_proxied_name(host, proxied_as)
}

/// Whether `host` is the `--proxied-as` name, in any case and also written
/// fully qualified, with a trailing dot.
fn is_proxied_name(host: &str, proxied_as: Option<&str>) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    proxied_as.is_some_and(|p| host.eq_ignore_ascii_case(p))
}

/// `localhost` or an IP address: what the PC's own browser opens.
fn is_local_name(host: &str) -> bool {
    let ip = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost") || ip.parse::<std::net::IpAddr>().is_ok()
}

/// Checks a `--proxied-as` value: a bare host name, which is compared with
/// the host of each request's `Host`. A scheme, port or path would never
/// match, and `localhost` or an address would make the PC's own browser
/// count as coming through the proxy, so it could never set the PIN. A
/// trailing dot is dropped, as requests are matched with or without one.
pub fn parse_proxied_as(name: &str) -> Result<String, String> {
    let name = name.strip_suffix('.').unwrap_or(name);
    let authority = name
        .parse::<Authority>()
        .ok()
        .filter(|a| a.as_str() == a.host())
        .ok_or("expected a bare host name such as modremote.example.home, without a scheme, port or path")?;
    if is_local_name(authority.host()) {
        return Err("must be the name the proxy serves, not localhost or an address".into());
    }
    Ok(name.to_owned())
}

pub struct AppError(StatusCode, ApiError);

impl AppError {
    fn new(status: StatusCode, error: impl Into<String>) -> Self {
        AppError(
            status,
            ApiError {
                error: error.into(),
                conflicts: Vec::new(),
                removes: Vec::new(),
            },
        )
    }
}

impl From<anyhow::Error> for AppError {
    fn from(e: anyhow::Error) -> Self {
        AppError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

type ApiResult<T> = Result<T, AppError>;

fn session_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

fn logged_in(state: &AppState, headers: &HeaderMap) -> bool {
    session_token(headers).is_some_and(|t| state.auth.check(t))
}

fn require_login(state: &AppState, headers: &HeaderMap) -> ApiResult<()> {
    if logged_in(state, headers) {
        Ok(())
    } else {
        Err(AppError::new(StatusCode::UNAUTHORIZED, "log in first"))
    }
}

fn require_game(state: &AppState) -> ApiResult<&Game> {
    state.game.as_ref().ok_or_else(|| {
        AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "the Enshrouded folder wasn't found; start the server with --game-dir <folder>",
        )
    })
}

/// Checks that mods may be changed now, and returns the game to change
/// them in.
async fn require_stopped(state: &AppState) -> ApiResult<&Game> {
    let game = require_game(state)?;
    refuse_while_running(state, MODS_RUNNING).await?;
    Ok(game)
}

/// Refuses with `message` while the game runs. If the check itself fails,
/// that's refused too: the game might be running.
async fn refuse_while_running(state: &AppState, message: &'static str) -> ApiResult<()> {
    let check = state.game_running;
    let running = tokio::task::spawn_blocking(check)
        .await
        .map_err(|e| anyhow::Error::from(e).context("checking whether Enshrouded is running"))?;
    if running {
        return Err(AppError::new(StatusCode::CONFLICT, message));
    }
    Ok(())
}

const MODS_RUNNING: &str =
    "Enshrouded is running. It only reads mods when it starts, so quit it first.";

/// The session cookie, set to `token` for `max_age` seconds. On the
/// `--proxied-as` name it is `Secure`: that name is only served over HTTPS,
/// so a phone that once opens it as `http://` doesn't send the cookie in the
/// clear before the proxy redirects it. Plain `http://` by address or as
/// `localhost` needs the cookie without.
fn with_cookie(token: &str, max_age: u64, secure: bool) -> [(header::HeaderName, HeaderValue); 1] {
    let secure = if secure { "; Secure" } else { "" };
    let cookie =
        format!("{COOKIE}={token}; Path=/; Max-Age={max_age}; HttpOnly; SameSite=Strict{secure}");
    [(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).expect("hex token"),
    )]
}

/// A year: phones stay logged in.
const COOKIE_MAX_AGE: u64 = 31_536_000;

/// Both ends of a connection.
#[derive(Clone, Copy, Debug)]
pub struct Peer {
    /// The client's address.
    pub remote: SocketAddr,
    /// The server's address the client connected to.
    pub local: SocketAddr,
}

impl Connected<IncomingStream<'_, tokio::net::TcpListener>> for Peer {
    fn connect_info(stream: IncomingStream<'_, tokio::net::TcpListener>) -> Self {
        let remote = *stream.remote_addr();
        Peer {
            remote,
            // Only fails on a closed socket. No client connects from the
            // unspecified address, so the client then counts as the PC
            // only over loopback.
            local: stream
                .io()
                .local_addr()
                .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0))),
        }
    }
}

/// Whether the client runs on this PC: it connected over loopback, or from
/// the very address it connected to (e.g. a browser on the PC opening the
/// PC's LAN address, when the server listens only there). A TCP client
/// can't fake its address, since it has to finish the handshake.
///
/// A request that a reverse proxy passed on comes from the proxy, which may
/// well be on this PC: it is from whoever the proxy serves, so it never
/// counts as the PC's. It is told by its `Host` being the `--proxied-as`
/// name, which only the proxy sends (the PC's own browser uses `localhost`
/// or an address), or by its carrying a header only proxies set
/// ([`PROXY_HEADERS`]). The `Host` holds even for a proxy that sets none of
/// them; the headers cover a proxy that passes on a different name. A
/// proxy has to set `X-Forwarded-For` itself rather than pass on a
/// client's, as Caddy does; a client that sends one directly only gives up
/// being local.
///
/// With `--proxied-as` set, only a loopback request for `localhost`, the
/// name the server prints and shows for the PC, counts. A proxy that
/// rewrites `Host` to an address it reaches the server by and sets no
/// forwarding header (nginx's `proxy_pass http://127.0.0.1:8787;` on its
/// own) then still can't pass its clients off as the PC; nor can one that
/// reaches the server by the PC's LAN address, which looks just like the
/// PC's own browser there. One whose upstream is written as `localhost`
/// can't be told from the PC's browser, so the README says to use
/// `127.0.0.1`. `serve` refuses a listen address that would leave the PC no
/// `localhost` to use.
fn is_local(peer: Peer, headers: &HeaderMap, uri: &Uri, proxied_as: Option<&str>) -> bool {
    if PROXY_HEADERS.iter().any(|h| headers.contains_key(*h))
        || for_proxied_name(headers, uri, proxied_as)
    {
        return false;
    }
    let remote = peer.remote.ip().to_canonical();
    if proxied_as.is_some() {
        return remote.is_loopback()
            && request_host(headers, uri)
                .is_some_and(|h| h.host().eq_ignore_ascii_case("localhost"));
    }
    remote.is_loopback() || remote == peer.local.ip().to_canonical()
}

/// Headers that only a proxy sets, which a browser never sends on its own:
/// RFC 7239's `Forwarded` and the common `X-Forwarded-*` and `X-Real-IP`.
const PROXY_HEADERS: &[&str] = &[
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-real-ip",
];

/// Whether the request is for the `--proxied-as` name, with any port.
fn for_proxied_name(headers: &HeaderMap, uri: &Uri, proxied_as: Option<&str>) -> bool {
    let Some(proxied_as) = proxied_as else {
        return false;
    };
    request_host(headers, uri).is_some_and(|h| is_proxied_name(h.host(), Some(proxied_as)))
}

async fn session(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    uri: Uri,
) -> Json<Session> {
    let local = is_local(peer, &headers, &uri, state.proxied_as.as_deref());
    Json(Session {
        logged_in: logged_in(&state, &headers),
        needs_setup: state.auth.needs_setup(),
        setup_allowed: local,
        lan_url: if local { state.lan_url.clone() } else { None },
        local_url: Some(state.local_url.clone()),
    })
}

async fn setup(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    uri: Uri,
    Json(req): Json<PinRequest>,
) -> ApiResult<impl IntoResponse> {
    if !is_local(peer, &headers, &uri, state.proxied_as.as_deref()) {
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            format!(
                "the PIN can only be set from a browser on the PC that runs the server, at {}",
                state.local_url
            ),
        ));
    }
    if !valid_pin(&req.pin) {
        return Err(AppError::new(
            StatusCode::BAD_REQUEST,
            format!("the PIN must be {MIN_PIN_LEN} to {MAX_PIN_LEN} digits"),
        ));
    }
    match state.auth.set_pin(&req.pin) {
        // Not Secure: a request for the proxied name is never local, so
        // it was refused above.
        Ok(token) => Ok((
            StatusCode::NO_CONTENT,
            with_cookie(&token, COOKIE_MAX_AGE, false),
        )),
        Err(SetupError::PinSet) => Err(AppError::new(StatusCode::CONFLICT, "a PIN is already set")),
        Err(SetupError::Other(e)) => Err(e.into()),
    }
}

async fn login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    uri: Uri,
    Json(req): Json<PinRequest>,
) -> ApiResult<impl IntoResponse> {
    let secure = for_proxied_name(&headers, &uri, state.proxied_as.as_deref());
    match state.auth.login(
        &req.pin,
        is_local(peer, &headers, &uri, state.proxied_as.as_deref()),
    ) {
        Ok(token) => Ok((
            StatusCode::NO_CONTENT,
            with_cookie(&token, COOKIE_MAX_AGE, secure),
        )),
        Err(LoginError::WrongPin) => Err(AppError::new(StatusCode::UNAUTHORIZED, "wrong PIN")),
        Err(LoginError::Locked(secs)) => Err(AppError::new(
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "too many wrong PINs; try again in {}, or log in on the PC that runs the server",
                wait_text(secs)
            ),
        )),
        Err(LoginError::NoPin) => Err(AppError::new(
            StatusCode::CONFLICT,
            "no PIN is set yet; open the page on the PC that runs the server to set one",
        )),
    }
}

/// `secs` in words, rounded up to the unit that suits it.
fn wait_text(secs: u64) -> String {
    match secs {
        0..120 => format!("{secs} seconds"),
        120..7200 => format!("{} minutes", secs.div_ceil(60)),
        _ => format!("{} hours", secs.div_ceil(3600)),
    }
}

async fn logout(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> impl IntoResponse {
    if let Some(token) = session_token(&headers) {
        state.auth.logout(token);
    }
    let secure = for_proxied_name(&headers, &uri, state.proxied_as.as_deref());
    (StatusCode::NO_CONTENT, with_cookie("", 0, secure))
}

async fn status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> ApiResult<Json<Status>> {
    require_login(&state, &headers)?;
    let check = state.game_running;
    // Telling which EML is there may mean hashing it. If that fails, the
    // rest of the status is still worth showing.
    let (eml, asi_loader, greeneye_loader) = {
        let state = state.clone();
        tokio::task::spawn_blocking(move || {
            use modremote_core::{AsiLoader, Eml, GreeneyeLoader};
            let Some(game) = &state.game else {
                return (Eml::Missing, AsiLoader::Missing, GreeneyeLoader::Missing);
            };
            let eml = state.eml.check(game, &state.eml_pin).unwrap_or_else(|e| {
                crate::log::info(format!("couldn't tell which EML is installed: {e:#}"));
                Eml::Unknown
            });
            let asi_loader = state.eml.asi_loader(game).unwrap_or_else(|e| {
                crate::log::info(format!(
                    "couldn't tell whether the ASI loader is installed: {e:#}"
                ));
                AsiLoader::Unknown
            });
            let greeneye_loader = state
                .eml
                .greeneye_loader(game, cfg!(windows))
                .unwrap_or_else(|e| {
                    crate::log::info(format!(
                        "couldn't tell whether the Greeneye Loader is installed: {e:#}"
                    ));
                    GreeneyeLoader::Unknown
                });
            (eml, asi_loader, greeneye_loader)
        })
        .await
        .unwrap_or_else(|e| {
            crate::log::info(format!("couldn't check for the mod loaders: {e}"));
            (
                modremote_core::Eml::Unknown,
                modremote_core::AsiLoader::Unknown,
                modremote_core::GreeneyeLoader::Unknown,
            )
        })
    };
    Ok(Json(Status {
        game_dir: state.game.as_ref().map(|g| g.root.display().to_string()),
        eml,
        eml_version: state.eml_pin.version.to_owned(),
        asi_loader,
        greeneye_loader,
        asi_loader_version: state.asi_loader_pin.version.to_owned(),
        game_running: tokio::task::spawn_blocking(check).await.unwrap_or(false),
        windows: cfg!(windows),
        save_backups_dir: state.save_backups_dir.display().to_string(),
    }))
}

async fn list_mods(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<ModInfo>>> {
    require_login(&state, &headers)?;
    let game = require_game(&state)?.clone();
    let mods = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<ModInfo>> {
        let mut mods = game.list()?;
        mods.extend(asi_mods::list(&game)?.iter().map(asi_mods::AsiMod::info));
        mods.extend(greeneye_mods::list(&game)?.iter().map(|m| m.info(&game)));
        // Enabled ones first, each group sorted by name, as `Game::list`.
        mods.sort_by_key(|m| (!m.enabled, m.name.to_lowercase(), m.folder.clone()));
        Ok(mods)
    })
    .await
    .map_err(anyhow::Error::from)??;
    Ok(Json(mods))
}

/// Says which mod a request is about isn't there.
fn locate(game: &Game, kind: ModKind, folder: &str) -> ApiResult<()> {
    let found = match kind {
        ModKind::Eml => game.locate(folder).map(|_| ()),
        ModKind::Asi => asi_mods::find(game, folder).map(|_| ()),
        ModKind::Greeneye => greeneye_mods::find(game, folder).map(|_| ()),
    };
    found.map_err(|e| AppError::new(StatusCode::NOT_FOUND, format!("{e:#}")))
}

async fn set_enabled(
    state: Arc<AppState>,
    headers: HeaderMap,
    kind: ModKind,
    folder: String,
    enable: bool,
) -> ApiResult<StatusCode> {
    require_login(&state, &headers)?;
    let changes = state.changes.clone().lock_owned().await;
    let game = require_stopped(&state).await?;
    locate(game, kind, &folder)?;
    // A rename may wait a moment on Windows (see `mods::rename`). As with
    // an upload, the lock goes with the move, which goes on even if the
    // client goes away.
    let game = game.clone();
    tokio::task::spawn_blocking(move || {
        let _changes = changes;
        match kind {
            ModKind::Eml => game.set_enabled(&folder, enable),
            ModKind::Asi => asi_mods::set_enabled(&game, &folder, enable),
            ModKind::Greeneye => greeneye_mods::set_enabled(&game, &folder, enable),
        }
    })
    .await
    .map_err(anyhow::Error::from)??;
    Ok(StatusCode::NO_CONTENT)
}

async fn enable(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(folder): Path<String>,
) -> ApiResult<StatusCode> {
    set_enabled(state, headers, ModKind::Eml, folder, true).await
}

async fn disable(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(folder): Path<String>,
) -> ApiResult<StatusCode> {
    set_enabled(state, headers, ModKind::Eml, folder, false).await
}

async fn enable_asi(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    set_enabled(state, headers, ModKind::Asi, id, true).await
}

async fn disable_asi(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    set_enabled(state, headers, ModKind::Asi, id, false).await
}

async fn delete_asi(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    remove(state, headers, ModKind::Asi, id).await
}

async fn enable_greeneye(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    set_enabled(state, headers, ModKind::Greeneye, id, true).await
}

async fn disable_greeneye(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    set_enabled(state, headers, ModKind::Greeneye, id, false).await
}

async fn delete_greeneye(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    remove(state, headers, ModKind::Greeneye, id).await
}

/// What the page names before a Greeneye mod is deleted.
async fn greeneye_extras(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<ExtraFiles>> {
    require_login(&state, &headers)?;
    let game = require_game(&state)?.clone();
    let files = tokio::task::spawn_blocking(move || -> ApiResult<ExtraFiles> {
        locate(&game, ModKind::Greeneye, &id)?;
        Ok(greeneye_mods::extra_files(&game, &id)?)
    })
    .await
    .map_err(anyhow::Error::from)??;
    Ok(Json(files))
}

async fn delete_mod(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(folder): Path<String>,
) -> ApiResult<StatusCode> {
    remove(state, headers, ModKind::Eml, folder).await
}

async fn remove(
    state: Arc<AppState>,
    headers: HeaderMap,
    kind: ModKind,
    folder: String,
) -> ApiResult<StatusCode> {
    require_login(&state, &headers)?;
    let changes = state.changes.clone().lock_owned().await;
    let game = require_stopped(&state).await?;
    locate(game, kind, &folder)?;
    // Deleting a big mod takes a while, and its move may wait on Windows,
    // so it runs as `set_enabled` does.
    let game = game.clone();
    tokio::task::spawn_blocking(move || {
        let _changes = changes;
        match kind {
            ModKind::Eml => game.delete(&folder),
            ModKind::Asi => asi_mods::delete(&game, &folder),
            ModKind::Greeneye => greeneye_mods::delete(&game, &folder),
        }
    })
    .await
    .map_err(anyhow::Error::from)??;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct UploadQuery {
    #[serde(default)]
    replace: bool,
}

/// Installs the zip in the form's `file` field.
async fn upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<UploadQuery>,
    mut form: Multipart,
) -> ApiResult<Json<InstallResult>> {
    use tokio::io::AsyncWriteExt as _;

    require_login(&state, &headers)?;
    // Fails fast instead of after the whole upload. The check under the
    // lock below is the one that counts.
    require_stopped(&state).await?;
    let bad = |e: String| AppError::new(StatusCode::BAD_REQUEST, e);
    // Mostly a bad form, but also a zip over the limit.
    let form_error = |e: axum::extract::multipart::MultipartError| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            AppError::new(
                e.status(),
                format!(
                    "the zip is too big: the limit is {} MiB",
                    MAX_UPLOAD_BYTES >> 20
                ),
            )
        } else {
            bad(e.body_text())
        }
    };

    let mut zip = None;
    while let Some(mut field) = form.next_field().await.map_err(form_error)? {
        if field.name() != Some("file") {
            continue;
        }
        let file = tempfile::tempfile().map_err(anyhow::Error::from)?;
        let mut file = tokio::fs::File::from_std(file);
        while let Some(chunk) = field.chunk().await.map_err(form_error)? {
            file.write_all(&chunk).await.map_err(anyhow::Error::from)?;
        }
        file.flush().await.map_err(anyhow::Error::from)?;
        zip = Some(file.into_std().await);
    }
    let mut zip = zip.ok_or_else(|| bad("the form has no file".into()))?;
    std::io::Seek::rewind(&mut zip).map_err(anyhow::Error::from)?;

    // The install goes on even if the client goes away and this handler is
    // dropped, so the lock goes with it rather than staying here.
    let changes = state.changes.clone().lock_owned().await;
    let game = require_stopped(&state).await?.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _changes = changes;
        let host = install::Host {
            windows: cfg!(windows),
            running: &state.game_running,
            back_up_saves: &|| {
                saves::back_up(&state.saves, &state.save_backups_dir, &state.game_running)
            },
        };
        install::install_zip(&game, zip, query.replace, &host)
    })
    .await
    .map_err(anyhow::Error::from)?;
    match result {
        Ok(r) => Ok(Json(r)),
        Err(InstallError::Conflicts { ids, removes }) => Err(AppError(
            StatusCode::CONFLICT,
            ApiError {
                error: format!("already installed: {}", ids.join(", ")),
                conflicts: ids,
                removes,
            },
        )),
        Err(InstallError::Running { saves_backup }) => Err(started_meanwhile(saves_backup)),
        Err(InstallError::Invalid(e)) => Err(bad(format!("{e:#}"))),
        // Not the zip's fault, e.g. the game's folder can't be written.
        Err(InstallError::Other(e)) => Err(e.into()),
    }
}

/// Downloads and installs the pinned EML. With `?replace=true`, another
/// `dbghelp.dll` is moved to `mods-backup/` first.
async fn install_eml(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<UploadQuery>,
) -> ApiResult<Json<EmlInstallResult>> {
    install_dll(state, headers, move |state, game, back_up_saves| {
        eml::install(
            game,
            &state.eml,
            &state.eml_pin,
            state.download,
            // The download can take minutes, so the game is checked again
            // before its folder changes.
            &state.game_running,
            back_up_saves,
            query.replace,
        )
    })
    .await
}

/// Downloads and installs the pinned Ultimate ASI Loader, unless another
/// `dinput8.dll` is there.
async fn install_asi_loader(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<EmlInstallResult>> {
    install_dll(state, headers, |state, game, back_up_saves| {
        asi::install(
            game,
            &state.eml,
            &state.asi_loader_pin,
            state.download,
            &state.game_running,
            back_up_saves,
        )
    })
    .await
}

/// Runs `install`, which installs EML or the ASI loader, while nothing
/// else changes and the game isn't running, and says what went wrong.
async fn install_dll(
    state: Arc<AppState>,
    headers: HeaderMap,
    install: impl FnOnce(
        &AppState,
        &Game,
        eml::BackUpSaves,
    ) -> Result<EmlInstallResult, eml::InstallError>
    + Send
    + 'static,
) -> ApiResult<Json<EmlInstallResult>> {
    require_login(&state, &headers)?;
    // As with an upload, the lock goes with the install, which goes on even
    // if the client goes away.
    let changes = state.changes.clone().lock_owned().await;
    require_stopped(&state).await?;
    let result = {
        let state = state.clone();
        tokio::task::spawn_blocking(move || {
            let _changes = changes;
            let game = state.game.as_ref().expect("checked by require_stopped");
            let back_up_saves =
                || saves::back_up(&state.saves, &state.save_backups_dir, &state.game_running);
            install(&state, game, &back_up_saves)
        })
        .await
        .map_err(anyhow::Error::from)?
    };
    match result {
        Ok(r) => Ok(Json(r)),
        Err(eml::InstallError::Conflict) => Err(AppError(
            StatusCode::CONFLICT,
            ApiError {
                error: format!(
                    "the game's folder already has a {} that isn't EML v{}",
                    eml::DBGHELP,
                    state.eml_pin.version
                ),
                conflicts: vec![eml::DBGHELP.to_owned()],
                removes: Vec::new(),
            },
        )),
        Err(eml::InstallError::Dinput8) => Err(AppError::new(
            StatusCode::CONFLICT,
            format!(
                "EML is already installed as {}, which is left alone",
                eml::DINPUT8
            ),
        )),
        Err(eml::InstallError::Taken) => Err(AppError::new(
            StatusCode::CONFLICT,
            format!(
                "the game's folder has a {} that isn't the Ultimate ASI Loader, e.g. EML's, Kiln's or the Greeneye Loader, so the loader can't be installed by that name. It's left alone",
                eml::DINPUT8
            ),
        )),
        Err(eml::InstallError::Running { saves_backup }) => Err(started_meanwhile(saves_backup)),
        Err(eml::InstallError::Download(e)) => {
            Err(AppError::new(StatusCode::BAD_GATEWAY, format!("{e:#}")))
        }
        Err(eml::InstallError::Other(e)) => Err(e.into()),
    }
}

/// Says that the game was started during an install, so nothing was
/// installed, and where the save games were backed up, if they were.
fn started_meanwhile(saves_backup: Option<saves::Backup>) -> AppError {
    AppError::new(
        StatusCode::CONFLICT,
        match saves_backup {
            Some(b) if b.game_started => format!(
                "{MODS_RUNNING} It started while the save games were being backed up to {}, so the backup may hold a half-written save.",
                b.dir.display()
            ),
            Some(b) => format!(
                "{MODS_RUNNING} The save games were backed up to {} first.",
                b.dir.display()
            ),
            None => MODS_RUNNING.to_owned(),
        },
    )
}

const SAVES_RUNNING: &str = "Enshrouded is running and may be writing its saves, so quit it first.";

/// Copies the save games into a new folder in `save_backups_dir`. Refused
/// while the game runs, which could be writing them. It needs no game
/// folder: on Windows, the saves can be found without one.
async fn back_up_saves(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<SavesBackupResult>> {
    require_login(&state, &headers)?;
    let changes = state.changes.clone().lock_owned().await;
    refuse_while_running(&state, SAVES_RUNNING).await?;
    let backup = {
        let state = state.clone();
        tokio::task::spawn_blocking(move || {
            let _changes = changes;
            saves::back_up(&state.saves, &state.save_backups_dir, &state.game_running)
        })
        .await
        .map_err(anyhow::Error::from)??
    };
    if let Some(b) = &backup
        && b.game_started
    {
        return Err(AppError::new(
            StatusCode::CONFLICT,
            format!(
                "Enshrouded started while the save games were being backed up to {}, so the backup may hold a half-written save. Quit the game and back up again.",
                b.dir.display()
            ),
        ));
    }
    let (backup, skipped) = match backup {
        Some(b) => (Some(b.dir.display().to_string()), b.skipped),
        None => (None, Vec::new()),
    };
    Ok(Json(SavesBackupResult { backup, skipped }))
}

impl From<OpenError> for AppError {
    fn from(e: OpenError) -> Self {
        match e {
            OpenError::NotFound => AppError::new(
                StatusCode::NOT_FOUND,
                "that isn't in the save backups; it may have been deleted on the PC",
            ),
            OpenError::Other(e) => e.into(),
        }
    }
}

#[derive(Deserialize)]
struct BackupsQuery {
    /// The names on the way from the backups folder, joined with `/`.
    /// Empty for the backups folder itself.
    #[serde(default)]
    path: String,
}

/// Lists a folder in the save backups. Reading them is fine while the game
/// runs or a change is under way: a backup only shows once it's complete.
async fn list_backups(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<BackupsQuery>,
) -> ApiResult<Json<Vec<BackupEntry>>> {
    require_login(&state, &headers)?;
    // Adding up the folders' sizes reads all of them.
    let entries =
        tokio::task::spawn_blocking(move || backups::list(&state.save_backups_dir, &query.path))
            .await
            .map_err(anyhow::Error::from)??;
    Ok(Json(entries))
}

/// Sends a file in the save backups.
async fn download_backup_file(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<BackupsQuery>,
) -> ApiResult<Response> {
    require_login(&state, &headers)?;
    let file = tokio::task::spawn_blocking(move || {
        backups::open_file(&state.save_backups_dir, &query.path)
    })
    .await
    .map_err(anyhow::Error::from)??;
    let mut resp = download(&file.name, "application/octet-stream", file.body);
    resp.headers_mut()
        .insert(header::CONTENT_LENGTH, file.len.into());
    Ok(resp)
}

/// Sends a whole backup as a zip.
async fn download_backup_zip(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<BackupsQuery>,
) -> ApiResult<Response> {
    require_login(&state, &headers)?;
    let name = format!("{}.zip", query.path);
    let body =
        tokio::task::spawn_blocking(move || backups::zip(&state.save_backups_dir, &query.path))
            .await
            .map_err(anyhow::Error::from)??;
    Ok(download(&name, "application/zip", body))
}

/// An answer the browser saves as `name` and never shows as a page, which
/// would run as part of this one.
fn download(name: &str, content_type: &'static str, body: axum::body::Body) -> Response {
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (header::CONTENT_DISPOSITION, attachment(name)),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        body,
    )
        .into_response()
}

/// A `Content-Disposition` with `name` in full as RFC 6266's `filename*`,
/// and in plain ASCII for what doesn't know that.
fn attachment(name: &str) -> HeaderValue {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_. ()".contains(c);
    let ascii: String = name
        .chars()
        .map(|c| if plain(c) { c } else { '_' })
        .collect();
    let mut full = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
            full.push(b as char);
        } else {
            full.push_str(&format!("%{b:02X}"));
        }
    }
    HeaderValue::from_str(&format!(
        "attachment; filename=\"{ascii}\"; filename*=UTF-8''{full}"
    ))
    .expect("only ASCII")
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write as _};

    use axum::body::{Body, to_bytes};
    use axum::extract::connect_info::MockConnectInfo;
    use axum::http::Request;
    use tower::ServiceExt as _;

    use super::*;
    use crate::mods::tests::write_mod;

    struct Harness {
        _tmp: tempfile::TempDir,
        game: Game,
        state: Arc<AppState>,
    }

    /// Serves the fake EML or the fake ASI loader, by the pin's URL.
    fn fake_download(url: &str, dest: &std::path::Path, max: u64) -> anyhow::Result<()> {
        if url == crate::asi::tests::fake_pin().url {
            crate::asi::tests::fake_download(url, dest, max)
        } else {
            crate::eml::tests::fake_download(url, dest, max)
        }
    }

    fn harness(running: fn() -> bool) -> Harness {
        harness_proxied_as(running, Some(PROXIED_AS))
    }

    fn harness_proxied_as(running: fn() -> bool, proxied_as: Option<&str>) -> Harness {
        let tmp = tempfile::tempdir().unwrap();
        let game = Game::new(tmp.path().join("game"));
        std::fs::create_dir_all(&game.root).unwrap();
        static ASSETS: &[Asset] = &[Asset {
            path: "/",
            content_type: "text/html",
            bytes: b"<html>",
        }];
        let state = Arc::new(AppState {
            game: Some(game.clone()),
            auth: Auth::load(tmp.path().join("config.json")).unwrap(),
            assets: ASSETS,
            lan_url: Some("http://192.168.1.2:8787".into()),
            local_url: "http://localhost:8787/".into(),
            game_running: running,
            changes: Default::default(),
            eml: Default::default(),
            eml_pin: crate::eml::tests::fake_pin(),
            asi_loader_pin: crate::asi::tests::fake_pin(),
            download: fake_download,
            proxied_as: proxied_as.map(Into::into),
            saves: crate::saves::tests::fake_saves(tmp.path()),
            save_backups_dir: tmp.path().join("save-backups"),
        });
        Harness {
            _tmp: tmp,
            game,
            state,
        }
    }

    impl Harness {
        /// Sends a request from `from`, with `cookie` if given.
        async fn send(&self, from: [u8; 4], req: Request<Body>) -> (StatusCode, HeaderMap, String) {
            let mut req = req;
            if !req.headers().contains_key(header::HOST) && req.uri().authority().is_none() {
                let host = if from == LOCAL {
                    "localhost:8787"
                } else {
                    "192.168.1.2:8787"
                };
                req.headers_mut()
                    .insert(header::HOST, HeaderValue::from_static(host));
            }
            let app = router(self.state.clone()).layer(MockConnectInfo(Peer {
                remote: SocketAddr::from((from, 50000)),
                local: SocketAddr::from((if from == LOCAL { LOCAL } else { PC }, 8787)),
            }));
            let resp = app.oneshot(req).await.unwrap();
            let status = resp.status();
            let headers = resp.headers().clone();
            let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
            (status, headers, String::from_utf8_lossy(&body).into_owned())
        }

        /// Sets up a PIN from the PC and returns the session cookie.
        async fn log_in(&self) -> String {
            let (status, headers, body) = self
                .send(LOCAL, json_post("/api/setup", r#"{"pin":"1234"}"#))
                .await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
            cookie_of(&headers)
        }
    }

    const LOCAL: [u8; 4] = [127, 0, 0, 1];
    const PHONE: [u8; 4] = [192, 168, 1, 50];
    /// The PC's LAN address, which a browser on the PC can connect from too.
    const PC: [u8; 4] = [192, 168, 1, 2];
    /// The harness's --proxied-as.
    const PROXIED_AS: &str = "modremote.example.home";

    /// A request as a reverse proxy on the PC passes it on from a phone.
    fn proxied(mut req: Request<Body>) -> Request<Body> {
        let headers = req.headers_mut();
        headers.insert(header::HOST, HeaderValue::from_static(PROXIED_AS));
        headers.insert("x-forwarded-for", HeaderValue::from_static("192.168.1.50"));
        if req.method() != Method::GET {
            req.headers_mut().insert(
                header::ORIGIN,
                HeaderValue::from_static("https://modremote.example.home"),
            );
        }
        req
    }

    fn json_post(uri: &str, body: &str) -> Request<Body> {
        Request::post(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_owned()))
            .unwrap()
    }

    fn with(cookie: &str, mut req: Request<Body>) -> Request<Body> {
        req.headers_mut()
            .insert(header::COOKIE, cookie.parse().unwrap());
        req
    }

    fn cookie_of(headers: &HeaderMap) -> String {
        let set = headers.get(header::SET_COOKIE).unwrap().to_str().unwrap();
        set.split(';').next().unwrap().to_owned()
    }

    fn upload_req(uri: &str, zip: Vec<u8>) -> Request<Body> {
        let boundary = "XyZ";
        let mut body = Vec::new();
        write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"m.zip\"\r\nContent-Type: application/zip\r\n\r\n"
        )
        .unwrap();
        body.extend(zip);
        write!(body, "\r\n--{boundary}--\r\n").unwrap();
        Request::post(uri)
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap()
    }

    fn mod_zip(id: &str, version: &str) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        w.start_file(
            format!("{id}/mod.json"),
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        write!(
            w,
            r#"{{"id":"{id}","name":"{id}","version":"{version}","capabilities":["patch"]}}"#
        )
        .unwrap();
        w.finish().unwrap().into_inner()
    }

    #[tokio::test]
    async fn serves_the_page() {
        let h = harness(|| false);
        let (status, headers, body) = h
            .send(PHONE, Request::get("/").body(Body::empty()).unwrap())
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "text/html");
        assert_eq!(body, "<html>");
    }

    #[tokio::test]
    async fn only_the_pc_sets_the_pin() {
        let h = harness(|| false);
        let get = || Request::get("/api/session").body(Body::empty()).unwrap();

        let (_, _, body) = h.send(PHONE, get()).await;
        let s: Session = serde_json::from_str(&body).unwrap();
        assert!(s.needs_setup && !s.setup_allowed && !s.logged_in && s.lan_url.is_none());

        let (status, _, _) = h
            .send(PHONE, json_post("/api/setup", r#"{"pin":"1234"}"#))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (_, _, body) = h.send(LOCAL, get()).await;
        let s: Session = serde_json::from_str(&body).unwrap();
        assert!(s.setup_allowed);
        assert_eq!(s.lan_url.as_deref(), Some("http://192.168.1.2:8787"));

        let (status, _, _) = h
            .send(LOCAL, json_post("/api/setup", r#"{"pin":"12"}"#))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let cookie = h.log_in().await;
        let (_, _, body) = h.send(LOCAL, with(&cookie, get())).await;
        let s: Session = serde_json::from_str(&body).unwrap();
        assert!(s.logged_in && !s.needs_setup);

        // Only once.
        let (status, _, _) = h
            .send(LOCAL, json_post("/api/setup", r#"{"pin":"9999"}"#))
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
    }

    /// With --listen on the PC's LAN address only, the PC's browser
    /// connects from that address, not loopback.
    #[tokio::test]
    async fn the_pc_sets_the_pin_through_its_lan_address() {
        let h = harness_proxied_as(|| false, None);
        let (_, _, body) = h
            .send(
                PC,
                Request::get("/api/session").body(Body::empty()).unwrap(),
            )
            .await;
        let s: Session = serde_json::from_str(&body).unwrap();
        assert!(s.setup_allowed);

        let (status, _, body) = h
            .send(PC, json_post("/api/setup", r#"{"pin":"1234"}"#))
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }

    #[tokio::test]
    async fn refuses_other_hosts() {
        let h = harness(|| false);
        // A page whose name was pointed at 127.0.0.1 can't set the PIN.
        for host in [
            "evil.example:8787",
            "evil.example",
            "localhost.evil.example:8787",
        ] {
            let mut req = json_post("/api/setup", r#"{"pin":"1234"}"#);
            req.headers_mut()
                .insert(header::HOST, HeaderValue::from_static(host));
            let (status, _, _) = h.send(LOCAL, req).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{host}");
        }
        assert!(h.state.auth.needs_setup());

        for host in [
            "localhost:8787",
            "LOCALHOST",
            "127.0.0.1:8787",
            "[::1]:8787",
            "192.168.1.2",
        ] {
            let mut req = Request::get("/api/session").body(Body::empty()).unwrap();
            req.headers_mut()
                .insert(header::HOST, HeaderValue::from_static(host));
            let (status, _, _) = h.send(LOCAL, req).await;
            assert_eq!(status, StatusCode::OK, "{host}");
        }
    }

    #[tokio::test]
    async fn refuses_changes_from_other_origins() {
        let h = harness(|| false);
        let cookie = h.log_in().await;
        std::fs::create_dir_all(h.game.enabled_dir().join("bags")).unwrap();
        // A page served by another program on the same address.
        for origin in ["http://localhost:3000", "null", "http://evil.example"] {
            let mut req = with(
                &cookie,
                Request::delete("/api/mods/bags")
                    .body(Body::empty())
                    .unwrap(),
            );
            req.headers_mut()
                .insert(header::ORIGIN, HeaderValue::from_static(origin));
            let (status, _, _) = h.send(LOCAL, req).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{origin}");
        }
        assert!(h.game.enabled_dir().join("bags").is_dir());

        // The page itself, and reads from anywhere.
        let mut req = Request::get("/api/mods").body(Body::empty()).unwrap();
        req.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("http://localhost:3000"),
        );
        let (status, _, _) = h.send(LOCAL, with(&cookie, req)).await;
        assert_eq!(status, StatusCode::OK);
        let mut req = with(
            &cookie,
            Request::delete("/api/mods/bags")
                .body(Body::empty())
                .unwrap(),
        );
        req.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("http://LOCALHOST:8787"),
        );
        let (status, _, body) = h.send(LOCAL, req).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }

    #[test]
    fn says_how_long_to_wait() {
        assert_eq!(wait_text(61), "61 seconds");
        assert_eq!(wait_text(121), "3 minutes");
        assert_eq!(wait_text(86400), "24 hours");
    }

    #[tokio::test]
    async fn the_phone_logs_in_with_the_pin() {
        let h = harness(|| false);
        h.log_in().await;
        let (status, _, _) = h
            .send(PHONE, json_post("/api/login", r#"{"pin":"0000"}"#))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, headers, _) = h
            .send(PHONE, json_post("/api/login", r#"{"pin":"1234"}"#))
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(
            set.contains("HttpOnly") && set.contains("SameSite=Strict"),
            "{set}"
        );
        let cookie = cookie_of(&headers);

        let (status, _, _) = h
            .send(
                PHONE,
                with(
                    &cookie,
                    Request::get("/api/mods").body(Body::empty()).unwrap(),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::OK);

        h.send(
            PHONE,
            with(
                &cookie,
                Request::post("/api/logout").body(Body::empty()).unwrap(),
            ),
        )
        .await;
        let (status, _, _) = h
            .send(
                PHONE,
                with(
                    &cookie,
                    Request::get("/api/mods").body(Body::empty()).unwrap(),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn everything_else_needs_a_session() {
        let h = harness(|| false);
        h.log_in().await;
        write_mod(&h.game.enabled_dir(), "a", "a", "A");
        let reqs = [
            Request::get("/api/status").body(Body::empty()).unwrap(),
            Request::get("/api/mods").body(Body::empty()).unwrap(),
            Request::post("/api/mods/a/disable")
                .body(Body::empty())
                .unwrap(),
            Request::post("/api/mods/a/enable")
                .body(Body::empty())
                .unwrap(),
            Request::delete("/api/mods/a").body(Body::empty()).unwrap(),
            upload_req("/api/upload", mod_zip("b", "1")),
        ];
        for req in reqs {
            let uri = req.uri().clone();
            let (status, _, _) = h.send(PHONE, with("modremote_session=forged", req)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
        }
        assert!(h.game.enabled_dir().join("a").is_dir());
        assert!(!h.game.enabled_dir().join("b").exists());
    }

    #[tokio::test]
    async fn manages_mods() {
        let h = harness(|| false);
        let c = h.log_in().await;
        let mods = async || -> Vec<ModInfo> {
            let (_, _, body) = h
                .send(
                    PHONE,
                    with(&c, Request::get("/api/mods").body(Body::empty()).unwrap()),
                )
                .await;
            serde_json::from_str(&body).unwrap()
        };

        let (status, _, body) = h
            .send(
                PHONE,
                with(&c, upload_req("/api/upload", mod_zip("bags", "1.0"))),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let r: InstallResult = serde_json::from_str(&body).unwrap();
        assert_eq!(r.installed, ["bags"]);
        assert!(mods().await[0].enabled);

        let (status, _, _) = h
            .send(
                PHONE,
                with(
                    &c,
                    Request::post("/api/mods/bags/disable")
                        .body(Body::empty())
                        .unwrap(),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(!mods().await[0].enabled);

        // The same id again needs ?replace=true.
        let (status, _, body) = h
            .send(
                PHONE,
                with(&c, upload_req("/api/upload", mod_zip("bags", "2.0"))),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let e: ApiError = serde_json::from_str(&body).unwrap();
        assert_eq!(e.conflicts, ["bags"]);
        let (status, _, body) = h
            .send(
                PHONE,
                with(
                    &c,
                    upload_req("/api/upload?replace=true", mod_zip("bags", "2.0")),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(mods().await[0].version.as_deref(), Some("2.0"));

        let (status, _, _) = h
            .send(
                PHONE,
                with(
                    &c,
                    Request::delete("/api/mods/bags")
                        .body(Body::empty())
                        .unwrap(),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(mods().await.is_empty());

        let (status, _, _) = h
            .send(
                PHONE,
                with(
                    &c,
                    Request::delete("/api/mods/bags")
                        .body(Body::empty())
                        .unwrap(),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = h
            .send(
                PHONE,
                with(
                    &c,
                    Request::delete("/api/mods/..").body(Body::empty()).unwrap(),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, _, body) = h
            .send(PHONE, with(&c, upload_req("/api/upload", b"junk".to_vec())))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }

    #[tokio::test]
    async fn refuses_changes_while_the_game_runs() {
        let h = harness(|| true);
        let c = h.log_in().await;
        write_mod(&h.game.enabled_dir(), "a", "a", "A");

        let (_, _, body) = h
            .send(
                PHONE,
                with(&c, Request::get("/api/status").body(Body::empty()).unwrap()),
            )
            .await;
        let s: Status = serde_json::from_str(&body).unwrap();
        assert!(s.game_running);
        assert_eq!(s.eml, modremote_core::Eml::Missing);

        let (status, _, body) = h
            .send(
                PHONE,
                with(
                    &c,
                    Request::post("/api/mods/a/disable")
                        .body(Body::empty())
                        .unwrap(),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(body.contains("quit it first"), "{body}");
        let (status, _, _) = h
            .send(
                PHONE,
                with(&c, upload_req("/api/upload", mod_zip("b", "1"))),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(h.game.enabled_dir().join("a").is_dir());
        let (status, _, body) = h
            .send(PHONE, with(&c, eml_install("/api/eml/install")))
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(!h.game.root.join("dbghelp.dll").exists());
    }

    fn eml_install(uri: &str) -> Request<Body> {
        Request::post(uri).body(Body::empty()).unwrap()
    }

    async fn eml_status(h: &Harness, cookie: &str) -> Status {
        let (status, _, body) = h
            .send(
                PHONE,
                with(
                    cookie,
                    Request::get("/api/status").body(Body::empty()).unwrap(),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    /// An unreadable `dbghelp.dll` leaves the EML line unknown, not the
    /// whole status failing.
    #[cfg(unix)]
    #[tokio::test]
    async fn status_survives_an_unreadable_eml() {
        use std::os::unix::fs::PermissionsExt as _;

        use modremote_core::Eml;

        let h = harness(|| false);
        let dll = h.game.root.join("dbghelp.dll");
        std::fs::write(&dll, "MZ").unwrap();
        std::fs::set_permissions(&dll, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&dll).is_ok() {
            // Running as root, which reads it anyway.
            return;
        }
        let c = h.log_in().await;
        assert_eq!(eml_status(&h, &c).await.eml, Eml::Unknown);
    }

    #[tokio::test]
    async fn installs_eml() {
        use modremote_core::Eml;

        let h = harness(|| false);
        let (status, _, _) = h.send(PHONE, eml_install("/api/eml/install")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(!h.game.root.join("dbghelp.dll").exists());

        let c = h.log_in().await;
        let s = eml_status(&h, &c).await;
        assert_eq!(s.eml, Eml::Missing);
        assert_eq!(s.eml_version, "9.9.9");
        assert_eq!(s.windows, cfg!(windows));

        let (status, _, body) = h
            .send(PHONE, with(&c, eml_install("/api/eml/install")))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let r: EmlInstallResult = serde_json::from_str(&body).unwrap();
        assert_eq!(r.backup, None);
        let saves = r.saves_backup.expect("the saves were backed up");
        assert!(
            std::path::Path::new(&saves)
                .join("saved-games/3ad85aea")
                .is_file()
        );
        assert_eq!(eml_status(&h, &c).await.eml, Eml::Current);

        std::fs::write(h.game.root.join("dbghelp.dll"), "MZ old").unwrap();
        assert_eq!(eml_status(&h, &c).await.eml, Eml::Other);
        let (status, _, body) = h
            .send(PHONE, with(&c, eml_install("/api/eml/install")))
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let e: ApiError = serde_json::from_str(&body).unwrap();
        assert_eq!(e.conflicts, ["dbghelp.dll"]);

        let (status, _, body) = h
            .send(
                PHONE,
                with(&c, eml_install("/api/eml/install?replace=true")),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let r: EmlInstallResult = serde_json::from_str(&body).unwrap();
        assert!(r.backup.is_some());
        assert_eq!(eml_status(&h, &c).await.eml, Eml::Current);
    }

    async fn mods_of(h: &Harness, cookie: &str) -> Vec<ModInfo> {
        let req = with(
            cookie,
            Request::get("/api/mods").body(Body::empty()).unwrap(),
        );
        let (status, _, body) = h.send(PHONE, req).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    fn asi_zip(name: &str, body: &str) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (path, body) in [
            (format!("{name}/Scripts/{name}.asi"), body),
            (format!("{name}/readme.txt"), "hi"),
        ] {
            w.start_file(path, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    #[tokio::test]
    async fn manages_asi_mods() {
        use modremote_core::ModKind;

        let h = harness(|| false);
        let c = h.log_in().await;
        write_mod(&h.game.enabled_dir(), "bags", "bags", "Bags");
        let (status, _, body) = h
            .send(
                PHONE,
                with(&c, upload_req("/api/upload", asi_zip("Chests", "MZ 1"))),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let r: InstallResult = serde_json::from_str(&body).unwrap();
        assert_eq!(r.installed, ["Chests"]);
        assert_eq!(r.left_out, ["Chests/readme.txt"]);

        let mods = mods_of(&h, &c).await;
        let summary: Vec<_> = mods
            .iter()
            .map(|m| (m.kind, m.folder.as_str(), m.enabled))
            .collect();
        assert_eq!(
            summary,
            [(ModKind::Eml, "bags", true), (ModKind::Asi, "chests", true)]
        );

        let post = |uri: &str| with(&c, Request::post(uri).body(Body::empty()).unwrap());
        let (status, _, body) = h.send(PHONE, post("/api/asi-mods/chests/disable")).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert!(h.game.root.join("Scripts/Chests.asi.disabled").is_file());
        // Disabled ones come last.
        assert_eq!(mods_of(&h, &c).await[1].folder, "chests");
        assert!(!mods_of(&h, &c).await[1].enabled);

        // An EML mod of that name is another mod.
        let (status, _, _) = h.send(PHONE, post("/api/mods/chests/enable")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = h.send(PHONE, post("/api/asi-mods/bags/enable")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // An update asks first.
        let (status, _, body) = h
            .send(
                PHONE,
                with(&c, upload_req("/api/upload", asi_zip("Chests", "MZ 2"))),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let e: ApiError = serde_json::from_str(&body).unwrap();
        assert_eq!(e.conflicts, ["Chests"]);
        let (status, _, body) = h
            .send(
                PHONE,
                with(
                    &c,
                    upload_req("/api/upload?replace=true", asi_zip("Chests", "MZ 2")),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            std::fs::read_to_string(h.game.root.join("Scripts/Chests.asi.disabled")).unwrap(),
            "MZ 2"
        );

        let (status, _, body) = h
            .send(
                PHONE,
                with(
                    &c,
                    Request::delete("/api/asi-mods/chests")
                        .body(Body::empty())
                        .unwrap(),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(mods_of(&h, &c).await.len(), 1);
        assert!(!h.game.root.join("Scripts/Chests.asi.disabled").exists());
    }

    #[tokio::test]
    async fn installs_the_asi_loader() {
        use modremote_core::{AsiLoader, Eml};

        let h = harness(|| false);
        let install = || {
            Request::post("/api/asi-loader/install")
                .body(Body::empty())
                .unwrap()
        };
        let (status, _, _) = h.send(PHONE, install()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let c = h.log_in().await;
        let s = eml_status(&h, &c).await;
        assert_eq!(s.asi_loader, AsiLoader::Missing);
        assert_eq!(s.asi_loader_version, "8.8.8");

        let (status, _, body) = h.send(PHONE, with(&c, install())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let r: EmlInstallResult = serde_json::from_str(&body).unwrap();
        assert!(r.installed);
        assert!(r.saves_backup.is_some());
        let s = eml_status(&h, &c).await;
        assert_eq!(s.asi_loader, AsiLoader::Installed);
        // The loader isn't EML, which can still be installed.
        assert_eq!(s.eml, Eml::Missing);
        let (status, _, body) = h
            .send(PHONE, with(&c, eml_install("/api/eml/install")))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let s = eml_status(&h, &c).await;
        assert_eq!((s.eml, s.asi_loader), (Eml::Current, AsiLoader::Installed));

        // Another tool's dinput8.dll is left alone.
        std::fs::write(h.game.root.join("dinput8.dll"), "MZ Kiln").unwrap();
        assert_eq!(eml_status(&h, &c).await.asi_loader, AsiLoader::Taken);
        let (status, _, body) = h.send(PHONE, with(&c, install())).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(body.contains("left alone"), "{body}");
        assert_eq!(
            std::fs::read(h.game.root.join("dinput8.dll")).unwrap(),
            b"MZ Kiln"
        );
    }

    #[tokio::test]
    async fn the_asi_loader_waits_for_the_game_to_quit() {
        let h = harness(|| true);
        let c = h.log_in().await;
        let (status, _, body) = h
            .send(
                PHONE,
                with(
                    &c,
                    Request::post("/api/asi-loader/install")
                        .body(Body::empty())
                        .unwrap(),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(!h.game.root.join("dinput8.dll").exists());
    }

    #[tokio::test]
    async fn serves_the_proxied_name() {
        let h = harness(|| false);
        let cookie = h.log_in().await;
        std::fs::create_dir_all(h.game.enabled_dir().join("bags")).unwrap();
        let req = proxied(with(
            &cookie,
            Request::get("/api/mods").body(Body::empty()).unwrap(),
        ));
        let (status, _, _) = h.send(LOCAL, req).await;
        assert_eq!(status, StatusCode::OK);

        // A name under it, or one it starts, is another host.
        for host in [
            "x.modremote.example.home",
            "modremote.example.home.evil.example",
        ] {
            let mut req = Request::get("/api/session").body(Body::empty()).unwrap();
            req.headers_mut()
                .insert(header::HOST, HeaderValue::from_static(host));
            let (status, _, _) = h.send(LOCAL, req).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{host}");
        }

        // Changes need the page's own origin, over HTTPS.
        for origin in [
            "http://modremote.example.home",
            "https://modremote.example.home:8443",
            "https://evil.example",
            "null",
        ] {
            let mut req = proxied(with(
                &cookie,
                Request::delete("/api/mods/bags")
                    .body(Body::empty())
                    .unwrap(),
            ));
            req.headers_mut()
                .insert(header::ORIGIN, HeaderValue::from_static(origin));
            let (status, _, _) = h.send(LOCAL, req).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{origin}");
        }
        assert!(h.game.enabled_dir().join("bags").is_dir());
        let req = proxied(with(
            &cookie,
            Request::delete("/api/mods/bags")
                .body(Body::empty())
                .unwrap(),
        ));
        let (status, _, _) = h.send(LOCAL, req).await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        // On another port, the origin still has to be HTTPS.
        std::fs::create_dir_all(h.game.enabled_dir().join("bags")).unwrap();
        for (origin, want) in [
            ("http://modremote.example.home:8443", StatusCode::FORBIDDEN),
            (
                "https://modremote.example.home:8443",
                StatusCode::NO_CONTENT,
            ),
        ] {
            let mut req = proxied(with(
                &cookie,
                Request::delete("/api/mods/bags")
                    .body(Body::empty())
                    .unwrap(),
            ));
            req.headers_mut().insert(
                header::HOST,
                HeaderValue::from_static("modremote.example.home:8443"),
            );
            req.headers_mut()
                .insert(header::ORIGIN, HeaderValue::from_static(origin));
            let (status, _, _) = h.send(LOCAL, req).await;
            assert_eq!(status, want, "{origin}");
        }
    }

    #[tokio::test]
    async fn the_cookie_is_secure_on_the_proxied_name() {
        let h = harness(|| false);
        let (_, headers, _) = h
            .send(LOCAL, json_post("/api/setup", r#"{"pin":"1234"}"#))
            .await;
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(!set.contains("Secure"), "{set}");

        let login = || proxied(json_post("/api/login", r#"{"pin":"1234"}"#));
        let (status, headers, _) = h.send(LOCAL, login()).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(set.ends_with("; Secure"), "{set}");
        let cookie = cookie_of(&headers);

        let logout = proxied(with(
            &cookie,
            Request::post("/api/logout").body(Body::empty()).unwrap(),
        ));
        let (status, headers, _) = h.send(LOCAL, logout).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(
            set.contains("Max-Age=0") && set.ends_with("; Secure"),
            "{set}"
        );
    }

    #[tokio::test]
    async fn a_refused_host_is_told_the_proxied_name() {
        let h = harness(|| false);
        let mut req = Request::get("/api/session").body(Body::empty()).unwrap();
        req.headers_mut().insert(
            header::HOST,
            HeaderValue::from_static("modremote.example.hom"),
        );
        let (status, _, body) = h.send(LOCAL, req).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(body.contains("https://modremote.example.home/"), "{body}");
    }

    #[tokio::test]
    async fn without_proxied_as_only_local_names_are_served() {
        let h = harness_proxied_as(|| false, None);
        let mut req = Request::get("/api/session").body(Body::empty()).unwrap();
        req.headers_mut()
            .insert(header::HOST, HeaderValue::from_static(PROXIED_AS));
        let (status, _, body) = h.send(LOCAL, req).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(
            body.contains("open the page by the PC's IP address or as localhost")
                && !body.contains("https://"),
            "{body}"
        );
        // The PC still sets the PIN by localhost, and gets no Secure cookie.
        let (status, headers, body) = h
            .send(LOCAL, json_post("/api/setup", r#"{"pin":"1234"}"#))
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(!set.contains("Secure"), "{set}");
    }

    #[tokio::test]
    async fn the_proxied_name_may_end_in_a_dot() {
        let h = harness(|| false);
        let cookie = h.log_in().await;
        let mut req = with(
            &cookie,
            Request::get("/api/session").body(Body::empty()).unwrap(),
        );
        req.headers_mut().insert(
            header::HOST,
            HeaderValue::from_static("modremote.example.home."),
        );
        let (status, _, body) = h.send(LOCAL, req).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        // It is still the proxied name, so not the PC.
        let s: Session = serde_json::from_str(&body).unwrap();
        assert!(!s.setup_allowed && s.lan_url.is_none());
        // Only one dot.
        let mut req = Request::get("/api/session").body(Body::empty()).unwrap();
        req.headers_mut().insert(
            header::HOST,
            HeaderValue::from_static("modremote.example.home.."),
        );
        let (status, _, _) = h.send(LOCAL, req).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn the_proxied_name_is_not_the_pc_without_x_forwarded_for() {
        let h = harness(|| false);
        for host in ["modremote.example.home", "Modremote.Example.Home:8443"] {
            let mut req = json_post("/api/setup", r#"{"pin":"1234"}"#);
            req.headers_mut()
                .insert(header::HOST, HeaderValue::from_static(host));
            let (status, _, body) = h.send(LOCAL, req).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{host}: {body}");
        }
        assert!(h.state.auth.needs_setup());
    }

    /// With --proxied-as, loopback counts as the PC only for `localhost`:
    /// a proxy that rewrites Host to its upstream address and sets no
    /// X-Forwarded-For (nginx's default) can't pass phones off as the PC.
    #[tokio::test]
    async fn behind_a_proxy_loopback_is_the_pc_only_as_localhost() {
        let h = harness(|| false);
        for host in ["127.0.0.1:8787", "[::1]:8787", "127.0.0.1"] {
            let mut req = json_post("/api/setup", r#"{"pin":"1234"}"#);
            req.headers_mut()
                .insert(header::HOST, HeaderValue::from_static(host));
            let (status, _, body) = h.send(LOCAL, req).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{host}: {body}");
            assert!(body.contains("http://localhost:8787/"), "{body}");

            let mut req = Request::get("/api/session").body(Body::empty()).unwrap();
            req.headers_mut()
                .insert(header::HOST, HeaderValue::from_static(host));
            let (_, _, body) = h.send(LOCAL, req).await;
            let s: Session = serde_json::from_str(&body).unwrap();
            assert!(!s.setup_allowed && s.lan_url.is_none(), "{host}");
        }
        assert!(h.state.auth.needs_setup());

        // Wrong PINs through such a proxy count toward the wait.
        h.log_in().await;
        for _ in 0..10 {
            let mut req = json_post("/api/login", r#"{"pin":"0000"}"#);
            req.headers_mut()
                .insert(header::HOST, HeaderValue::from_static("127.0.0.1:8787"));
            h.send(LOCAL, req).await;
        }
        let mut req = json_post("/api/login", r#"{"pin":"1234"}"#);
        req.headers_mut()
            .insert(header::HOST, HeaderValue::from_static("127.0.0.1:8787"));
        let (status, _, body) = h.send(LOCAL, req).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");

        // The PC's own browser, as localhost in any case, still gets in.
        let mut req = json_post("/api/login", r#"{"pin":"1234"}"#);
        req.headers_mut()
            .insert(header::HOST, HeaderValue::from_static("LocalHost:8787"));
        let (status, _, body) = h.send(LOCAL, req).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }

    /// With --proxied-as, a proxy that reaches the server by the PC's LAN
    /// address looks just like the PC's own browser there, so neither
    /// counts as the PC.
    #[tokio::test]
    async fn behind_a_proxy_the_lan_address_is_not_the_pc() {
        let h = harness(|| false);
        let (_, _, body) = h
            .send(
                PC,
                Request::get("/api/session").body(Body::empty()).unwrap(),
            )
            .await;
        let s: Session = serde_json::from_str(&body).unwrap();
        assert!(!s.setup_allowed && s.lan_url.is_none());

        let (status, _, body) = h
            .send(PC, json_post("/api/setup", r#"{"pin":"1234"}"#))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(h.state.auth.needs_setup());
    }

    #[tokio::test]
    async fn without_proxied_as_loopback_by_address_is_the_pc() {
        let h = harness_proxied_as(|| false, None);
        let mut req = json_post("/api/setup", r#"{"pin":"1234"}"#);
        req.headers_mut()
            .insert(header::HOST, HeaderValue::from_static("127.0.0.1:8787"));
        let (status, _, body) = h.send(LOCAL, req).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }

    #[tokio::test]
    async fn the_proxied_name_in_the_request_line_is_not_the_pc() {
        let h = harness(|| false);
        // An absolute-form request line and no Host: the host check takes the
        // name from the request line, and so must the local check.
        let req = json_post(
            "http://modremote.example.home/api/setup",
            r#"{"pin":"1234"}"#,
        );
        let (status, _, body) = h.send(LOCAL, req).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(h.state.auth.needs_setup());
    }

    #[tokio::test]
    async fn proxied_requests_are_not_the_pcs() {
        let h = harness(|| false);
        // Over loopback, but passed on by a proxy: no PIN setup.
        let (status, _, _) = h
            .send(LOCAL, proxied(json_post("/api/setup", r#"{"pin":"1234"}"#)))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(h.state.auth.needs_setup());
        let req = proxied(Request::get("/api/session").body(Body::empty()).unwrap());
        let (status, _, body) = h.send(LOCAL, req).await;
        assert_eq!(status, StatusCode::OK);
        let s: Session = serde_json::from_str(&body).unwrap();
        assert!(!s.setup_allowed && s.lan_url.is_none());
        // A phone through the proxy opened the page without the server's
        // port, so it is told the PC's own address by the server.
        assert_eq!(s.local_url.as_deref(), Some("http://localhost:8787/"));

        // And wrong PINs through it count toward the lockout.
        h.log_in().await;
        for _ in 0..5 {
            let (status, _, _) = h
                .send(LOCAL, proxied(json_post("/api/login", r#"{"pin":"0000"}"#)))
                .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let (status, _, _) = h
            .send(LOCAL, proxied(json_post("/api/login", r#"{"pin":"1234"}"#)))
            .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        // The PC itself, not through the proxy, still gets in.
        let (status, _, _) = h
            .send(LOCAL, json_post("/api/login", r#"{"pin":"1234"}"#))
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn a_forwarded_header_is_not_the_pc() {
        let h = harness(|| false);
        for (name, value) in [
            ("forwarded", "for=192.168.1.50;proto=https"),
            ("x-forwarded-proto", "https"),
            ("x-forwarded-host", "modremote.example.home"),
            ("x-real-ip", "192.168.1.50"),
        ] {
            let mut req = json_post("/api/setup", r#"{"pin":"1234"}"#);
            req.headers_mut()
                .insert(name, HeaderValue::from_static(value));
            let (status, _, body) = h.send(LOCAL, req).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{name}: {body}");
        }
        assert!(h.state.auth.needs_setup());
    }

    #[test]
    fn proxied_as_must_be_a_bare_name() {
        for ok in ["modremote.example.home", "Modremote.Example.Home", "pc"] {
            assert_eq!(parse_proxied_as(ok).as_deref(), Ok(ok));
        }
        assert_eq!(
            parse_proxied_as("modremote.example.home.").as_deref(),
            Ok("modremote.example.home")
        );
        for bad in [
            "",
            ".",
            "localhost.",
            "https://modremote.example.home",
            "modremote.example.home:443",
            "modremote.example.home/",
            "user@modremote.example.home",
            "localhost",
            "LocalHost",
            "192.168.1.2",
            "[::1]",
        ] {
            assert!(parse_proxied_as(bad).is_err(), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn backs_up_saves_on_request() {
        let h = harness(|| false);
        let backup = || {
            Request::post("/api/saves/backup")
                .body(Body::empty())
                .unwrap()
        };
        let (status, _, _) = h.send(PHONE, backup()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let c = h.log_in().await;
        let (status, _, body) = h.send(PHONE, with(&c, backup())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let r: SavesBackupResult = serde_json::from_str(&body).unwrap();
        let dir = std::path::PathBuf::from(r.backup.unwrap());
        assert!(dir.join("steam-userdata-111/remote/3ad85aea-1").is_file());
        assert!(r.skipped.is_empty());
        // The page shows where the backups go.
        assert_eq!(
            eml_status(&h, &c).await.save_backups_dir,
            h.state.save_backups_dir.display().to_string()
        );

        let running = harness(|| true);
        let c = running.log_in().await;
        let (status, _, body) = running.send(PHONE, with(&c, backup())).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(body.contains("writing its saves"), "{body}");

        // The saves can be found without the game's folder.
        let mut no_game = harness(|| false);
        Arc::get_mut(&mut no_game.state).unwrap().game = None;
        let c = no_game.log_in().await;
        let (status, _, body) = no_game.send(PHONE, with(&c, backup())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    #[tokio::test]
    async fn warns_if_the_game_starts_during_a_saves_backup() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Not running for the check before the copy, running after it.
        static CHECKS: AtomicUsize = AtomicUsize::new(0);
        let h = harness(|| CHECKS.fetch_add(1, Ordering::SeqCst) > 0);
        let c = h.log_in().await;
        let (status, _, body) = h
            .send(
                PHONE,
                with(
                    &c,
                    Request::post("/api/saves/backup")
                        .body(Body::empty())
                        .unwrap(),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let e: ApiError = serde_json::from_str(&body).unwrap();
        assert!(e.error.contains("started while"), "{body}");
        let dirs: Vec<_> = std::fs::read_dir(&h.state.save_backups_dir)
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(dirs.len(), 1);
        assert!(
            e.error.contains(&*dirs[0].path().display().to_string()),
            "{body}"
        );

        // The backup stays marked once the message is gone.
        let (status, _, body) = h.send(PHONE, with(&c, get("/api/backups"))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let list: Vec<BackupEntry> = serde_json::from_str(&body).unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].game_started);
    }

    fn get(uri: &str) -> Request<Body> {
        Request::get(uri).body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn lists_and_downloads_backups() {
        // Browsing works while the game runs, unlike backing up.
        let h = harness(|| true);
        let cookie = h.log_in().await;
        let (status, _, body) = h.send(PHONE, with(&cookie, get("/api/backups"))).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "[]"));

        let dir = saves::back_up(&h.state.saves, &h.state.save_backups_dir, &|| false)
            .unwrap()
            .unwrap()
            .dir;
        let name = dir.file_name().unwrap().to_str().unwrap();
        let (status, _, body) = h.send(PHONE, with(&cookie, get("/api/backups"))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let list: Vec<BackupEntry> = serde_json::from_str(&body).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, name);

        let (status, headers, body) = h
            .send(
                PHONE,
                with(
                    &cookie,
                    get(&format!(
                        "/api/backups/file?path={name}%2Fsaved-games%2F3ad85aea"
                    )),
                ),
            )
            .await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "world"));
        assert_eq!(headers[header::CONTENT_LENGTH], "5");
        assert_eq!(headers[header::CONTENT_TYPE], "application/octet-stream");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(
            headers[header::CONTENT_DISPOSITION],
            "attachment; filename=\"3ad85aea\"; filename*=UTF-8''3ad85aea"
        );

        let (status, headers, body) = h
            .send(
                PHONE,
                with(&cookie, get(&format!("/api/backups/zip?path={name}"))),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "application/zip");
        assert!(
            headers[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .contains(&format!("filename=\"{name}.zip\""))
        );
        assert!(body.starts_with("PK"));
    }

    #[tokio::test]
    async fn backups_need_a_login_and_stay_in_their_folder() {
        let h = harness(|| false);
        let cookie = h.log_in().await;
        saves::back_up(&h.state.saves, &h.state.save_backups_dir, &|| false).unwrap();
        for uri in [
            "/api/backups",
            "/api/backups/file?path=x",
            "/api/backups/zip?path=x",
        ] {
            let (status, _, _) = h.send(PHONE, get(uri)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
        }
        for uri in [
            "/api/backups?path=..",
            "/api/backups/file?path=..%2Fconfig.json",
            "/api/backups/zip?path=..",
            "/api/backups/zip",
        ] {
            let (status, _, body) = h.send(PHONE, with(&cookie, get(uri))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
        }
    }

    #[test]
    fn attachments_name_any_file() {
        assert_eq!(
            attachment("a \"b\"\r\n\u{e9}.txt"),
            "attachment; filename=\"a _b____.txt\"; filename*=UTF-8''a%20%22b%22%0D%0A%C3%A9.txt"
        );
    }

    #[tokio::test]
    async fn greeneye_mods() {
        let h = harness(|| false);
        let cookie = h.log_in().await;
        let zip = || {
            let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
            let files: [(&str, Vec<u8>); 4] = [
                ("dbgcore.dll", crate::greeneye::tests::fake_loader("1.2.5")),
                (
                    "greeneye/photos/mod.json",
                    br#"{"id":"photos","name":"Photos","dll":"photos.dll"}"#.to_vec(),
                ),
                ("greeneye/photos/photos.dll", b"MZ".to_vec()),
                ("greeneye/markers/world.pak", b"pictures".to_vec()),
            ];
            for (name, body) in files {
                w.start_file(name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                w.write_all(&body).unwrap();
            }
            w.finish().unwrap().into_inner()
        };
        let (status, _, body) = h
            .send(PHONE, with(&cookie, upload_req("/api/upload", zip())))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let r: InstallResult = serde_json::from_str(&body).unwrap();
        assert_eq!(r.greeneye_loader.as_deref(), Some("1.2.5"));
        assert!(r.saves_backup.is_some());

        let get = |uri: &str| Request::get(uri).body(Body::empty()).unwrap();
        let (_, _, body) = h.send(PHONE, with(&cookie, get("/api/status"))).await;
        let s: Status = serde_json::from_str(&body).unwrap();
        assert_eq!(
            s.greeneye_loader,
            modremote_core::GreeneyeLoader::Installed {
                version: "1.2.5".into(),
                file: crate::greeneye::install_name(cfg!(windows)).into(),
            }
        );
        // It isn't taken for EML.
        assert_eq!(s.eml, modremote_core::Eml::Missing);

        let (status, _, _) = h
            .send(PHONE, with(&cookie, upload_req("/api/upload", zip())))
            .await;
        assert_eq!(status, StatusCode::CONFLICT);

        let post = |uri: &str| Request::post(uri).body(Body::empty()).unwrap();
        for (action, enabled) in [("disable", false), ("enable", true)] {
            let uri = format!("/api/greeneye-mods/photos/{action}");
            let (status, _, body) = h.send(PHONE, with(&cookie, post(&uri))).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
            let (_, _, body) = h.send(PHONE, with(&cookie, get("/api/mods"))).await;
            let mods: Vec<ModInfo> = serde_json::from_str(&body).unwrap();
            assert_eq!(mods.len(), 1);
            assert_eq!(
                (mods[0].kind, mods[0].enabled),
                (ModKind::Greeneye, enabled)
            );
        }

        std::fs::write(h.game.root.join("greeneye/photos/photos.ini"), "x").unwrap();
        let extras = "/api/greeneye-mods/photos/extra-files";
        let (status, _, _) = h.send(PHONE, get(extras)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (_, _, body) = h.send(PHONE, with(&cookie, get(extras))).await;
        let extra: ExtraFiles = serde_json::from_str(&body).unwrap();
        assert_eq!(extra.files, ["greeneye/photos/photos.ini"]);

        let delete = || {
            Request::delete("/api/greeneye-mods/photos")
                .body(Body::empty())
                .unwrap()
        };
        let (status, _, _) = h.send(PHONE, with(&cookie, delete())).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(!h.game.root.join("greeneye/photos").exists());
        let (status, _, _) = h.send(PHONE, with(&cookie, delete())).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
