//! This device's own app, kept current where no guard does it: an installed build (`<prefix>/builds/<tag>/`) whose app uses a hub on another
//! machine (`launch.json`'s `url`). The rules and files are appkeep.rs's (shared with the guard); this is when they run (docs/deploy.md, "A desktop
//! app on another machine's hub"):
//! - at launch, before any window: the staged build is tried, or a trial that never opened its window is marked bad (`at_launch`);
//! - once the first frame is drawn: this build is proven here, and a trial becomes CURRENT (`opened`);
//! - then, and every six hours while the app runs, and on Check now: the build's own guard stages what is newer (`backplane builds keep`, detached).
//! Whatever updates it, Settings shows this app's version beside the hub's (`row`), and the sidebar says when the two differ (`skew`), with Restart to
//! update once a newer build waits here (`restart`). The channel is the hub's unless this device chose its own (`channel`): the hub's `update.status`
//! is asked at every connection and hourly (`hub_said`), and kept in `app-update/hub.json` for the checks that run before a connection.
//! A local hub's guard owns the builds, so with one (or with `BACKPLANE_NO_UPDATE=1`, a package install, a build tree) none of this runs.
use crate::appkeep::{self, Start};
use serde_json::{json, Value};
use std::{fs::File, path::{Path, PathBuf}, process::{Child, Command, Stdio}, sync::{Mutex, OnceLock}, time::Duration};

/// How often a running app looks for a newer build (the hub looks hourly; the release feed allows 60 unsigned calls an hour per address).
const EVERY: Duration = Duration::from_secs(6 * 3600);

#[derive(Clone, Debug, PartialEq)]
pub struct Here { pub prefix: PathBuf, pub me: String }
static HERE: OnceLock<Option<Here>> = OnceLock::new();
/// The shared hold on `clients.lock` for this process's life: a launch moves builds only when no app holds it.
static HELD: OnceLock<File> = OnceLock::new();
/// The hub's last `update.status` answer ({current, channel, state, ...}); Null before the first.
static HUB: Mutex<Value> = Mutex::new(Value::Null);
/// What a Restart to update asks the next process: wait for this one to let go of `clients.lock`, then launch as any launch does.
/* i18n-ok: an environment variable */ const AFTER: &str = "BACKPLANE_APP_AFTER";

/// Where this app looks after its own build; None when it does not (`at_launch` decides once).
pub fn here() -> Option<&'static Here> { HERE.get().and_then(Option::as_ref) }
fn off() -> bool { std::env::var("BACKPLANE_NO_UPDATE").map_or(false, |v| v == "1") }

/// Whether this launch uses a hub on another machine, by main's own choice of what to open: no `--url`, no `BACKPLANE_HOME`, no local hub this
/// client was started on, and a `url` in launch.json.
pub fn remote(pending: bool, env_home: bool, local_hub: bool, saved_url: &str) -> bool { pending && !env_home && !local_hub && !saved_url.is_empty() }
/// The build this program is, when it runs from a guarded install's builds folder: (prefix, tag).
pub fn find(me: &Path) -> Option<Here> {
    let (_, prefix) = crate::launch::guarded_install(me)?;
    let me = me.parent()?.file_name()?.to_string_lossy().into_owned();
    appkeep::name_ok(&me).then_some(Here { prefix, me })
}

fn lock_file(prefix: &Path) -> Option<File> { std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(prefix.join("clients.lock")).ok() }
/// Held shared from here on, by this process. A launch deciding meanwhile is a moment; this waits it out.
fn hold(f: Option<File>, prefix: &Path) {
    let Some(f) = f.or_else(|| lock_file(prefix)) else { return };
    let _ = f.unlock(); if f.lock_shared().is_ok() { let _ = HELD.set(f); }
}
/// The tried build's app, in this one's place: the same process on Unix (Backplane.app's launcher did the same, so macOS still sees Backplane.app),
/// started and left on Windows (as the guard's `backplane` starts an app). Answers only when it could not be run.
fn run_instead(app: &Path) -> std::io::Error {
    let mut c = Command::new(app); c.args(std::env::args_os().skip(1));
    #[cfg(unix)] { use std::os::unix::process::CommandExt; c.exec() }
    #[cfg(not(unix))] { match c.spawn() { Ok(_) => std::process::exit(0), Err(e) => e } }
}

