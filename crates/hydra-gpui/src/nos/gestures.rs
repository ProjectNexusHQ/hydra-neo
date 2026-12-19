//! Input for the single native Gaming child on the GPUI thread.
mod motion;

use motion::{Action, Motion};
use std::{cell::RefCell, time::{Duration, Instant}};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    UI::{
        HiDpi::GetDpiForWindow,
        Input::{KeyboardAndMouse::{GetActiveWindow, GetFocus, SetFocus}, Touch::*},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

#[derive(Default)]
struct Input {
    touch: Option<(POINT, POINT, Motion)>,
    wheel: Motion,
    last: Option<Instant>,
}

thread_local! {
    static INPUT: RefCell<Input> = RefCell::new(Input::default());
}

fn dispatch(action: Action, anchor: POINT) {
    use crate::nav::NavEvent;
    match action {
        Action::Scroll(dy) if dy != 0. => crate::ui_thread::invoke(move |cx| {
            crate::shell::gaming_scroll(anchor.x, anchor.y, dy, cx);
        }),
        Action::Back | Action::Forward => crate::ui_thread::invoke(move |cx| {
            if !crate::components::modal::is_open(cx) {
                crate::shell::send(if action == Action::Back { NavEvent::Back } else { NavEvent::Forward }, cx);
            }
        }),
        _ => {}
    }
}

fn pan(hwnd: HWND, info: GESTUREINFO) {
    let mut p = POINT { x: info.ptsLocation.x.into(), y: info.ptsLocation.y.into() };
    if unsafe { ScreenToClient(hwnd, &mut p) } == 0 { return; }
    let scale = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.;
    INPUT.with_borrow_mut(|state| {
        if info.dwFlags & GF_BEGIN != 0 {
            state.touch = Some((p, p, Motion::default()));
        } else if let Some((origin, prev, motion)) = &mut state.touch {
            let dx = (p.x - prev.x) as f32 / scale;
            let dy = (p.y - prev.y) as f32 / scale;
            *prev = p;
            dispatch(motion.advance(dx, dy, info.dwFlags & GF_INERTIA != 0), *origin);
        }
        if info.dwFlags & GF_END != 0 { state.touch = None; }
    });
}

// Precision touchpads emit a burst of small wheel messages. Keep ordinary
// vertical wheel delivery in GPUI, including the user's Windows line setting.
pub(super) fn wheel(dx: f32, dy: f32) {
    INPUT.with_borrow_mut(|state| {
        let now = Instant::now();
        if state.last.is_none_or(|last| now.duration_since(last) > Duration::from_millis(220)) {
            state.wheel = Motion::default();
        }
        state.last = Some(now);
        let action = state.wheel.advance(dx, dy, false);
        if matches!(action, Action::Back | Action::Forward) {
            dispatch(action, POINT::default());
        }
    });
}

// The native pane is a child of a window in another process. Only a
// deliberate interaction in the active NOS window should claim its keyboard.
pub(super) fn focus_for_input(hwnd: HWND) {
    let Some(parent) = super::host() else { return };
    unsafe {
        if GetParent(hwnd) == parent.0 && GetActiveWindow() == parent.0
            && IsWindowVisible(hwnd) != 0 && GetFocus() != hwnd
        {
            SetFocus(hwnd);
        }
    }
}

pub(super) fn release_focus(hwnd: HWND) {
    let Some(parent) = super::host() else { return };
    unsafe {
        if GetParent(hwnd) == parent.0 && GetActiveWindow() == parent.0 && GetFocus() == hwnd {
            SetFocus(parent.0);
        }
    }
}

unsafe extern "system" fn procedure(
    hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, id: usize, _: usize,
) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => focus_for_input(hwnd),
        WM_GESTURE => {
            let handle = lp as HGESTUREINFO;
            let mut info = GESTUREINFO { cbSize: size_of::<GESTUREINFO>() as u32, ..Default::default() };
            if unsafe { GetGestureInfo(handle, &mut info) } != 0 && info.dwID == GID_PAN {
                pan(hwnd, info);
                unsafe { CloseGestureInfoHandle(handle); }
                return 0;
            }
        }
        WM_MOUSEHWHEEL | WM_MOUSEWHEEL if wp & 0x0c == 0 => {
            // Shift + wheel still scrolls horizontal lists. Ctrl is reserved for zoom.
            let distance = f32::from((wp >> 16) as i16) * (100. / 120.);
            if msg == WM_MOUSEHWHEEL {
                wheel(-distance, 0.);
                return 0;
            }
            wheel(0., distance);
        }
        WM_CANCELMODE | WM_SHOWWINDOW => INPUT.with_borrow_mut(|s| *s = Input::default()),
        WM_NCDESTROY => unsafe { RemoveWindowSubclass(hwnd, Some(procedure), id); },
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

pub(super) fn install(hwnd: HWND) {
    // WinUser.h GC_PAN + single-finger vertical/horizontal + inertia.
    let pan = GESTURECONFIG { dwID: GID_PAN, dwWant: 0x01 | 0x02 | 0x04 | 0x10, dwBlock: 0 };
    unsafe {
        if SetWindowSubclass(hwnd, Some(procedure), 1, 0) != 0 {
            let enabled = SetGestureConfig(hwnd, 0, 1, &pan, size_of::<GESTURECONFIG>() as u32);
            if std::env::var_os("HYDRA_TEST_MODE").is_some() {
                println!("NOS_GAMING_TOUCH {enabled}");
            }
        }
    }
}
