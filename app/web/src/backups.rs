//! The Backups tab: making a save backup, and a listing of the ones there
//! are, whose folders open and whose files download.

use leptos::prelude::*;
use leptos::task::spawn_local;
use modremote_core::BackupEntry;
use wasm_bindgen::JsValue;

use crate::api::{self, Failure};
use crate::{Action, Ctx};

/// Where in the page the user is. It's kept in the address, after the `#`,
/// so that the browser's back button and reloading work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Mods,
    /// A folder in the backups, by the names on the way to it, or the list
    /// of backups if there are none.
    Backups(Vec<String>),
}

impl Place {
    /// The place `hash` names, as the browser gives it, e.g.
    /// `#/backups/saves-1`. Anything unknown is the mods.
    pub fn from_hash(hash: &str) -> Place {
        let mut parts = hash
            .trim_start_matches('#')
            .split('/')
            .filter(|p| !p.is_empty());
        match parts.next() {
            Some("backups") => Place::Backups(parts.map(api::decode).collect()),
            _ => Place::Mods,
        }
    }

    pub fn current() -> Place {
        Place::from_hash(&window().location().hash().unwrap_or_default())
    }
}

/// The link to a folder in the backups.
fn folder_href(path: &[String]) -> String {
    let mut href = "#/backups".to_owned();
    for name in path {
        href.push('/');
        href.push_str(&api::encode(name));
    }
    href
}

/// The API's address for `path` in the backups: `what` is "" for a
/// folder's listing, `/file` or `/zip`.
fn api_url(what: &str, path: &[String]) -> String {
    format!("/api/backups{what}?path={}", api::encode(&path.join("/")))
}

fn joined(path: &[String], name: &str) -> Vec<String> {
    path.iter().cloned().chain([name.to_owned()]).collect()
}

/// What a folder's listing came to.
#[derive(Clone)]
struct Listing {
    path: Vec<String>,
    entries: Result<Vec<BackupEntry>, String>,
}

#[component]
pub fn Backups(
    #[prop(into)] path: Signal<Vec<String>>,
    /// Why the server's state may be out of date, if it may.
    #[prop(into)]
    stale: Signal<Option<String>>,
    #[prop(into)] running: Signal<bool>,
    /// Whether no backup can be made now.
    #[prop(into)]
    locked: Signal<bool>,
    #[prop(into)] busy: Signal<bool>,
    /// Where the server puts backups.
    #[prop(into)]
    dir: Signal<String>,
    /// Changes whenever a change was made, which may have been a backup.
    #[prop(into)]
    changes: Signal<u32>,
    change: impl Fn(Action) + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let ctx = expect_context::<Ctx>();
    let listing = RwSignal::new(None::<Listing>);
    // The number of the latest fetch. An older one that finishes later, or
    // after this is gone, is dropped.
    let latest = StoredValue::new(0u64);
    let loading = RwSignal::new(false);
    // Changes when the user asks for the listing again: after it failed to
    // load, or for a backup that finished after the page gave up on it.
    let refreshes = RwSignal::new(0u32);
    Effect::new(move |_| {
        changes.track();
        refreshes.track();
        let path = path.get();
        let n = latest.get_value() + 1;
        latest.set_value(n);
        loading.set(true);
        spawn_local(async move {
            let result = api::get_json::<Vec<BackupEntry>>(&api_url("", &path)).await;
            if latest.try_get_value() != Some(n) {
                return;
            }
            loading.set(false);
            let entries = match result {
                Err(Failure { status: 401, .. }) => {
                    ctx.logged_out("You were logged out. Log in again.");
                    return;
                }
                result => result.map_err(|f| f.message),
            };
            listing.set(Some(Listing { path, entries }));
        });
    });

    let table = move || {
        let path = path.get();
        match listing.get() {
            Some(l) if l.path == path => match l.entries {
                Ok(entries) => table(&path, entries).into_any(),
                Err(e) => view! { <p class="warning">{e}</p> }.into_any(),
            },
            _ => view! { <p class="muted">"Loading…"</p> }.into_any(),
        }
    };

    view! {
        {move || stale.get().map(|reason| view! {
            <ul class="status"><li class="bad">{reason}</li></ul>
        })}
        <section class="saves">
            <button
                class="primary"
                on:click=move |_| change(Box::pin(api::back_up_saves(dir.get_untracked())))
                prop:disabled=locked
            >
                {move || if busy.get() { "Working…" } else { "Back up save games" }}
            </button>
            <Show when=move || running.get()>
                <p class="warning">
                    "Enshrouded is running and may be writing its saves, so quit it first."
                </p>
            </Show>
            // Inside a backup, the listing is what matters.
            <Show when=move || path.with(Vec::is_empty)>
                <p class="muted">
                    {move || {
                        format!(
                            "Copies the save games into a new folder on the PC, in {}, which is also done before EML is installed. Old backups are kept until you delete them there.",
                            dir.get(),
                        )
                    }}
                </p>
            </Show>
        </section>
        <section class="listing">
            <div class="head">
                {move || crumbs(&path.get())}
                <button class="link" on:click=move |_| refreshes.update(|n| *n += 1) prop:disabled=loading>
                    {move || if loading.get() { "Loading…" } else { "Refresh" }}
                </button>
            </div>
            {table}
        </section>
    }
}

