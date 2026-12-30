//! Mac controls that need more than one accessibility call: pop-up lists report success without
//! keeping the choice, an app can open a new window between two steps, and the sound volume has
//! no control on screen. The decisions are plain functions, so they are tested on every system.
use crate::executor::{ToolExecutor, SELECT_ALL};
use anyhow::{anyhow, bail, Result};
use buadive_cursor::{foreground_window_rect, mouse_click, send_hotkey, type_unicode_text};
use buadive_uia::{BrowserTab, UiAction, UiLayer, UiNode, UiSnapshot, WindowInfo};
use serde_json::Value;
use std::time::{Duration, Instant};

/// How long a window that opens after our own action still counts as opened by it.
const OURS: Duration = Duration::from_secs(3);
/// Enough for a list of every country.
const LOOK: usize = 400;
/// A tab we opened longer ago may have become the user's.
const TAB_AGE: Duration = Duration::from_secs(300);

/// Where keys meant for the window `seen` go now. When our own last step made the same app put
/// another window in front (a new document, a save panel), that window has the keyboard.
/// Anything else in front is an interruption, so the keys return to `seen`.
pub(crate) fn keyboard_window(seen: &WindowInfo, front: Option<&WindowInfo>, ours: bool) -> isize {
    match front {
        Some(front) if ours && front.hwnd != 0 && front.process_name == seen.process_name => front.hwnd,
        _ => seen.hwnd,
    }
}

/// Shortcuts that most apps answer with a new window or a panel.
pub(crate) fn opens_window(keys: &str) -> bool {
    let keys = keys.to_ascii_lowercase();
    let mut parts: Vec<&str> = keys.split('+').map(str::trim).collect();
    let main = parts.pop().unwrap_or("");
    matches!(main, "n" | "o" | "s" | "p")
        && parts.iter().any(|p| matches!(*p, "cmd" | "command"))
        && parts.iter().all(|p| matches!(*p, "cmd" | "command" | "shift"))
}

/// The tab an `open_url` call left in front: its window, its place in the strip and the number of
/// tabs. All three still being the same means that it is still that tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnTab {
    window: isize,
    place: usize,
    count: usize,
}

pub(crate) fn front_tab(window: isize, tabs: &[BrowserTab]) -> Option<OwnTab> {
    let place = tabs.iter().position(|t| t.is_selected)?;
    Some(OwnTab { window, place, count: tabs.len() })
}

/// `www.youtube.com` in `https://www.youtube.com/results`. Empty for anything but a web page.
fn site(url: &str) -> &str {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or("");
    rest.split(['/', '?', '#']).next().unwrap_or("").trim_start_matches("www.")
}

fn plain(label: &str) -> String {
    label.split_whitespace().collect::<Vec<_>>().join(" ").trim_end_matches(['…', '.']).to_lowercase()
}

/// The entry of a list that `wanted` names: the same text, or the only one that starts with or
/// contains it.
fn pick<'a>(labels: &[&'a str], wanted: &str) -> Option<&'a str> {
    let wanted = plain(wanted);
    if wanted.is_empty() {
        return None;
    }
    if let Some(same) = labels.iter().find(|l| plain(l) == wanted) {
        return Some(*same);
    }
    let only = |test: &dyn Fn(&str) -> bool| {
        let mut hits = labels.iter().filter(|l| test(&plain(l)));
        let first = hits.next().copied();
        if hits.next().is_some() { None } else { first }
    };
    only(&|l| l.starts_with(&wanted)).or_else(|| only(&|l| l.contains(&wanted)))
}

fn same_text(shown: &str, typed: &str) -> bool {
    shown.split_whitespace().eq(typed.split_whitespace())
}

/// The field holds the end of the typed text only. A field that formats or shortens its text
/// differs in other ways.
fn lost_start(shown: &str, typed: &str) -> bool {
    let (shown, typed) = (shown.trim(), typed.trim());
    !shown.is_empty() && shown.len() < typed.len() && typed.ends_with(shown)
}