/// Before any window: decide this launch's build. A trial that never opened its window is marked bad here; a staged newer build is tried (this
/// process becomes its app). Only with no other app of this prefix running, no guard here, and updates on.
pub fn at_launch(remote: bool) {
    let h = if remote && std::env::var_os("APPIMAGE").is_none() && std::env::var_os("BACKPLANE_HUB_BIN").is_none() { std::env::current_exe().ok().and_then(|me| find(&me)) } else { None };
    let _ = HERE.set(h.clone());
    let Some(h) = h else { return };
    let p = &h.prefix;
    let f = lock_file(p);
    let mut sole = f.as_ref().map_or(false, |f| f.try_lock().is_ok());
    // started by Restart to update: the app that asked is ending; wait (20 s at most) until it has let go, so this launch may move
    if std::env::var_os(AFTER).is_some() {
        // SAFETY: before any other thread of this process starts (main, ahead of the window); read once, so nothing this starts waits again
        unsafe { std::env::remove_var(AFTER) }
        for _ in 0..200 { if sole { break } std::thread::sleep(Duration::from_millis(100)); sole = f.as_ref().map_or(false, |f| f.try_lock().is_ok()); }
    }
    if off() || (sole && appkeep::guard_runs(p)) { return hold(f, p) }
    let s = appkeep::start(&h.me, &appkeep::next(p), appkeep::trial(p).as_ref(), &appkeep::bad(p), &|t| appkeep::app_of(p, t).is_file(), sole);
    match s {
        Start::Stay => {}
        Start::Forget => appkeep::forget(p),
        Start::Failed { tag, why } => { /* i18n-ok: a log line */ eprintln!("backplane-gpui: {tag} {why}: marked bad, {} stays", h.me); appkeep::failed(p, &tag, &why); }
        Start::Try(tag) => {
            if appkeep::begin(p, &tag, &h.me).is_ok() {
                /* i18n-ok: a log line */ eprintln!("backplane-gpui: trying {tag} (from {})", h.me);
                drop(f); // the trial takes the lock again for itself
                let e = run_instead(&appkeep::app_of(p, &tag));
                /* i18n-ok: the reason BAD keeps, never drawn */ appkeep::failed(p, &tag, &format!("its app would not start ({e})"));
                return hold(None, p);
            }
        }
    }
    hold(f, p)
}

/// This build is a launch's trial whose window is not up yet: CURRENT still names the build it came from until `opened`, which is no reason for
/// the window's CURRENT check (main.rs's `to_moved_build`) to go back to that build.
pub fn on_trial() -> bool { here().is_some_and(|h| appkeep::trial(&h.prefix).is_some_and(|t| t.tag == h.me)) }

/// The first frame is drawn: this build opened its window here. A trial becomes CURRENT; then the build's guard looks for something newer, now and
/// every six hours.
pub fn opened() {
    let Some(h) = here() else { return };
    if off() || appkeep::guard_runs(&h.prefix) { return }
    if let Some(t) = appkeep::opened(&h.prefix, &h.me) { /* i18n-ok: a log line */ eprintln!("backplane-gpui: {t} opened its window: it is CURRENT now"); }
    std::thread::spawn(|| loop { if let Some(mut c) = check() { let _ = c.wait(); } std::thread::sleep(EVERY); });
}

