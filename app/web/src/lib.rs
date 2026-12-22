//! The page: set a PIN or log in, then list, toggle, delete and upload mods,
//! and make and look at save backups.

mod api;
mod backups;

use leptos::prelude::*;
use leptos::task::spawn_local;
use modremote_core::{
    AsiLoader, Eml, GreeneyeLoader, MAX_PIN_LEN, MIN_PIN_LEN, ModInfo, ModKind, PinRequest,
    Session, Status, valid_pin,
};
use wasm_bindgen::prelude::*;

use crate::api::Failure;
use crate::backups::{Backups, Place};

/// A change to the mods, which resolves to a note on what it did.
type Action = std::pin::Pin<Box<dyn Future<Output = Result<Option<String>, Failure>>>>;

/// What every part of the page shares.
#[derive(Clone, Copy)]
struct Ctx {
    session: RwSignal<Option<Session>>,
    /// The last error, shown until dismissed or the next action.
    error: RwSignal<Option<String>>,
    /// A short note on what the last action did.
    notice: RwSignal<Option<String>>,
}

impl Ctx {
    /// Fetches the session again, which shows the login when it ended.
    fn reload_session(self) {
        self.fetch_session(false);
    }

    /// Without a session the page has nothing to show, so while there is
    /// none (e.g. the server is restarting), this tries again every few
    /// seconds, and clears its own error once it gets one.
    fn fetch_session(self, retrying: bool) {
        spawn_local(self.load_session(retrying));
    }

    /// [`Ctx::fetch_session`], finishing once the session is loaded or the
    /// request failed.
    async fn load_session(self, retrying: bool) {
        match api::get_json::<Session>("/api/session").await {
            Ok(s) => {
                if retrying {
                    self.error.set(None);
                }
                // An unchanged session would redraw the whole page.
                if self.session.get_untracked().as_ref() != Some(&s) {
                    self.session.set(Some(s));
                }
            }
            Err(f) => {
                self.error.set(Some(f.message));
                if self.session.get_untracked().is_none() {
                    set_timeout(
                        move || self.fetch_session(true),
                        std::time::Duration::from_secs(3),
                    );
                }
            }
        }
    }

    /// Shows `f`. A 401 means the session ended (the PIN was reset, or this
    /// device was logged out elsewhere), so it says so and shows the login.
    fn report(self, f: Failure) {
        if f.status == 401 {
            self.logged_out(
                "You were logged out, so any change you just made wasn't applied. Log in again.",
            );
        } else {
            self.error.set(Some(f.message));
        }
    }

    /// Says the session ended with `message`, and shows the login. The
    /// mods are hidden right away, even if the server can't be reached.
    fn logged_out(self, message: &str) {
        self.error.set(Some(message.into()));
        self.session.set(None);
        self.reload_session();
    }
}

#[component]
fn App() -> impl IntoView {
    let ctx = Ctx {
        session: RwSignal::new(None),
        error: RwSignal::new(None),
        notice: RwSignal::new(None),
    };
    provide_context(ctx);
    ctx.reload_session();

    let body = move || match ctx.session.get() {
        None => view! { <p class="muted">"Loading…"</p> }.into_any(),
        Some(s) if s.logged_in => view! { <Manager /> }.into_any(),
        Some(s) if s.needs_setup && s.setup_allowed => {
            view! { <Setup lan_url=s.lan_url /> }.into_any()
        }
        Some(s) if s.needs_setup => view! { <NeedsSetup local_url=s.local_url /> }.into_any(),
        Some(_) => view! { <Login /> }.into_any(),
    };

    view! {
        <header>
            <h1>"Mod Remote" <span class="game">"Enshrouded"</span></h1>
            <Show when=move || ctx.session.get().is_some_and(|s| s.logged_in)>
                <button class="link" on:click=move |_| {
                    // Hides the mods first, which stops their polling, so a
                    // poll can't take the logout for an ended session.
                    ctx.session.set(None);
                    ctx.error.set(None);
                    ctx.notice.set(None);
                    spawn_local(async move {
                        if let Err(f) = api::post_empty("/api/logout").await {
                            ctx.error.set(Some(f.message));
                        }
                        ctx.reload_session();
                    });
                }>"Log out"</button>
            </Show>
        </header>
        <main>
            {move || ctx.error.get().map(|e| view! {
                <div class="banner error" role="alert">
                    <span>{e}</span>
                    <button class="link" on:click=move |_| ctx.error.set(None)>"Dismiss"</button>
                </div>
            })}
            {move || ctx.notice.get().map(|n| view! {
                <div class="banner notice" role="status">
                    <span>{n}</span>
                    <button class="link" on:click=move |_| ctx.notice.set(None)>"OK"</button>
                </div>
            })}
            {body}
        </main>
    }
}