fn is_popup(node: &UiNode) -> bool {
    // A combo that takes text is a field with suggestions.
    node.role == "combo" && !node.actions.contains(&UiAction::Value)
}

fn is_open(node: &UiNode) -> bool {
    node.state.as_deref().is_some_and(|s| s.split(',').any(|s| s == "expanded"))
}

/// The option of a pop-up list that a `select` or `type_text` call asks for.
pub(crate) fn wanted_option<'a>(node: &UiNode, args: &'a Value) -> Option<&'a str> {
    if !cfg!(target_os = "macos") || !is_popup(node) {
        return None;
    }
    let arg = |key: &str| args.get(key).and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty());
    arg("option").or_else(|| arg("value")).or_else(|| arg("text"))
        // Models also put the option in `name`, next to the list's id.
        .or_else(|| arg("name").filter(|n| args.get("id").is_some() && plain(n) != plain(&node.name)))
}

/// The option asked of a text field that only suggests options. Text left in it counts for nothing.
pub(crate) fn suggested_only<'a>(node: &UiNode, args: &'a Value) -> Option<&'a str> {
    if !cfg!(target_os = "macos") || node.role != "combo" || is_popup(node) {
        return None;
    }
    ["option", "value", "text"].iter().find_map(|key| args.get(key)?.as_str())
}

/// The open pop-up list that a clicked menu entry belongs to.
pub(crate) fn list_of<'a>(snap: Option<&'a UiSnapshot>, entry: &UiNode) -> Option<&'a UiNode> {
    if !cfg!(target_os = "macos") || entry.layer != Some(UiLayer::Menu) || entry.name.is_empty() {
        return None;
    }
    snap?.nodes.iter().find(|n| is_popup(n) && is_open(n))
}

fn entries(snap: &UiSnapshot) -> Vec<&UiNode> {
    snap.nodes.iter().filter(|n| n.layer == Some(UiLayer::Menu) && !n.name.is_empty()).collect()
}

/// `list` as it is now. Its id changes with every look, its place and name do not.
fn again<'a>(snap: &'a UiSnapshot, list: &UiNode) -> Option<&'a UiNode> {
    let (x, y) = list.center();
    snap.nodes.iter().filter(|n| n.role == list.role && n.name == list.name)
        .min_by_key(|n| (n.center().0 - x).abs() + (n.center().1 - y).abs())
}

/// "budget.csv" is the file in the folder on screen, if there is one.
pub(crate) fn in_open_folder(path: &str, snap: Option<&UiSnapshot>) -> String {
    let name = path.trim();
    let near = || {
        if name.is_empty() || name == "." || name.starts_with(['/', '~']) || name.contains(':') {
            return None;
        }
        let shown = std::path::Path::new(snap?.path.as_deref()?);
        let folder = if shown.is_dir() { shown } else { shown.parent()? };
        let file = folder.join(name.trim_start_matches("./"));
        file.exists().then(|| file.to_string_lossy().into_owned())
    };
    near().unwrap_or_else(|| path.to_string())
}

/// Said after putting a window on one half: with Stage Manager on, the other app's window leaves.
#[cfg(target_os = "macos")]
pub(crate) async fn stage_manager_note() -> &'static str {
    let on = tokio::process::Command::new("/usr/bin/defaults")
        .args(["read", "com.apple.WindowManager", "GloballyEnabled"])
        .kill_on_drop(true)
        .output()
        .await;
    match on {
        Ok(out) if out.stdout.starts_with(b"1") => ". Stage Manager is on, so only one app's windows show at a time: both sizes are set, but the two are not visible together. Say so, and that dragging the other window in from the strip or turning Stage Manager off shows both",
        _ => "",
    }
}