/// `backplane builds keep` of this build's own guard, detached: it outlives the window, and a second one while it runs ends at once (its lock).
/// None where this app does not look after its build, or the build has no guard.
pub fn check() -> Option<Child> {
    let h = here()?; if off() { return None }
    let g = appkeep::guard_of(&h.prefix, &h.me); if !g.is_file() { return None }
    let d = appkeep::dir(&h.prefix); let _ = std::fs::create_dir_all(&d);
    let log = std::fs::OpenOptions::new().create(true).append(true).open(d.join("keep.log")).ok();
    let mut c = Command::new(g);
    let own = crate::local::path().map(|p| crate::local::Local::read(&p)).unwrap_or_default().app_channel;
    c.args(["builds", "keep", "--builds"]).arg(&h.prefix).args(["--running", &h.me, "--channel", channel(&own, &hub_channel(&h.prefix))]);
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(log.map_or(Stdio::null(), Stdio::from));
    crate::launch::detached(&mut c);
    c.spawn().ok()
}

/// The channel this app updates on: its own when this device chose one, else the hub's, so the two move to the same releases; stable when neither says.
pub fn channel<'a>(own: &'a str, hub: &'a str) -> &'a str {
    if crate::local::APP_CHANNELS.contains(&own) { own } else if crate::local::APP_CHANNELS.contains(&hub) { hub } else { "stable" }
}
fn hub_file(prefix: &Path) -> PathBuf { appkeep::dir(prefix).join("hub.json") }
/// The hub's channel as last heard: this run's answer, else the one kept from an earlier run.
fn hub_channel(prefix: &Path) -> String {
    let now = HUB.lock().map(|v| v["channel"].as_str().unwrap_or("").to_string()).unwrap_or_default();
    if !now.is_empty() { return now }
    std::fs::read_to_string(hub_file(prefix)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v["channel"].as_str().map(str::to_string)).unwrap_or_default()
}
/// The hub's `update.status` came: kept, and where this app keeps its own build, written down. A channel that changed while this device follows the hub
/// starts a check at once.
pub fn hub_said(v: &Value) {
    if let Ok(mut g) = HUB.lock() { *g = v.clone(); }
    let Some(h) = here() else { return };
    let (ch, ver) = (v["channel"].as_str().unwrap_or(""), v["current"].as_str().unwrap_or(""));
    if ch.is_empty() { return }
    let before = hub_channel_file(&h.prefix);
    let _ = appkeep::put(&hub_file(&h.prefix), &json!({"channel": ch, "version": ver}).to_string());
    let own = crate::local::path().map(|p| crate::local::Local::read(&p)).unwrap_or_default().app_channel;
    if own.is_empty() && before != ch { if let Some(mut c) = check() { std::thread::spawn(move || { let _ = c.wait(); }); } }
}
fn hub_channel_file(prefix: &Path) -> String { std::fs::read_to_string(hub_file(prefix)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v["channel"].as_str().map(str::to_string)).unwrap_or_default() }
/// The hub's version as it last said it ("" before it has).
pub fn hub_version() -> String { HUB.lock().map(|v| v["current"].as_str().unwrap_or("").to_string()).unwrap_or_default() }

/// The build a Restart to update would bring up, when there is one: where this app keeps its own build, the staged one; where a guard here runs the
/// hub, CURRENT once the guard moved it past this app.
pub fn restart_to() -> Option<String> {
    if let Some(h) = here() {
        let n = appkeep::next(&h.prefix);
        return (!off() && appkeep::name_ok(&n) && appkeep::newer(&n, &h.me) && appkeep::app_of(&h.prefix, &n).is_file() && !appkeep::bad(&h.prefix).contains(&n)).then_some(n);
    }
    let me = std::env::current_exe().ok()?; let (_, prefix) = crate::launch::guarded_install(&me)?;
    let mine = me.parent()?.file_name()?.to_string_lossy().into_owned(); let cur = appkeep::current(&prefix);
    (appkeep::name_ok(&cur) && appkeep::newer(&cur, &mine) && appkeep::app_of(&prefix, &cur).is_file()).then_some(cur)
}
/// Restart to update: the launchers' app (CURRENT's) is started to come up once this one has ended, then this one quits. That launch tries the
/// staged build as any launch does (and the trial rules hold: CURRENT moves once its window is up). The hub is not touched.
pub fn restart() -> bool {
    let Some(prefix) = here().map(|h| h.prefix.clone()).or_else(|| std::env::current_exe().ok().and_then(|me| crate::launch::guarded_install(&me)).map(|(_, p)| p)) else { return false };
    let app = appkeep::app_of(&prefix, &appkeep::current(&prefix)); if !app.is_file() { return false }
    let mut c = Command::new(app); c.args(std::env::args_os().skip(1)).env(AFTER, std::process::id().to_string()).stdin(Stdio::null());
    crate::launch::detached(&mut c);
    c.spawn().is_ok()
}