/// Choosing the PIN, on the PC itself.
#[component]
fn Setup(lan_url: Option<String>) -> impl IntoView {
    let ctx = expect_context::<Ctx>();
    let pin = RwSignal::new(String::new());
    let again = RwSignal::new(String::new());
    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let (p, a) = (pin.get(), again.get());
        if !valid_pin(&p) {
            ctx.error.set(Some(format!(
                "The PIN must be {MIN_PIN_LEN} to {MAX_PIN_LEN} digits."
            )));
            return;
        }
        if p != a {
            ctx.error.set(Some("The two PINs differ.".into()));
            return;
        }
        ctx.error.set(None);
        spawn_local(async move {
            match api::post_json("/api/setup", &PinRequest { pin: p }).await {
                Ok(_) => ctx.reload_session(),
                // A PIN was set meanwhile (e.g. in another tab): move on to
                // the login.
                Err(f) if f.status == 409 => {
                    ctx.error.set(Some(f.message));
                    ctx.reload_session();
                }
                Err(f) => ctx.report(f),
            }
        });
    };
    view! {
        <form class="card" on:submit=submit>
            <h2>"Choose a PIN"</h2>
            <p>"Your phone will ask for it once. Use digits only, " {MIN_PIN_LEN} " to " {MAX_PIN_LEN} " of them."</p>
            <PinInput value=pin label="PIN" autocomplete="new-password" />
            <PinInput value=again label="PIN again" autocomplete="new-password" />
            <button type="submit" class="primary">"Set PIN"</button>
            {lan_url.map(|url| view! {
                <p class="muted">"Then, on your phone (on the same Wi-Fi), open " <code>{url}</code></p>
            })}
        </form>
    }
}

/// On another device before a PIN is set. It checks again every few
/// seconds, and moves on to the login once the PIN is set on the PC. A
/// tick is skipped while the last check is still under way, so a server
/// that hangs doesn't pile up requests.
#[component]
fn NeedsSetup(local_url: Option<String>) -> impl IntoView {
    // From an older server without it, guess from the page's own port.
    let local_url = local_url.unwrap_or_else(self::local_url);
    let ctx = expect_context::<Ctx>();
    let checking = StoredValue::new(false);
    let poll = set_interval_with_handle(
        move || {
            if checking.try_get_value() != Some(false) {
                return;
            }
            checking.set_value(true);
            spawn_local(async move {
                ctx.load_session(true).await;
                checking.try_set_value(false);
            });
        },
        std::time::Duration::from_secs(3),
    )
    .ok();
    on_cleanup(move || {
        if let Some(p) = poll {
            p.clear();
        }
    });
    view! {
        <section class="card">
            <h2>"Set a PIN first"</h2>
            <p>
                "No PIN is set yet. On the gaming PC, open "
                <code>{local_url}</code>
                " to choose one. This page moves on to the login once it's set."
            </p>
        </section>
    }
}