/// AppleScript for a `set_volume` call. Muting and the level are separate, so changing one leaves
/// the other alone.
fn volume_script(args: &Value, now: i64, muted_now: bool) -> Result<String> {
    let number = |key: &str| args.get(key).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|n| n.round() as i64)));
    // Setting the level turns the sound back on, so say what it should be each time.
    let level = number("level").or_else(|| number("change").map(|by| now.saturating_add(by)));
    let muted = args.get("muted").and_then(Value::as_bool).or(level.map(|_| muted_now));
    let Some(muted) = muted else {
        bail!("set_volume needs level (0 to 100), change or muted");
    };
    Ok(match level {
        Some(level) => format!("set volume output volume {} output muted {muted}", level.clamp(0, 100)),
        None => format!("set volume output muted {muted}"),
    })
}

async fn script(text: String) -> Result<String> {
    let run = tokio::process::Command::new("/usr/bin/osascript").arg("-e").arg(text).kill_on_drop(true).output();
    let out = tokio::time::timeout(Duration::from_secs(4), run).await
        .map_err(|_| anyhow!("The sound settings did not answer"))??;
    if !out.status.success() {
        bail!("Could not change the volume: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `(level, muted)`. The level is missing on outputs that set their own volume, such as HDMI.
async fn volume() -> Result<(Option<i64>, bool)> {
    let read = "set v to get volume settings\nreturn ((output volume of v) as text) & \",\" & ((output muted of v) as text)";
    let text = script(read.into()).await?;
    let (level, muted) = text.split_once(',').unwrap_or((&text, ""));
    Ok((level.trim().parse().ok(), muted.trim() == "true"))
}

/// Sets the Mac's sound volume and reports what it is afterwards.
pub(crate) async fn set_volume(args: &Value) -> Result<String> {
    if !cfg!(target_os = "macos") {
        bail!("set_volume works on a Mac only");
    }
    let (Some(now), muted_now) = volume().await? else {
        bail!("This sound output has no volume that the Mac can change");
    };
    script(volume_script(args, now, muted_now)?).await?;
    let (level, muted) = volume().await?;
    volume_report(args, now, level.unwrap_or_default(), muted)
}

/// A change that did nothing is an error, so that no answer written in advance reports it as done.
fn volume_report(args: &Value, before: i64, level: i64, muted: bool) -> Result<String> {
    if args["change"].as_i64().is_some_and(|by| by != 0) && before == level {
        bail!("The volume was already {level}%, so it did not change. Say so in done.");
    }
    Ok(format!("The volume is {level}%{}", if muted { " and the sound is muted" } else { "" }))
}

/// Runs file work on its own thread. macOS holds the first look into Downloads, Documents or
/// Desktop until the user answers its question, which would freeze the whole task.
pub(crate) async fn files<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    files_within(Duration::from_secs(15), work).await
}

async fn files_within<T: Send + 'static>(
    limit: Duration, work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || { let _ = tx.send(work()); });
    match tokio::time::timeout(limit, rx).await {
        Ok(done) => done.map_err(|_| anyhow!("Reading the files failed"))?,
        Err(_) => bail!("The folder did not open. The system is probably asking the user to allow access to it. Finish now: tell the user to answer that question on screen and then ask again. Do not answer it yourself."),
    }
}

impl ToolExecutor {
    /// Brings the window that should get the next keys to the front.
    pub(crate) async fn focus_for_keys(&self, last_snap: Option<&UiSnapshot>) {
        let Some(seen) = last_snap.map(|s| &s.window).filter(|w| w.hwnd != 0) else { return };
        let mut target = seen.hwnd;
        if cfg!(target_os = "macos") {
            let ours = self.acted.lock().is_some_and(|(window, at)| window == seen.hwnd && at.elapsed() < OURS);
            let front = if ours { self.uia.foreground_window_info().await.ok() } else { None };
            target = keyboard_window(seen, front.as_ref(), ours);
        }
        let _ = buadive_cursor::focus_window_by_hwnd(target);
    }