/// The folders on the way to `path`, each but the last a link.
fn crumbs(path: &[String]) -> impl IntoView + use<> {
    let names = std::iter::once("Backups").chain(path.iter().map(String::as_str));
    let crumbs = names
        .enumerate()
        .map(|(i, name)| {
            let name = name.to_owned();
            let sep = (i > 0).then(|| view! { <span class="sep">"/"</span> });
            let crumb = if i == path.len() {
                view! { <span>{name}</span> }.into_any()
            } else {
                view! { <a href=folder_href(&path[..i])>{name}</a> }.into_any()
            };
            view! { {sep} {crumb} }
        })
        .collect_view();
    view! { <h2 class="crumbs">{crumbs}</h2> }
}

fn table(path: &[String], entries: Vec<BackupEntry>) -> impl IntoView + use<> {
    let top = path.is_empty();
    let up = (!top).then(|| {
        view! {
            <tr class="dir">
                <td class="name"><a href=folder_href(&path[..path.len() - 1])>"../"</a></td>
                <td class="mtime"></td>
                <td class="size"></td>
            </tr>
        }
    });
    let empty = entries.is_empty().then(|| {
        let text = if top {
            "No backups yet."
        } else {
            "Nothing here."
        };
        view! { <tr><td class="none" colspan="3">{text}</td></tr> }
    });
    let rows = entries
        .into_iter()
        .map(|e| {
            let path = joined(path, &e.name);
            let link = if e.is_dir {
                view! { <a href=folder_href(&path)>{format!("{}/", e.name)}</a> }.into_any()
            } else {
                view! { <a href=api_url("/file", &path) download=e.name.clone()>{e.name.clone()}</a> }
                    .into_any()
            };
            let zip = top.then(|| {
                view! {
                    <a
                        class="zip"
                        href=api_url("/zip", &path)
                        download=format!("{}.zip", e.name)
                        aria-label=format!("Download {} as a zip", e.name)
                    >
                        "Download zip"
                    </a>
                }
            });
            let doubt = e.game_started.then(|| {
                view! {
                    <span class="warning">
                        "Enshrouded started during this backup, so it may hold a half-written save."
                    </span>
                }
            });
            view! {
                <tr class:dir=e.is_dir>
                    <td class="name">{link} {doubt} {zip}</td>
                    <td class="mtime">{e.modified.map(when)}</td>
                    <td class="size">{e.size.map_or("?".into(), bytes)}</td>
                </tr>
            }
        })
        .collect_view();
    view! {
        // On a phone the backups' times stay, and other files' are hidden.
        <table class:top=top>
            <thead>
                <tr>
                    <th>"Name"</th>
                    <th class="mtime">"Modified"</th>
                    <th class="size">"Size"</th>
                </tr>
            </thead>
            <tbody>{up} {rows} {empty}</tbody>
        </table>
    }
}

/// `secs` since 1970 in the browser's language and time zone.
fn when(secs: u64) -> String {
    let options = js_sys::JSON::parse(
        r#"{"day":"numeric","month":"short","year":"numeric","hour":"2-digit","minute":"2-digit"}"#,
    )
    .unwrap_or(JsValue::UNDEFINED);
    js_sys::Date::new(&JsValue::from_f64(secs as f64 * 1000.0))
        .to_locale_string("default", &options)
        .into()
}

/// A size as e.g. `512 B`, `1.9 GB` or `12 MB`: one decimal below ten.
fn bytes(n: u64) -> String {
    let mut n = n as f64;
    let mut unit = "B";
    for bigger in ["kB", "MB", "GB", "TB"] {
        // What would round to 1000 is one of the next unit.
        if n < 999.5 {
            break;
        }
        n /= 1000.0;
        unit = bigger;
    }
    if unit != "B" && n < 9.95 {
        format!("{n:.1} {unit}")
    } else {
        format!("{n:.0} {unit}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn places_round_trip_through_the_address() {
        for p in [
            path(&[]),
            path(&["saves-1"]),
            path(&["saves-1", "a b/c%\u{e9}#"]),
        ] {
            assert_eq!(Place::from_hash(&folder_href(&p)), Place::Backups(p));
        }
        for hash in ["", "#", "#/", "#/nonsense"] {
            assert_eq!(Place::from_hash(hash), Place::Mods, "{hash}");
        }
    }

    #[test]
    fn escapes_paths_in_api_urls() {
        assert_eq!(api_url("", &[]), "/api/backups?path=");
        assert_eq!(
            api_url("/file", &path(&["saves-1", "a&b"])),
            "/api/backups/file?path=saves-1%2Fa%26b"
        );
    }

    #[test]
    fn shows_sizes() {
        for (n, text) in [
            (0, "0 B"),
            (999, "999 B"),
            (1000, "1.0 kB"),
            (9_940, "9.9 kB"),
            (9_960, "10 kB"),
            (999_499, "999 kB"),
            (999_999, "1.0 MB"),
            (48_200_000, "48 MB"),
            (1_900_000_000, "1.9 GB"),
        ] {
            assert_eq!(bytes(n), text);
        }
    }
}