#[component]
fn Login() -> impl IntoView {
    let ctx = expect_context::<Ctx>();
    let pin = RwSignal::new(String::new());
    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let p = pin.get();
        ctx.error.set(None);
        spawn_local(async move {
            match api::post_json("/api/login", &PinRequest { pin: p }).await {
                Ok(_) => ctx.reload_session(),
                Err(f) => {
                    pin.set(String::new());
                    ctx.error.set(Some(f.message));
                    // The PIN was reset meanwhile, so a new one must be
                    // set on the PC first: show that.
                    if f.status == 409 {
                        ctx.reload_session();
                    }
                }
            }
        });
    };
    view! {
        <form class="card" on:submit=submit>
            <h2>"Log in"</h2>
            <PinInput value=pin label="PIN" autocomplete="current-password" />
            <button type="submit" class="primary">"Log in"</button>
        </form>
    }
}

#[component]
fn PinInput(
    value: RwSignal<String>,
    label: &'static str,
    autocomplete: &'static str,
) -> impl IntoView {
    view! {
        <label class="field">
            <span>{label}</span>
            <input
                type="password"
                inputmode="numeric"
                pattern="[0-9]*"
                autocomplete=autocomplete
                required
                prop:value=move || value.get()
                on:input=move |ev| value.set(event_target_value(&ev))
            />
        </label>
    }
}

