//! Project Nexus modification. The NOS workspace owns the native gaming pane.
//! No socket, arbitrary URL, executable path or shell command crosses this bridge.
mod gestures;

use std::io::{BufRead, Write};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::*;

thread_local! {
    static PALETTE: std::cell::Cell<[u32; 6]> = const {
        std::cell::Cell::new([0x0d1014,0x171c23,0xd9dfe5,0x929ca9,0x4b83ff,0x2a3039])
    };
}

pub fn report_viewport(window: &gpui::Window) {
    thread_local! {
        static LAST: std::cell::Cell<(u32, u32)> = const { std::cell::Cell::new((0, 0)) };
    }
    let size = window.viewport_size();
    let pixels = |n| (f32::from(n) * window.scale_factor()).round() as u32;
    let current = (pixels(size.width), pixels(size.height));
    if LAST.replace(current) != current {
        let _ = writeln!(std::io::stdout(), "NOS_GAMING_VIEWPORT {} {}", current.0, current.1);
    }
}

pub fn token(rgb: u32) -> u32 {
    use crate::theme::*;
    let [base, card, text, muted, accent, border] = PALETTE.get();
    match rgb {
        BACKGROUND => base,
        DARK_BACKGROUND => card,
        BODY | MUTED => text,
        SUBTLE => muted,
        BRAND_BLUE | BRAND_TEAL => accent,
        0x2b2b2b => border,
        _ => rgb,
    }
}

fn env_number<T: std::str::FromStr>(key: &str) -> Option<T> {
    std::env::var(key).ok()?.parse().ok()
}

pub fn host() -> Option<HWND> {
    let parent = HWND(env_number::<usize>("NOS_GAMING_HOST")? as _);
    let mut owner = 0;
    unsafe { GetWindowThreadProcessId(parent, Some(&mut owner)); }
    (owner != 0 && owner == env_number::<u32>("NOS_GAMING_PID")?).then_some(parent)
}

