use crate::prefs;
use crate::strip::Strip;
use azr_core::settings::HotAction;
use azr_platform::wins::{focus, overlap};
use azr_platform::{keys, launch, log, sys};
use std::cell::RefCell;
use windows::core::w;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::*;

const ENTER_BASE: u32 = WM_APP + 100;
const LEAVE_BASE: u32 = WM_APP + 101;
const T_DWELL: usize = 10;

struct Corners {
    hwnd: HWND,
    strips: [Option<Strip>; 4],
}

thread_local! {
    static HC: RefCell<Option<Corners>> = const { RefCell::new(None) };
}

pub fn init() -> windows_core::Result<()> {
    unsafe {
        let hi: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = w!("AzrHotCorners");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: hi,
            lpszClassName: class,
            ..Default::default()
        });
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("Azr-hc"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hi),
            None,
        )?;
        HC.with(|c| {
            *c.borrow_mut() = Some(Corners {
                hwnd,
                strips: [None, None, None, None],
            })
        });
        prefs::listen(hwnd);
    }
    apply();
    Ok(())
}

pub fn raise() {
    apply();
}

pub fn touch_corner(point: POINT) -> Option<usize> {
    const EDGE: i32 = 24;
    let (width, height) = sys::screen_size();
    if point.y < EDGE {
        if point.x < EDGE {
            Some(0)
        } else if point.x >= width - EDGE {
            Some(1)
        } else {
            None
        }
    } else if point.y >= height - EDGE {
        if point.x < EDGE {
            Some(2)
        } else if point.x >= width - EDGE {
            Some(3)
        } else {
            None
        }
    } else {
        None
    }
}

pub fn touch_edge_swipe(index: usize, start: POINT, current: POINT) -> bool {
    const DISTANCE: i32 = 18;
    match index {
        0 => current.x - start.x >= DISTANCE || current.y - start.y >= DISTANCE,
        1 => start.x - current.x >= DISTANCE || current.y - start.y >= DISTANCE,
        2 => current.x - start.x >= DISTANCE || start.y - current.y >= DISTANCE,
        3 => start.x - current.x >= DISTANCE || start.y - current.y >= DISTANCE,
        _ => false,
    }
}

pub fn trigger_touch_corner(index: usize) {
    if crate::fullscreen::on_selected() || overlap::primary_fullscreen(focus::foreground()) {
        return;
    }
    let hot = prefs::get().hot;
    if let Some(action) = hot.get(index) {
        run(*action);
    }
}

fn apply() {
    let hot = prefs::get().hot;
    let (sw, sh) = sys::screen_size();
    HC.with(|c| {
        let mut g = c.borrow_mut();
        let Some(hc) = g.as_mut() else { return };
        for i in 0..4 {
            if hot[i] == HotAction::None {
                hc.strips[i] = None;
                continue;
            }
            if hc.strips[i].is_none() {
                hc.strips[i] = Strip::new(
                    hc.hwnd,
                    ENTER_BASE + 2 * i as u32,
                    LEAVE_BASE + 2 * i as u32,
                )
                .ok();
            }
            if let Some(s) = &hc.strips[i] {
                let (x, y) = (
                    if i % 2 == 0 { 0 } else { sw - 3 },
                    if i < 2 { 0 } else { sh - 3 },
                );
                s.place(x, y, 3, 3);
                s.set_visible(!crate::fullscreen::on_selected());
            }
        }
    });
}

fn run(a: HotAction) {
    log::line("hotcorner", &format!("aksi {}", a.key()));
    match a {
        HotAction::None => {}
        HotAction::Mission => crate::mission::toggle(),
        HotAction::Launchpad => crate::launchpad::toggle(),
        HotAction::Desktop => crate::showdesktop::toggle(),
        HotAction::Stage => prefs::update(|s| s.stage = !s.stage),
        HotAction::Notifications => keys::chord(&[keys::WIN, 0x4E]),
        HotAction::Lock => launch::run("rundll32.exe", "user32.dll,LockWorkStation"),
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        prefs::WM_PREFS | crate::fullscreen::WM_FULLSCREEN => {
            apply();
            LRESULT(0)
        }
        m if (ENTER_BASE..ENTER_BASE + 8).contains(&m) && (m - ENTER_BASE) % 2 == 0 => {
            let i = ((m - ENTER_BASE) / 2) as usize;
            SetTimer(Some(hwnd), T_DWELL + i, 250, None);
            LRESULT(0)
        }
        m if (LEAVE_BASE..LEAVE_BASE + 8).contains(&m) && (m - LEAVE_BASE) % 2 == 0 => {
            let i = ((m - LEAVE_BASE) / 2) as usize;
            let _ = KillTimer(Some(hwnd), T_DWELL + i);
            LRESULT(0)
        }
        WM_TIMER if (T_DWELL..T_DWELL + 4).contains(&wp.0) => {
            let i = wp.0 - T_DWELL;
            let _ = KillTimer(Some(hwnd), wp.0);
            let down = GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0
                || GetAsyncKeyState(VK_RBUTTON.0 as i32) < 0;
            if !down
                && !crate::fullscreen::on_selected()
                && !overlap::primary_fullscreen(focus::foreground())
            {
                run(prefs::get().hot[i]);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