/// The mods and the save backups, once logged in.
#[component]
fn Manager() -> impl IntoView {
    let ctx = expect_context::<Ctx>();
    let status = RwSignal::new(None::<Status>);
    let mods = RwSignal::new(None::<Vec<ModInfo>>);
    // Why the last poll failed, if it did, so the status may be out of date.
    let stale = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    // Counts the changes made from this page.
    let changes = RwSignal::new(0u32);

    let place = RwSignal::new(Place::current());
    let on_hash = window_event_listener(leptos::ev::hashchange, move |_| {
        place.set(Place::current());
    });
    on_cleanup(move || on_hash.remove());
    let on_mods = move || place.with(|p| *p == Place::Mods);
    let backups_path = Memo::new(move |_| match place.get() {
        Place::Backups(path) => path,
        Place::Mods => Vec::new(),
    });

    // The number of the latest fetch. An older one that finishes later
    // doesn't overwrite what a newer one found.
    let latest = StoredValue::new(0u64);
    // Fetches the game's state and the mods. Without the game's folder
    // there are no mods to list; the status bar says why.
    let fetch = move || async move {
        // Once the Manager is gone, e.g. after a logout during a change,
        // there is nothing to fetch for, and `get_value` would panic.
        let Some(n) = latest.try_get_value() else {
            return Ok(());
        };
        let n = n + 1;
        latest.set_value(n);
        // Also false once the Manager is gone, e.g. after a logout.
        let current = move || latest.try_get_value() == Some(n);
        let s = api::get_json::<Status>("/api/status").await?;
        if !current() {
            return Ok(());
        }
        let no_game = s.game_dir.is_none();
        status.set(Some(s));
        if !no_game {
            let m = api::get_json::<Vec<ModInfo>>("/api/mods").await?;
            // Unchanged, the cards aren't drawn again.
            if current() && mods.with_untracked(|old| old.as_ref() != Some(&m)) {
                mods.set(Some(m));
            }
        }
        Ok::<(), Failure>(())
    };
    // False once the Manager is gone, e.g. after a logout. A request that
    // was under way then is no news to the user.
    let mounted = move || latest.try_get_value().is_some();
    // Shows why a fetch failed. A 401 here doesn't mean a change was lost.
    let fetch_failed = move |f: Failure| {
        if !mounted() {
            return;
        }
        if f.status == 401 {
            ctx.logged_out("You were logged out. Log in again.");
        } else {
            ctx.error.set(Some(f.message));
        }
    };
    spawn_local(async move {
        if let Err(f) = fetch().await {
            fetch_failed(f);
        }
    });
    // The game may start or stop, and the mods may be changed from another
    // device or on the PC, at any time. A tick is skipped while the last
    // poll or a change is still under way.
    let polling = StoredValue::new(false);
    let poll = set_interval_with_handle(
        move || {
            if polling.get_value() || busy.get_untracked() {
                return;
            }
            polling.set_value(true);
            spawn_local(async move {
                let result = fetch().await;
                polling.try_set_value(false);
                match result {
                    Ok(()) => stale.set(None),
                    Err(f) if f.status == 401 => fetch_failed(f),
                    Err(f) => stale.set(Some(stale_reason(f))),
                }
            })
        },
        std::time::Duration::from_secs(5),
    )
    .ok();
    on_cleanup(move || {
        if let Some(p) = poll {
            p.clear();
        }
    });

    let running = move || status.get().is_some_and(|s| s.game_running);
    // Then ASI mods don't load. Unknown is said in the status bar.
    let no_asi_loader = move || {
        status
            .get()
            .is_some_and(|s| matches!(s.asi_loader, AsiLoader::Missing | AsiLoader::Taken))
    };
    let no_greeneye_loader = move || {
        status.get().is_some_and(|s| {
            matches!(
                s.greeneye_loader,
                GreeneyeLoader::Missing | GreeneyeLoader::Taken { .. }
            )
        })
    };
    let no_game = move || status.get().is_some_and(|s| s.game_dir.is_none());
    // Until the first status arrives, it isn't known whether the game runs.
    let locked = move || busy.get() || status.get().is_none() || running() || no_game();
    // The saves are found without the game's folder, so backing them up
    // doesn't need one.
    let saves_locked = move || busy.get() || status.get().is_none() || running();
    // Where the server puts save backups. The button is locked until the
    // status, and with it this, is known.
    let backups_dir = move || status.get().map(|s| s.save_backups_dir).unwrap_or_default();

    // Runs a change, then shows the mods as they are now.
    let change = move |fut: Action| {
        busy.set(true);
        ctx.error.set(None);
        ctx.notice.set(None);
        spawn_local(async move {
            let result = fut.await;
            // The note goes with the list it describes.
            let loaded = fetch().await;
            if loaded.is_ok() {
                stale.set(None);
            }
            // Draws the cards again, so a switch that was flipped shows the
            // mod's state even when the fetch failed.
            mods.update(|_| {});
            // Even a failed one may have left a backup.
            changes.update(|n| *n += 1);
            busy.set(false);
            match result {
                // The change's own error says more than the fetch's, which
                // most likely failed the same way, so only it is shown.
                Err(f) if f.status != 401 || mounted() => ctx.report(f),
                Err(_) => {}
                Ok(notice) => {
                    if mounted() {
                        ctx.notice.set(notice);
                    }
                    if let Err(f) = loaded {
                        fetch_failed(f);
                    }
                }
            }
        });
    };

    let file_input = NodeRef::<leptos::html::Input>::new();
    let on_file = move |_| {
        let Some(input) = file_input.get() else {
            return;
        };
        let Some(file) = input.files().and_then(|files| files.get(0)) else {
            return;
        };
        input.set_value("");
        change(Box::pin(api::upload(file)));
    };

    view! {
        <nav class="tabs">
            <a href="#/" aria-current=move || on_mods().then_some("page")>"Mods"</a>
            <a href="#/backups" aria-current=move || (!on_mods()).then_some("page")>"Backups"</a>
        </nav>

        <Show
            when=on_mods
            fallback=move || view! {
                <Backups
                    path=backups_path
                    stale=stale
                    running=Signal::derive(running)
                    locked=Signal::derive(saves_locked)
                    busy=busy
                    dir=Signal::derive(backups_dir)
                    changes=changes
                    change=change
                />
            }
        >
            {move || {
                status
                    .get()
                    .map(|s| {
                        view! {
                            <StatusBar
                                status=s
                                stale=stale.get()
                                locked=Signal::derive(locked)
                                change=change
                            />
                        }
                    })
            }}

            <Show when=move || !no_game()>
                <section class="upload">
                    <input
                        type="file"
                        id="zip"
                        accept=".zip,application/zip"
                        node_ref=file_input
                        on:change=on_file
                        prop:disabled=locked
                    />
                    <label for="zip" class="button primary" class:disabled=locked>
                        {move || if busy.get() { "Working…" } else { "Upload a mod zip" }}
                    </label>
                    <p class="muted">"An EML, ASI or Greeneye mod's zip, e.g. as downloaded from Nexus Mods."</p>
                </section>
            </Show>

            <Show when=move || !no_game()>
                {move || match mods.get() {
                    None => view! { <p class="muted">"Loading…"</p> }.into_any(),
                    Some(list) if list.is_empty() => view! {
                        <p class="muted empty">"No mods installed yet."</p>
                    }
                    .into_any(),
                    Some(list) => view! {
                        <ul class="mods">
                            {list
                                .into_iter()
                                .map(|m| view! {
                                    <ModCard
                                        m=m
                                        locked=Signal::derive(locked)
                                        no_asi_loader=Signal::derive(no_asi_loader)
                                        no_greeneye_loader=Signal::derive(no_greeneye_loader)
                                        change=change
                                    />
                                })
                                .collect_view()}
                        </ul>
                    }
                    .into_any(),
                }}
            </Show>
        </Show>
    }
}

