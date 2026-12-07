use std::cell::Cell;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
use windows::Win32::UI::Input::Touch::{
    CloseTouchInputHandle, GetTouchInputInfo, RegisterTouchWindow, HTOUCHINPUT,
    REGISTER_TOUCH_WINDOW_FLAGS, TOUCHEVENTF_DOWN, TOUCHEVENTF_MOVE, TOUCHEVENTF_PRIMARY,
    TOUCHEVENTF_UP, TOUCHINPUT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
};

const WM_TOUCH: u32 = 0x0240;
const MOUSE_WHEEL_PER_PIXEL: i32 = 3;
const PAN_THRESHOLD: i32 = 8;

#[derive(Clone, Copy)]
struct Gesture {
    hwnd: HWND,
    id: u32,
    start_y: i32,
    last_y: i32,
    panning: bool,
}

thread_local! {
    static GESTURE: Cell<Option<Gesture>> = const { Cell::new(None) };
}

pub fn register(hwnd: HWND) {
    if let Err(error) = unsafe { RegisterTouchWindow(hwnd, REGISTER_TOUCH_WINDOW_FLAGS(0)) } {
        azr_platform::log::line("touch", &format!("touch registration failed: {error}"));
    }
}

pub unsafe fn handle_message(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    pan: bool,
) -> Option<LRESULT> {
    if msg != WM_TOUCH {
        return None;
    }

    let touch_handle = HTOUCHINPUT(lp.0 as *mut _);
    let mut inputs = vec![TOUCHINPUT::default(); wp.0 as u16 as usize];
    if let Err(error) = GetTouchInputInfo(
        touch_handle,
        &mut inputs,
        std::mem::size_of::<TOUCHINPUT>() as i32,
    ) {
        azr_platform::log::line("touch", &format!("touch input read failed: {error}"));
        let _ = CloseTouchInputHandle(touch_handle);
        return Some(LRESULT(0));
    }

    for input in inputs {
        if !input.dwFlags.contains(TOUCHEVENTF_PRIMARY) {
            continue;
        }
        let screen_point = POINT {
            x: input.x / 100,
            y: input.y / 100,
        };
        let mut point = screen_point;
        let _ = ScreenToClient(hwnd, &mut point);
        let xy = ((point.y as u16 as u32) << 16) | point.x as u16 as u32;
        let mouse_lp = LPARAM(xy as isize);

        if input.dwFlags.contains(TOUCHEVENTF_DOWN) {
            GESTURE.set(Some(Gesture {
                hwnd,
                id: input.dwID,
                start_y: point.y,
                last_y: point.y,
                panning: false,
            }));
            proc(hwnd, WM_MOUSEMOVE, WPARAM(0), mouse_lp);
            proc(hwnd, WM_LBUTTONDOWN, WPARAM(1), mouse_lp);
        } else if input.dwFlags.contains(TOUCHEVENTF_MOVE) {
            GESTURE.with(|state| {
                let Some(mut gesture) = state.get() else {
                    proc(hwnd, WM_MOUSEMOVE, WPARAM(1), mouse_lp);
                    return;
                };
                if gesture.hwnd != hwnd || gesture.id != input.dwID {
                    proc(hwnd, WM_MOUSEMOVE, WPARAM(1), mouse_lp);
                    return;
                }

                if pan
                    && !gesture.panning
                    && GetCapture() != hwnd
                    && (point.y - gesture.start_y).abs() >= PAN_THRESHOLD
                {
                    gesture.panning = true;
                    proc(
                        hwnd,
                        WM_LBUTTONUP,
                        WPARAM(0),
                        LPARAM(0x8000_8000_u32 as isize),
                    );
                }
                if gesture.panning {
                    send_wheel(proc, hwnd, gesture.last_y - point.y, screen_point);
                } else {
                    proc(hwnd, WM_MOUSEMOVE, WPARAM(1), mouse_lp);
                }
                gesture.last_y = point.y;
                state.set(Some(gesture));
            });
        } else if input.dwFlags.contains(TOUCHEVENTF_UP) {
            let gesture = GESTURE.with(Cell::take);
            let panning = gesture.is_some_and(|gesture| {
                gesture.hwnd == hwnd && gesture.id == input.dwID && gesture.panning
            });
            if panning {
                if let Some(gesture) = gesture {
                    send_wheel(proc, hwnd, gesture.last_y - point.y, screen_point);
                }
            } else {
                proc(hwnd, WM_MOUSEMOVE, WPARAM(1), mouse_lp);
                proc(hwnd, WM_LBUTTONUP, WPARAM(0), mouse_lp);
            }
        }
    }

    let _ = CloseTouchInputHandle(touch_handle);
    Some(LRESULT(0))
}

fn send_wheel(
    proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    hwnd: HWND,
    delta_y: i32,
    screen_point: POINT,
) {
    let delta = (-delta_y * MOUSE_WHEEL_PER_PIXEL).clamp(i16::MIN as i32, i16::MAX as i32);
    if delta == 0 {
        return;
    }
    let wp = WPARAM((delta as u16 as usize) << 16);
    let lp =
        LPARAM((((screen_point.y as u16 as u32) << 16) | screen_point.x as u16 as u32) as isize);
    unsafe {
        proc(hwnd, WM_MOUSEWHEEL, wp, lp);
    }
}