/// What the sidebar says of this app beside the hub it uses.
#[derive(Clone, Debug, PartialEq)]
pub enum Skew {
    /// nothing to say
    Same,
    /// a newer build waits here: Restart to update
    Restart(String),
    /// this app is older than the hub, and nothing newer waits here yet
    AppBehind { app: String, hub: String },
    /// the hub is older than this app
    HubBehind { app: String, hub: String },
}
pub fn skew(app: &str, hub: &str, waiting: Option<&str>) -> Skew {
    if let Some(t) = waiting { return Skew::Restart(t.to_string()) }
    let (a, h) = (app.trim_start_matches('v'), hub.trim_start_matches('v'));
    if a.is_empty() || h.is_empty() || a == h { return Skew::Same }
    if appkeep::newer(h, a) { Skew::AppBehind { app: a.into(), hub: h.into() } } else { Skew::HubBehind { app: a.into(), hub: h.into() } }
}

/// A time of day as Settings shows the last check: the local clock's hours and minutes, `checked` seconds since the epoch.
pub fn hhmm(checked: u64, now: u64, local: (i32, i32, i32)) -> String {
    if checked == 0 || checked > now { return String::new() }
    let sod = (local.0 * 3600 + local.1 * 60 + local.2) as i64 - (now - checked) as i64;
    let sod = sod.rem_euclid(86400);
    format!("{:02}:{:02}", sod / 3600, sod % 3600 / 60)
}

/// The build this app is: its folder in a guarded install, else the version it was built as. Worked out once.
pub fn version() -> String {
    static V: OnceLock<String> = OnceLock::new();
    V.get_or_init(|| {
        if let Some(h) = here() { return h.me.clone() }
        std::env::current_exe().ok().and_then(|me| { crate::launch::guarded_install(&me)?; Some(me.parent()?.file_name()?.to_string_lossy().into_owned()) }).unwrap_or_else(crate::install::tag)
    }).clone()
}