#[component]
fn ModCard(
    m: ModInfo,
    locked: Signal<bool>,
    /// Whether the Ultimate ASI Loader is missing, so an ASI mod won't load.
    no_asi_loader: Signal<bool>,
    /// The same for the Greeneye Loader and Greeneye mods.
    no_greeneye_loader: Signal<bool>,
    change: impl Fn(Action) + Copy + 'static,
) -> impl IntoView {
    let folder = m.folder.clone();
    let enabled = m.enabled;
    let kind = m.kind;
    let base = match kind {
        ModKind::Eml => "/api/mods",
        ModKind::Asi => "/api/asi-mods",
        ModKind::Greeneye => "/api/greeneye-mods",
    };
    let toggle = {
        let folder = folder.clone();
        move |_| {
            let folder = folder.clone();
            change(Box::pin(async move {
                let action = if enabled { "disable" } else { "enable" };
                api::post_empty(&format!("{base}/{}/{action}", api::encode(&folder))).await?;
                Ok(None)
            }));
        }
    };
    let name = m.name.clone();
    let switch_label = format!("Enable {name}");
    let remove = move |_| {
        let what = match kind {
            // This one asks once it knows what else is in the mod's folder.
            ModKind::Greeneye => {
                change(Box::pin(api::delete_greeneye(folder.clone(), name.clone())));
                return;
            }
            ModKind::Asi => "Its files are",
            ModKind::Eml => "Its folder is",
        };
        if !api::confirm(&format!("Delete {name}? {what} removed for good.")) {
            return;
        }
        let folder = folder.clone();
        let name = name.clone();
        change(Box::pin(async move {
            api::delete(&format!("{base}/{}", api::encode(&folder))).await?;
            Ok(Some(format!("Deleted {name}.")))
        }));
    };
    let byline = [
        match kind {
            ModKind::Eml => None,
            ModKind::Asi => Some("ASI mod".to_owned()),
            ModKind::Greeneye => Some("Greeneye mod".to_owned()),
        },
        m.version.as_ref().map(|v| format!("v{v}")),
        (!m.authors.is_empty()).then(|| format!("by {}", m.authors.join(", "))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");

    view! {
        <li class="card mod" class:off=!enabled>
            <div class="mod-head">
                <div class="mod-title">
                    <h3>{m.name.clone()}</h3>
                    <p class="muted">{byline}</p>
                </div>
                <label class="switch" title=if enabled { "Turn off" } else { "Turn on" }>
                    <input
                        type="checkbox"
                        aria-label=switch_label
                        prop:checked=enabled
                        prop:disabled=move || locked.get()
                        on:change=toggle
                    />
                    <span class="slider"></span>
                </label>
            </div>
            {m.description.clone().map(|d| view! { <p>{d}</p> })}
            {m.problem.clone().map(|p| view! { <p class="warning">"⚠ " {p}</p> })}
            {move || {
                let missing = match kind {
                    ModKind::Asi if no_asi_loader.get() => {
                        "⚠ The Ultimate ASI Loader isn't installed, so this mod won't load."
                    }
                    ModKind::Greeneye if no_greeneye_loader.get() => {
                        "⚠ The Greeneye Loader isn't installed, so this mod won't load. Upload the mod's zip again: it comes with the loader."
                    }
                    _ => return None,
                };
                Some(view! { <p class="warning">{missing}</p> })
            }}
            <div class="mod-foot">
                <code class="muted">{m.folder.clone()}</code>
                <button class="link danger" on:click=remove prop:disabled=move || locked.get()>"Delete"</button>
            </div>
        </li>
    }
}

#[component]
fn StatusBar(
    status: Status,
    stale: Option<String>,
    locked: Signal<bool>,
    change: impl Fn(Action) + Copy + 'static,
) -> impl IntoView {
    let game = match &status.game_dir {
        None => view! {
            <li class="bad">"Enshrouded's folder wasn't found. Start the server with --game-dir."</li>
        }
        .into_any(),
        Some(_) if status.game_running => view! {
            <li class="bad">"Enshrouded is running. Quit it to change mods: it reads them only when it starts."</li>
        }
        .into_any(),
        Some(_) => view! { <li class="good">"Enshrouded isn't running, so mods can be changed."</li> }.into_any(),
    };
    let version = status.eml_version.clone();
    let install = move |replace: bool| {
        let version = version.clone();
        move |_| {
            let question = if replace {
                format!(
                    "Replace the game's dbghelp.dll with EML v{version}, downloaded from GitHub? If the old file is a newer EML, this is a downgrade. The old file is kept in mods-backup."
                )
            } else {
                format!("Download EML v{version} from GitHub and install it?")
            };
            if api::confirm(&question) {
                change(Box::pin(api::install_eml(replace)));
            }
        }
    };
    let v = &status.eml_version;
    let eml = status.game_dir.is_some().then(|| match status.eml {
        Eml::Current => view! {
            <li class="good">{format!("EML v{v}, the mod loader, is installed.")}</li>
        }
        .into_any(),
        Eml::Dinput8 => view! {
            <li class="good">"EML, the mod loader, is installed as dinput8.dll."</li>
        }
        .into_any(),
        Eml::Missing => view! {
            <li class="bad eml">
                "EML (the Enshrouded Mod Loader) isn't installed, so EML mods won't load."
                <button class="primary" on:click=install(false) prop:disabled=move || locked.get()>
                    {format!("Install EML v{v}")}
                </button>
            </li>
        }
        .into_any(),
        Eml::Other => view! {
            <li class="hint eml">
                {format!(
                    "The game's folder has a dbghelp.dll that isn't EML v{v}. It may be another EML version, or another tool's DLL."
                )}
                <button on:click=install(true) prop:disabled=move || locked.get()>
                    {format!("Replace with EML v{v}")}
                </button>
            </li>
        }
        .into_any(),
        Eml::Unknown => view! {
            <li class="bad">
                "Couldn't tell whether EML, the mod loader, is installed: the game's dbghelp.dll couldn't be read. The PC's server.log says why."
            </li>
        }
        .into_any(),
    });
    let loader_version = status.asi_loader_version.clone();
    let install_loader = move |_| {
        let question = format!(
            "Download the Ultimate ASI Loader v{loader_version} from GitHub and install it as dinput8.dll?"
        );
        if api::confirm(&question) {
            change(Box::pin(api::install_asi_loader()));
        }
    };
    let asi_loader = status.game_dir.is_some().then(|| match status.asi_loader {
        AsiLoader::Installed => view! {
            <li class="good">"The Ultimate ASI Loader, which loads ASI mods, is installed."</li>
        }
        .into_any(),
        AsiLoader::Missing => view! {
            <li class="hint eml">
                "The Ultimate ASI Loader isn't installed. Only ASI mods (.asi files) need it."
                <button on:click=install_loader prop:disabled=move || locked.get()>
                    {format!("Install the ASI loader v{}", status.asi_loader_version)}
                </button>
            </li>
        }
        .into_any(),
        AsiLoader::Taken => view! {
            <li class="hint">
                "The game's dinput8.dll belongs to another tool, such as EML, Kiln or the Greeneye Loader, so the Ultimate ASI Loader can't be installed, and ASI mods (.asi files) won't load."
            </li>
        }
        .into_any(),
        AsiLoader::Unknown => view! {
            <li class="bad">
                "Couldn't tell whether the Ultimate ASI Loader is installed: the game's dinput8.dll couldn't be read. The PC's server.log says why."
            </li>
        }
        .into_any(),
    });
    let greeneye_loader = status.game_dir.is_some().then(|| match &status.greeneye_loader {
        GreeneyeLoader::Installed { version, file } => {
            let version = if version.is_empty() {
                String::new()
            } else {
                format!(" v{version}")
            };
            view! {
                <li class="good">
                    {format!("The Greeneye Loader{version}, which loads Greeneye mods, is installed as {file}.")}
                </li>
            }
            .into_any()
        }
        GreeneyeLoader::Missing => view! {
            <li class="hint">
                "The Greeneye Loader isn't installed. Only Greeneye mods need it, and uploading one installs it."
            </li>
        }
        .into_any(),
        GreeneyeLoader::Taken { file } => view! {
            <li class="hint">
                {format!(
                    "The game's {file} belongs to another tool, so the Greeneye Loader can't be installed, and Greeneye mods won't load."
                )}
            </li>
        }
        .into_any(),
        GreeneyeLoader::Unknown => view! {
            <li class="bad">
                "Couldn't tell whether the Greeneye Loader is installed: a DLL in the game's folder couldn't be read. The PC's server.log says why."
            </li>
        }
        .into_any(),
    });
    // Under Proton, Wine loads its own DLLs of these names unless told not
    // to.
    let proton = (status.game_dir.is_some() && !status.windows).then(|| {
        let mut dlls = vec![if status.eml == Eml::Dinput8 {
            "dinput8"
        } else {
            "dbghelp"
        }];
        if status.asi_loader == AsiLoader::Installed
            || matches!(status.greeneye_loader, GreeneyeLoader::Installed { .. })
        {
            dlls.push("dinput8");
        }
        dlls.dedup();
        let dlls = dlls.join(",");
        view! {
            <li class="hint">
                "Under Proton, mods also need this launch option for Enshrouded in Steam:"
                <code>{format!("WINEDLLOVERRIDES=\"{dlls}=native,builtin\" %command%")}</code>
            </li>
        }
    });
    let stale = stale.map(|reason| view! { <li class="bad">{reason}</li> });
    view! {
        <ul class="status">
            {stale}
            {game}
            {eml}
            {asi_loader}
            {greeneye_loader}
            {proton}
        </ul>
    }
}

/// What the status bar says when a poll failed. When the server did answer,
/// its own message says more than that it isn't answering.
fn stale_reason(f: Failure) -> String {
    if f.status == 0 {
        "The server isn't answering, so this may be out of date.".into()
    } else {
        format!("This may be out of date. {}", f.message)
    }
}

/// The page's address on the PC itself, guessed from the port it was opened
/// on, for a server that doesn't send it.
fn local_url() -> String {
    let port = window().location().port().unwrap_or_default();
    if port.is_empty() {
        "http://localhost".into()
    } else {
        format!("http://localhost:{port}")
    }
}

#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(App);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_why_a_poll_failed() {
        let failure = |status, message: &str| Failure {
            status,
            message: message.into(),
            conflicts: Vec::new(),
            removes: Vec::new(),
        };
        assert_eq!(
            stale_reason(failure(0, "The server didn't answer in time.")),
            "The server isn't answering, so this may be out of date."
        );
        assert_eq!(
            stale_reason(failure(500, "Reading the mods folder failed")),
            "This may be out of date. Reading the mods folder failed"
        );
    }
}