// SetWindowPos delivers WM_SIZE synchronously. GPUI's resize callback needs
// its own mutable App borrow, so run both placement and hide in FIFO order
// on the UI thread after the command's App borrow has ended.
fn place(child: isize, bounds: Option<[i32; 4]>) {
    crate::ui_thread::defer(move || {
        let hwnd = HWND(child as _);
        let valid = host().is_some_and(|parent| unsafe { GetParent(hwnd) }.ok() == Some(parent));
        if !valid {
            crate::ui_thread::invoke(|cx| cx.quit());
            return;
        }
        unsafe {
            if let Some([x, y, w, h]) = bounds {
                if SetWindowPos(hwnd, Some(HWND_TOP), x, y, w, h,
                    SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_FRAMECHANGED).is_err() {
                    crate::ui_thread::invoke(|cx| cx.quit());
                }
            } else {
                gestures::release_focus(hwnd.0);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    });
}

fn command(child: isize, value: serde_json::Value, cx: &mut gpui::App) {
    let hwnd = HWND(child as _);
    let Some(parent) = host() else { cx.quit(); return };
    if unsafe { GetParent(hwnd) }.ok() != Some(parent) { cx.quit(); return; }
    if std::env::var_os("HYDRA_TEST_MODE").is_some() {
        let _ = writeln!(std::io::stdout(), "NOS_GAMING_ACK {}", value["kind"].as_str().unwrap_or(""));
    }
    match value["kind"].as_str() {
        Some("hide") => place(child, None),
        Some("stats") => {
            let db = crate::app::db();
            std::thread::spawn(move || {
                let Ok(games) = db.entries::<serde_json::Value>(hydra_db::keys::GAMES) else { return };
                let mut awards = std::collections::BTreeMap::new();
                for (key, entry) in hydra_core::achievement_store::memory().all() {
                    awards.insert(key, entry.unlocked.into_iter()
                        .map(|a| a.name).filter(|a| !a.is_empty() && a.len() <= 256)
                        .take(5000).collect::<Vec<_>>());
                }
                let mut rows = Vec::new();
                for (key, game) in games.into_iter().take(10000) {
                    if key.len() > 160 || key.contains(['/', '\\']) || !key.contains(':') { continue; }
                    let ms = game.get("playTimeInMilliseconds").and_then(|v| v.as_f64())
                        .unwrap_or(0.).clamp(0., 1e13) as u64;
                    let earned = awards.remove(&key).unwrap_or_default();
                    rows.push(serde_json::json!({"game":key, "ms":ms, "awards":earned}));
                }
                let Ok(json) = serde_json::to_string(&rows) else { return };
                if json.len() <= 4 * 1024 * 1024 {
                    let _ = writeln!(std::io::stdout(), "NOS_GAMING_STATS {json}");
                }
            });
        }
        Some("wheel") => {
            let Ok([x,y,dx,dy]) = serde_json::from_value::<[i32;4]>(value["motion"].clone()) else { return };
            let mut rect = windows::Win32::Foundation::RECT::default();
            if !unsafe { IsWindowVisible(hwnd) }.as_bool()
                || unsafe { GetClientRect(hwnd, &mut rect) }.is_err()
                || !(0..rect.right).contains(&x) || !(0..rect.bottom).contains(&y)
                || dx.unsigned_abs() > 4096 || dy.unsigned_abs() > 4096 { return; }
            gestures::wheel(dx as f32, dy as f32);
            if dy != 0 { crate::shell::gaming_scroll(x, y, dy as f32, cx); }
        }
        Some("tool") => match value["action"].as_str() {
            Some(action @ ("search" | "filters")) => {
                // The title bar is in Electron. GPUI's field focus alone does
                // not transfer the Windows keyboard target to our child.
                let tool = if action == "search" { "search" } else { "filters" };
                crate::shell::gaming_tool(tool, cx);
                crate::ui_thread::defer(move || gestures::focus_for_input(child as _));
            }
            Some("account") => crate::shell::gaming_tool("account", cx),
            Some("big-picture") => crate::big_picture::open(cx),
            Some("back") => crate::shell::send(crate::nav::NavEvent::Back, cx),
            Some("forward") => crate::shell::send(crate::nav::NavEvent::Forward, cx),
            _ => {}
        },
        Some("navigate") => match value["page"].as_str() {
            Some("home") => crate::shell::navigate("/", cx),
            Some("library") => crate::shell::navigate("/library", cx),
            Some("catalogue") => crate::shell::navigate("/catalogue", cx),
            Some("downloads") => crate::shell::navigate("/downloads", cx),
            Some("settings") => crate::shell::navigate("/settings", cx),
            _ => {}
        },
        Some("layout") => {
            let Ok([x,y,w,h]) = serde_json::from_value::<[i32;4]>(value["bounds"].clone()) else { return };
            if !(0..=32768).contains(&x) || !(0..=32768).contains(&y)
                || !(1..=32768).contains(&w) || !(1..=32768).contains(&h) { return; }
            if let Ok(colors) = serde_json::from_value::<[u32;6]>(value["colors"].clone())
                && colors.iter().all(|v| *v <= 0xffffff) && colors != PALETTE.get() {
                PALETTE.set(colors);
                cx.refresh_windows();
            }
            place(child, Some([x, y, w, h]));
        }
        _ => {}
    }
}

pub fn connect(window: &gpui::Window) -> bool {
    let Some(parent) = host() else { return false };
    let Ok(RawWindowHandle::Win32(handle)) =
        HasWindowHandle::window_handle(window).map(|handle| handle.as_raw()) else { return false };
    let child = handle.hwnd.get();
    let hwnd = HWND(child as _);
    // Only reparent our own hidden GPUI surface. Check the resulting parent,
    // since a top-level window has a null previous parent even on success.
    unsafe {
        let old = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let style = (old & !(WS_POPUP | WS_OVERLAPPEDWINDOW).0) | WS_CHILD.0 | WS_CLIPSIBLINGS.0;
        SetWindowLongPtrW(hwnd, GWL_STYLE, style as isize);
        let _ = SetParent(hwnd, Some(parent));
        if GetParent(hwnd).ok() != Some(parent) { return false; }
    }
    gestures::install(hwnd.0);
    std::thread::spawn(move || {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "NOS_GAMING_READY_1");
        let _ = out.flush();
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if line.len() > 512 { break; }
            let Ok(value) = serde_json::from_str(&line) else { break };
            crate::ui_thread::invoke(move |cx| command(child, value, cx));
        }
        crate::ui_thread::invoke(|cx| cx.quit());
    });
    true
}

// NOS creates the engine with windowsHide. The first ShowWindow can inherit
// SW_HIDE, even when GPUI considers this top-level dialog already shown.
pub fn present_sign_in(window: &gpui::Window) {
    let Some(owner) = host().map(|hwnd| hwnd.0 as isize) else { return };
    let Some(RawWindowHandle::Win32(handle)) =
        HasWindowHandle::window_handle(window).ok().map(|h| h.as_raw()) else { return };
    let raw = handle.hwnd.get();
    crate::ui_thread::defer(move || {
        let hwnd = HWND(raw as _);
        let mut process = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            if process != std::process::id() || host().map(|hwnd| hwnd.0 as isize) != Some(owner)
                || GetWindowLongPtrW(hwnd, GWL_STYLE) & WS_CHILD.0 as isize != 0 {
                return;
            }
            // Keep authentication above its own host without making it globally topmost.
            SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, owner);
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetWindowPos(hwnd, Some(HWND_TOP), 0, 0, 0, 0,
                SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE);
            let _ = SetForegroundWindow(hwnd);
        }
    });
}