/// `restart_to`, looked at no more than every five seconds: the sidebar asks at every frame it draws.
fn restart_soon() -> Option<String> {
    static C: Mutex<Option<(std::time::Instant, Option<String>)>> = Mutex::new(None);
    let mut g = C.lock().ok()?;
    if let Some((at, v)) = g.as_ref() { if at.elapsed() < Duration::from_secs(5) { return v.clone() } }
    let v = restart_to(); *g = Some((std::time::Instant::now(), v.clone())); v
}
/// The sidebar's line above the connection status when this app and its hub differ, or a newer build waits here, with the one thing to do about it.
pub fn notice(cx: &mut gpui::Context<crate::Backplane>, light: bool) -> Option<gpui::AnyElement> {
    use crate::i18n::{tf, trs};
    use gpui::{div, prelude::*, px};
    let c = |n: &str| crate::theme::color(light, n);
    let (text, btn): (String, Option<(String, &'static str)>) = match skew(&version(), &hub_version(), restart_soon().as_deref()) {
        Skew::Same => return None,
        Skew::Restart(t) => (tf("gpui.appnotice.ready", &[("tag", t.trim_start_matches('v').to_string().into())]), Some((trs("Restart to update"), "app-restart"))),
        Skew::AppBehind { app, hub } => (tf("gpui.appnotice.appbehind", &[("app", app.into()), ("hub", hub.into())]), here().is_some().then(|| (trs("Check now"), "app-check"))),
        Skew::HubBehind { app, hub } => (tf("gpui.appnotice.hubbehind", &[("app", app.into()), ("hub", hub.into())]), Some((trs("Check the hub"), "hub-check"))),
    };
    let mut d = div().id("app-notice").px_3().py_2().border_t_1().border_color(c("line")).flex().flex_col().gap_1().text_size(crate::scale::tpx(11.)).text_color(c("text")).child(text);
    if let Some((label, name)) = btn {
        d = d.child(div().id("app-notice-act").flex().child(crate::ui::with_rect(div().id("app-notice-btn"), move || format!("ui:{name}")).cursor_pointer().px_2().py(px(2.)).bg(c("raise")).hover(|s| s.bg(c("panel"))).child(label)
            .on_click(cx.listener(move |this, _, _, cx| this.local_press(name, "", cx)))));
    }
    Some(d.into_any_element())
}

/// This computer's app beside the hub's version, on the hub's Network and About pages, whenever this client is connected to a hub: the two can
/// differ (a hub on another machine, or one updated while this window stayed open). On Network it also says what updates it: where it keeps its
/// own build (a hub on another machine), what `keep` last did, with Check now and its channel; else this computer's hub (its guard), or its package.
pub fn row(l: &crate::local::Local, page: &str) -> Option<crate::screens::settings::Row> {
    use crate::{i18n::{tf, trs}, screens::settings::{Btn, Row}};
    let label = tf(if cfg!(target_os = "macos") { "gpui.appupdate.label.mac" } else { "gpui.appupdate.label" }, &[("tag", version().trim_start_matches('v').to_string().into())]); // as the hub's own row says its version
    let r = |note: String, buttons: Vec<Btn>| Some(Row { label: label.clone(), note, buttons, local: true, ..Default::default() });
    match (page, here()) {
        /* i18n-ok: drawn through trs */ ("about", _) => r(trs("Updates are under Network."), vec![]),
        ("network", Some(h)) => {
            let mut s = appkeep::status(&h.prefix);
            if off() { s["state"] = "off".into() }
            let (_, _, _, hh, mm, ss) = crate::plat::local_now();
            let when = hhmm(s["checked"].as_u64().unwrap_or(0), appkeep::now(), (hh, mm, ss));
            let (key, args, check) = appkeep::line(&s, &when);
            let args: Vec<(&str, crate::i18n::Arg)> = args.into_iter().map(|(k, v)| (k, v.into())).collect();
            let b = |label: String, name: &str, value: &str, on: bool| Btn { label, action: format!("local:{name}"), value: value.into(), on };
            let mut buttons: Vec<Btn> = if restart_to().is_some() { vec![b(trs("Restart to update"), "app-restart", "", true)] } else { vec![] };
            if check { buttons.push(b(trs("Check now"), "app-check", "", false)) }
            // the hub's channel unless this device chose its own
            let hub = hub_channel(&h.prefix);
            /* i18n-ok: drawn through tf */ buttons.push(b(tf("gpui.appupdate.samehub", &[("channel", channel("", &hub).to_string().into())]), "app-channel", "", l.app_channel.is_empty()));
            buttons.extend(crate::local::APP_CHANNELS.iter().map(|c| b(c.to_string(), "app-channel", c, l.app_channel == *c)));
            r(tf(key, &args), buttons)
        }
        ("network", None) => {
            let guarded = std::env::current_exe().ok().and_then(|me| crate::launch::guarded_install(&me)).is_some();
            let b = Btn { label: trs("Restart to update"), action: "local:app-restart".into(), value: String::new(), on: true };
            r(tf(if guarded { "gpui.appupdate.local" } else { "gpui.appupdate.package" }, &[]), if restart_to().is_some() { vec![b] } else { vec![] })
        }
        _ => None,
    }
}
/// Where the row goes: after the hub's own update row on Network (it follows "Update channel"), after the hub's version on About; else at the end.
pub fn row_at(labels: &[&str]) -> usize {
    if let Some(i) = labels.iter().position(|l| *l == "Update channel") { return (i + 2).min(labels.len()) }
    labels.iter().position(|l| l.starts_with("Hub: Backplane ") || l.starts_with("Backplane ")).map_or(labels.len(), |i| i + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn only_a_client_on_another_machine_s_hub_looks_after_its_build() {
        assert!(remote(true, false, false, "http://192.0.2.7:3787"));
        assert!(!remote(false, false, false, "http://192.0.2.7:3787"), "--url: a hub was named on the command line");
        assert!(!remote(true, true, false, "http://192.0.2.7:3787"), "BACKPLANE_HOME: this device's hub");
        assert!(!remote(true, false, true, "http://192.0.2.7:3787"), "a local hub this client was started on");
        assert!(!remote(true, false, false, ""), "launch.json names a home");
    }
    #[test] fn the_build_is_the_folder_this_app_runs_from() {
        let d = crate::tmp::uncreated("selfupdate-find");
        let me = d.join("builds/v0.16.0").join(if cfg!(windows) { "backplane-gpui.exe" } else { "backplane-gpui" }); std::fs::create_dir_all(me.parent().unwrap()).unwrap();
        assert_eq!(find(&me), None, "no CURRENT, no guard: not a guarded install");
        std::fs::write(d.join("CURRENT"), "v0.16.0\n").unwrap(); std::fs::write(d.join(if cfg!(windows) { "backplane.exe" } else { "backplane" }), b"x").unwrap();
        assert_eq!(find(&me), Some(Here { prefix: d.to_path_buf(), me: "v0.16.0".into() }));
        assert_eq!(find(&d.join("target/release/backplane-gpui")), None, "a build tree");
    }
    #[test] fn the_channel_is_the_hub_s_unless_this_device_chose_one() {
        assert_eq!(channel("", "nightly"), "nightly", "follows the hub, so both move to the same releases");
        assert_eq!(channel("beta", "nightly"), "beta", "this device's own choice");
        assert_eq!(channel("", ""), "stable", "nothing heard from the hub yet"); assert_eq!(channel("", "canary"), "stable"); assert_eq!(channel("x", "beta"), "beta");
    }
    #[test] fn the_sidebar_says_when_the_app_and_the_hub_differ() {
        assert_eq!(skew("v0.16.0", "0.16.0", None), Skew::Same);
        assert_eq!(skew("0.16.0", "", None), Skew::Same, "the hub has not said");
        assert_eq!(skew("v0.15.2", "0.16.0", None), Skew::AppBehind { app: "0.15.2".into(), hub: "0.16.0".into() });
        assert_eq!(skew("v0.16.1", "0.16.0", None), Skew::HubBehind { app: "0.16.1".into(), hub: "0.16.0".into() });
        assert_eq!(skew("v0.15.2", "0.16.0", Some("v0.16.0")), Skew::Restart("v0.16.0".into()), "a newer build waits: the one thing to do is restart");
        assert_eq!(skew("v0.16.0-nightly.20261114.1", "0.16.0", None), Skew::AppBehind { app: "0.16.0-nightly.20261114.1".into(), hub: "0.16.0".into() });
    }
    #[test] fn the_last_check_is_a_time_of_day_on_this_clock() {
        assert_eq!(hhmm(1000, 1000 + 125 * 60, (14, 10, 0)), "12:05");
        assert_eq!(hhmm(1000, 1000 + 3600, (0, 30, 0)), "23:30", "before midnight");
        assert_eq!(hhmm(0, 5, (1, 0, 0)), "", "never"); assert_eq!(hhmm(9, 5, (1, 0, 0)), "", "a clock that went back");
    }
    #[test] fn the_row_sits_after_the_hub_s_own_update_row() {
        assert_eq!(row_at(&["Network", "Update channel", "Backplane v0.16.0", "Tailscale"]), 3);
        assert_eq!(row_at(&["Network", "Update channel"]), 2); assert_eq!(row_at(&["Network", "Tailscale"]), 2, "an older hub: at the end");
        assert_eq!(row_at(&["About", "Hub: Backplane v0.16.0", "Browser"]), 2, "About: under the hub's version");
        assert_eq!(row_at(&["About", "Backplane v0.15.2", "Browser"]), 2, "an older hub's label");
    }
}