    pub(crate) async fn window_count(&self) -> usize {
        self.uia.list_windows().await.map_or(0, |w| w.len())
    }

    /// After a shortcut like cmd+n, waits until the new window or panel is there, so the next
    /// keys do not land in the old one.
    pub(crate) async fn wait_for_new_window(&self, before: Option<isize>, windows: usize) {
        let mut until = Instant::now() + Duration::from_millis(700);
        let mut appeared = false;
        while Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(30)).await;
            if foreground_window_rect().is_some_and(|w| Some(w.0) != before) {
                // The window is visible a moment before its text takes keys.
                tokio::time::sleep(Duration::from_millis(120)).await;
                return;
            }
            if !appeared && self.window_count().await > windows {
                // It exists but the old one still has the keyboard. Keep waiting for it.
                appeared = true;
                until = Instant::now() + Duration::from_millis(900);
            }
        }
    }

    /// Selects what a field holds, so that typing replaces it. A browser selects a moment after
    /// the keys, and would then select, and lose, the first letters typed after them.
    pub(crate) async fn select_old_text(&self, id: Option<&str>) -> Result<()> {
        let field = match id {
            Some(id) if cfg!(target_os = "macos") => self.uia.read_field(id).await.ok().flatten(),
            _ => None,
        };
        if field.as_ref().is_some_and(|f| f.text.trim().is_empty()) {
            return Ok(());
        }
        send_hotkey(SELECT_ALL)?;
        if !cfg!(target_os = "macos") {
            return Ok(());
        }
        let Some(id) = id.filter(|_| field.is_some()) else {
            tokio::time::sleep(Duration::from_millis(120)).await;
            return Ok(());
        };
        let until = Instant::now() + Duration::from_millis(350);
        while Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(20)).await;
            if self.uia.read_field(id).await.ok().flatten().is_none_or(|f| f.selected) {
                break;
            }
        }
        Ok(())
    }

    /// Reads a field after typing into it, and types again if the start got lost.
    pub(crate) async fn check_typed(&self, id: &str, text: &str) -> Result<()> {
        for again in [false, true] {
            let mut shown = String::new();
            for _ in 0..8 {
                tokio::time::sleep(Duration::from_millis(30)).await;
                let Ok(Some(field)) = self.uia.read_field(id).await else { return Ok(()) };
                let settled = field.text == shown;
                shown = field.text;
                if same_text(&shown, text) || (settled && !shown.trim().is_empty() && !lost_start(&shown, text)) {
                    return Ok(());
                }
            }
            if !lost_start(&shown, text) {
                return Ok(());
            }
            if again {
                bail!("The field shows \"{}\", so the start of the text is missing. Clear it and type again.", shown.trim());
            }
            self.select_old_text(Some(id)).await?;
            type_unicode_text(text)?;
        }
        Ok(())
    }

    /// Remembers the tab that `open_url` left in front, and its site.
    pub(crate) fn note_own_tab(&self, snap: Option<&UiSnapshot>, url: &str) {
        let tab = snap.and_then(|s| front_tab(s.window.hwnd, &s.browser_tabs));
        *self.own_tab.lock() = tab.map(|t| (t, site(url).to_string(), Instant::now()));
    }

    /// Loads `url` in the tab in front instead of a new one. That tab must be blank, or one we
    /// opened before: when `same_tab` asks for it, or a moment ago for the same site.
    pub(crate) async fn load_in_own_tab(&self, url: &str, same_tab: bool, new_tab: bool) -> Result<bool> {
        if !cfg!(target_os = "macos") || site(url).is_empty() {
            return Ok(false);
        }
        let Some(window) = foreground_window_rect().map(|w| w.0) else { return Ok(false) };
        let own = self.own_tab.lock().clone().filter(|(tab, host, at)| {
            tab.window == window && match same_tab {
                true => at.elapsed() < TAB_AGE,
                false => !new_tab && host == site(url) && at.elapsed() < Duration::from_secs(20),
            }
        });
        let front = self.uia.foreground_window_info().await?;
        if !buadive_uia::is_browser_process(&front.process_name) {
            return Ok(false);
        }
        let tabs = self.uia.list_browser_tabs(window).await.unwrap_or_default();
        let blank = tabs.iter().any(|t| t.is_selected && matches!(t.title.as_str(), "New Tab" | "Start Page"));
        if !blank && (own.is_none() || front_tab(window, &tabs) != own.map(|(tab, ..)| tab)) {
            return Ok(false);
        }
        send_hotkey("cmd+l")?;
        tokio::time::sleep(Duration::from_millis(80)).await;
        // The space keeps the browser from completing the address with an older one.
        type_unicode_text(&format!("{url} "))?;
        send_hotkey("enter")?;
        Ok(true)
    }

    /// Chooses `option` in the pop-up list `list` the way a person does, and checks that the list
    /// kept it. Pressing an entry through accessibility closes a browser's list without choosing.
    pub(crate) async fn choose_option(&self, list: &UiNode, option: &str, window: isize) -> Result<String> {
        let title = if list.name.is_empty() { "The list" } else { list.name.as_str() };
        let mut look = self.uia.observe_foreground(LOOK).await?;
        let mut open = again(&look, list).map_or(is_open(list), is_open) && !entries(&look).is_empty();
        if !open {
            let now = again(&look, list).unwrap_or(list);
            if now.value.as_deref().is_some_and(|v| plain(v) == plain(option)) {
                return Ok(format!("{title} already shows \"{option}\""));
            }
            let (x, y) = now.center();
            mouse_click(window, x, y, false, false)?;
            let until = Instant::now() + Duration::from_millis(1200);
            while !open && Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(40)).await;
                look = self.uia.observe_foreground(LOOK).await?;
                open = !entries(&look).is_empty();
            }
        }
        if !open {
            bail!("{title} did not open a list. Take a screenshot and click the option there.");
        }
        // Let the list finish opening. A click during the fade is dropped.
        tokio::time::sleep(Duration::from_millis(90)).await;
        let shown = entries(&look);
        let labels: Vec<&str> = shown.iter().map(|n| n.name.as_str()).collect();
        let found = pick(&labels, option);
        let target = found.and_then(|name| shown.iter().find(|n| n.name == name)).filter(|n| !n.rect.is_empty());
        let clicked = target.is_some_and(|n| {
            let (x, y) = n.center();
            mouse_click(window, x, y, false, false).is_ok()
        });
        if !clicked {
            // A long list keeps the rest of its entries off screen. Typing jumps to one.
            if found.is_none() && labels.len() < 25 {
                let _ = send_hotkey("escape");
                bail!("{title} has no option \"{option}\". It has: {}", labels.join(", "));
            }
            type_unicode_text(found.unwrap_or(option))?;
            tokio::time::sleep(Duration::from_millis(120)).await;
            send_hotkey("enter")?;
        }
        let wanted = found.unwrap_or(option).to_string();
        let mut shows = None;
        let until = Instant::now() + Duration::from_millis(1200);
        while Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let look = self.uia.observe_foreground(LOOK).await?;
            let Some(now) = again(&look, list) else { continue };
            shows = now.value.clone();
            if shows.as_deref().is_some_and(|v| pick(&[v], &wanted).is_some()) {
                // Keys and clicks sent while the list is still closing are lost.
                if !entries(&look).is_empty() && Instant::now() < until { continue; }
                tokio::time::sleep(Duration::from_millis(80)).await;
                return Ok(format!("{title} now shows \"{}\"", shows.unwrap_or_default()));
            }
        }
        match shows {
            Some(value) => bail!("{title} still shows \"{value}\", not \"{wanted}\""),
            None => Ok(format!("Clicked \"{wanted}\" in {title}. It does not report its value, so check it on screen.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn window(hwnd: isize, app: &str) -> WindowInfo {
        WindowInfo { hwnd, process_name: app.into(), ..Default::default() }
    }

    #[cfg(target_os = "macos")]
    fn node(role: &str, name: &str, state: &str) -> UiNode {
        UiNode {
            id: "e1".into(), role: role.into(), name: name.into(),
            state: Some(state.to_string()).filter(|s| !s.is_empty()), ..Default::default()
        }
    }

    #[test]
    fn typing_follows_a_window_our_own_step_opened() {
        let old = window(7, "TextEdit");
        assert_eq!(keyboard_window(&old, Some(&window(8, "TextEdit")), true), 8, "cmd+n opened a new document");
        assert_eq!(keyboard_window(&old, Some(&window(8, "TextEdit")), false), 7, "the user switched documents");
        assert_eq!(keyboard_window(&old, Some(&window(9, "Messages")), true), 7, "another app popped up");
        assert_eq!(keyboard_window(&old, Some(&window(0, "TextEdit")), true), 7);
        assert_eq!(keyboard_window(&old, None, true), 7);
    }

    #[test]
    fn only_shortcuts_for_new_windows_and_panels_wait() {
        for keys in ["cmd+n", "Cmd+Shift+N", "command+o", "cmd+s", "cmd+shift+s", "cmd+p"] {
            assert!(opens_window(keys), "{keys}");
        }
        for keys in ["n", "cmd+c", "cmd+t", "shift+n", "ctrl+n", "cmd+option+s", "", "cmd"] {
            assert!(!opens_window(keys), "{keys}");
        }
    }

    #[test]
    fn only_the_tab_we_opened_is_loaded_again() {
        let tabs = |selected: usize, count: usize| -> Vec<BrowserTab> {
            (0..count).map(|i| BrowserTab { title: format!("t{i}"), is_selected: i == selected, ..Default::default() }).collect()
        };
        let own = front_tab(5, &tabs(3, 4)).unwrap();
        assert_eq!(front_tab(5, &tabs(3, 4)), Some(own.clone()));
        assert_ne!(front_tab(5, &tabs(1, 4)), Some(own.clone()), "the user switched tabs");
        assert_ne!(front_tab(5, &tabs(3, 5)), Some(own.clone()), "the user opened a tab");
        assert_ne!(front_tab(6, &tabs(3, 4)), Some(own), "another window");
        assert_eq!(front_tab(5, &tabs(9, 4)), None);
        assert!(volume_report(&json!({"change": -10}), 0, 0, false).is_err());
        assert_eq!(volume_report(&json!({"change": -10}), 40, 30, true).unwrap(), "The volume is 30% and the sound is muted");
        assert_eq!(volume_report(&json!({"level": 30}), 30, 30, false).unwrap(), "The volume is 30%");
        let here = UiSnapshot { path: Some(env!("CARGO_MANIFEST_DIR").into()), ..Default::default() };
        assert_eq!(in_open_folder("Cargo.toml", Some(&here)), concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
        for other in ["/etc/hosts", "~/x.txt", "Downloads", ""] {
            assert_eq!(in_open_folder(other, Some(&here)), other);
        }
        assert_eq!(in_open_folder("Cargo.toml", None), "Cargo.toml");
        assert_eq!(site("https://www.youtube.com/results?q=a"), site("https://youtube.com"));
        assert_ne!(site("https://apple.com/mac"), site("https://support.apple.com"));
        assert_eq!(site("x-apple.systempreferences:com.apple.wifi"), "");
    }

    #[test]
    fn only_a_missing_start_is_typed_again() {
        assert!(lost_start("Diaz", "Omar Diaz"));
        assert!(lost_start("he food was great", "the food was great"));
        for (shown, typed) in [("Omar Diaz", "Omar Diaz"), ("", "Omar"), ("555-123-4567", "5551234567"), ("Omar", "Omar Diaz"), ("Dear Omar", "Omar")] {
            assert!(!lost_start(shown, typed), "{shown} / {typed}");
        }
        assert!(same_text("a\u{a0}b\n", "a b"));
    }

    #[test]
    fn a_list_entry_is_picked_by_its_text() {
        let list = ["Select", "New Caledonia", "New Zealand", "Niger", "Nigeria", "Other…"];
        assert_eq!(pick(&list, "new  zealand"), Some("New Zealand"));
        assert_eq!(pick(&list, "Niger"), Some("Niger"), "the same text beats a longer one");
        assert_eq!(pick(&list, "zealand"), Some("New Zealand"));
        assert_eq!(pick(&list, "other"), Some("Other…"));
        assert_eq!(pick(&list, "New"), None, "two entries start with it");
        assert_eq!(pick(&list, "France"), None);
        assert_eq!(pick(&list, " "), None);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn the_option_is_found_wherever_the_model_puts_it() {
        let list = node("combo", "Rating", "collapsed");
        for args in [
            json!({"id": "e1", "option": "4"}), json!({"name": "Rating", "option": "4"}),
            json!({"id": "e1", "name": "4"}), json!({"id": "e1", "text": "4", "clear": true}), json!({"id": "e1", "value": "4"}),
        ] {
            assert_eq!(wanted_option(&list, &args), Some("4"), "{args}");
        }
        assert_eq!(wanted_option(&list, &json!({"id": "e1", "name": "Rating"})), None);
        assert_eq!(wanted_option(&list, &json!({"name": "Rating"})), None);
        assert_eq!(wanted_option(&node("item", "Row", ""), &json!({"id": "e1", "option": "4"})), None);
        let mut field = list.clone();
        field.actions.push(UiAction::Value);
        assert_eq!(wanted_option(&field, &json!({"id": "e1", "text": "4"})), None, "a field with suggestions takes text");
        assert_eq!(suggested_only(&field, &json!({"id": "e1", "option": "4"})), Some("4"));
        assert_eq!(suggested_only(&list, &json!({"id": "e1", "option": "4"})), None);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn a_menu_entry_belongs_to_the_open_list_only() {
        let mut entry = node("menu", "Mail room", "");
        entry.layer = Some(UiLayer::Menu);
        let mut snap = UiSnapshot { nodes: vec![node("combo", "Pickup", "collapsed"), entry.clone()], ..Default::default() };
        assert!(list_of(Some(&snap), &entry).is_none(), "an ordinary menu");
        snap.nodes[0].state = Some("expanded".into());
        assert_eq!(list_of(Some(&snap), &entry).unwrap().name, "Pickup");
        assert!(list_of(Some(&snap), &node("btn", "Next", "")).is_none());
    }

    #[test]
    fn volume_and_mute_change_separately() {
        let script = |args, muted| volume_script(&args, 80, muted).unwrap();
        assert_eq!(script(json!({"level": 30}), true), "set volume output volume 30 output muted true");
        assert_eq!(script(json!({"change": -20}), false), "set volume output volume 60 output muted false");
        assert_eq!(script(json!({"change": 50}), false), "set volume output volume 100 output muted false");
        assert_eq!(script(json!({"muted": true}), false), "set volume output muted true");
        assert_eq!(script(json!({"level": 10, "muted": false}), true), "set volume output volume 10 output muted false");
        assert!(volume_script(&json!({}), 80, false).is_err());
    }

    #[tokio::test]
    async fn a_folder_that_waits_for_permission_does_not_freeze_the_task() {
        assert_eq!(files(|| Ok(3)).await.unwrap(), 3);
        let stuck = files_within(Duration::from_millis(40), || { std::thread::sleep(Duration::from_secs(2)); Ok(()) }).await;
        assert!(stuck.unwrap_err().to_string().contains("allow access"));
    }
}
