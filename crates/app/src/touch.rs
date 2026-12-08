use std::cell::Cell;
use std::time::Instant;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::SystemServices::GC_ALLGESTURES;
use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
use windows::Win32::UI::Input::Touch::{
    CloseTouchInputHandle, GetTouchInputInfo, RegisterTouchWindow, SetGestureConfig, GESTURECONFIG,
    GID_PAN, GID_PRESSANDTAP, GID_ROTATE, GID_TWOFINGERTAP, GID_ZOOM, HTOUCHINPUT,
    TOUCHEVENTF_DOWN, TOUCHEVENTF_MOVE, TOUCHEVENTF_PRIMARY, TOUCHEVENTF_UP, TOUCHINPUT,
    TWF_FINETOUCH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    KillTimer, SetTimer, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_TIMER,
};

const WM_TOUCH: u32 = 0x0240;
const WHEEL_PIXELS_PER_STEP: i32 = 8;
const WHEEL_DELTA_PER_STEP: i32 = 120;
const PAN_THRESHOLD: i32 = 12;
const MOMENTUM_TIMER: usize = 0x5A5A;
const MOMENTUM_FRAME_MS: f32 = 16.0;
const MOMENTUM_DECAY: f32 = 0.86;
const MOMENTUM_STOP: f32 = 0.04;

#[derive(Clone, Copy)]
struct Gesture {
    hwnd: HWND,
    id: u32,
    start_y: i32,
    last_y: i32,
    panning: bool,
    wheel_accum: i32,
    last_time: Instant,
    velocity_y: f32,
    start_x: i32,
    edge_corner: Option<usize>,
    edge_triggered: bool,
}

#[derive(Clone, Copy)]
struct Momentum {
    hwnd: HWND,
    screen_point: POINT,
    velocity_y: f32,
    wheel_accum: i32,
}

thread_local! {
    static GESTURE: Cell<Option<Gesture>> = const { Cell::new(None) };
    static MOMENTUM: Cell<Option<Momentum>> = const { Cell::new(None) };
    static SYNTHETIC_MOUSE: Cell<bool> = const { Cell::new(false) };
}

pub fn is_synthetic_mouse() -> bool {
    SYNTHETIC_MOUSE.get()
}

pub fn show_keyboard(hwnd: HWND) {
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd);
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(hwnd));
    }
    azr_platform::launch::open(r"C:\Program Files\Common Files\microsoft shared\ink\TabTip.exe");
}

fn dispatch(
    proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    SYNTHETIC_MOUSE.with(|state| {
        let previous = state.replace(true);
        let result = unsafe { proc(hwnd, msg, wp, lp) };
        state.set(previous);
        result
    })
}

pub fn register(hwnd: HWND) {
    if let Err(error) = unsafe { RegisterTouchWindow(hwnd, TWF_FINETOUCH) } {
        azr_platform::log::line("touch", &format!("touch registration failed: {error}"));
    }
    let blocked = GC_ALLGESTURES.0;
    let gesture_config = [
        GESTURECONFIG {
            dwID: GID_PAN,
            dwWant: 0,
            dwBlock: blocked,
        },
        GESTURECONFIG {
            dwID: GID_ZOOM,
            dwWant: 0,
            dwBlock: blocked,
        },
        GESTURECONFIG {
            dwID: GID_ROTATE,
            dwWant: 0,
            dwBlock: blocked,
        },
        GESTURECONFIG {
            dwID: GID_TWOFINGERTAP,
            dwWant: 0,
            dwBlock: blocked,
        },
        GESTURECONFIG {
            dwID: GID_PRESSANDTAP,
            dwWant: 0,
            dwBlock: blocked,
        },
    ];
    if let Err(error) = unsafe {
        SetGestureConfig(
            hwnd,
            0,
            &gesture_config,
            std::mem::size_of::<GESTURECONFIG>() as u32,
        )
    } {
        azr_platform::log::line("touch", &format!("gesture config failed: {error}"));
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
    if msg == WM_TIMER && wp.0 == MOMENTUM_TIMER {
        momentum_step(proc, hwnd);
        return Some(LRESULT(0));
    }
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
            cancel_momentum(hwnd);
            GESTURE.set(Some(Gesture {
                hwnd,
                id: input.dwID,
                start_y: point.y,
                last_y: point.y,
                panning: false,
                wheel_accum: 0,
                last_time: Instant::now(),
                velocity_y: 0.0,
                start_x: point.x,
                edge_corner: crate::hotcorners::touch_corner(screen_point),
                edge_triggered: false,
            }));
            dispatch(proc, hwnd, WM_MOUSEMOVE, WPARAM(0), mouse_lp);
            dispatch(proc, hwnd, WM_LBUTTONDOWN, WPARAM(1), mouse_lp);
        } else if input.dwFlags.contains(TOUCHEVENTF_MOVE) {
            GESTURE.with(|state| {
                let Some(mut gesture) = state.get() else {
                    dispatch(proc, hwnd, WM_MOUSEMOVE, WPARAM(1), mouse_lp);
                    return;
                };
                if gesture.hwnd != hwnd || gesture.id != input.dwID {
                    dispatch(proc, hwnd, WM_MOUSEMOVE, WPARAM(1), mouse_lp);
                    return;
                }
                if !gesture.edge_triggered {
                    if let Some(corner) = gesture.edge_corner {
                        let start = POINT {
                            x: gesture.start_x,
                            y: gesture.start_y,
                        };
                        if crate::hotcorners::touch_edge_swipe(corner, start, point) {
                            gesture.edge_triggered = true;
                            crate::hotcorners::trigger_touch_corner(corner);
                        }
                    }
                }

                if pan
                    && !gesture.panning
                    && GetCapture() != hwnd
                    && pan_started(point.y - gesture.start_y)
                    && !gesture.edge_triggered
                {
                    gesture.panning = true;
                    dispatch(
                        proc,
                        hwnd,
                        WM_LBUTTONUP,
                        WPARAM(0),
                        LPARAM(0x8000_8000_u32 as isize),
                    );
                }
                if gesture.panning {
                    let now = Instant::now();
                    let elapsed_ms = now
                        .duration_since(gesture.last_time)
                        .as_secs_f64()
                        .max(0.008) as f32
                        * 1000.0;
                    let instant_velocity = (gesture.last_y - point.y) as f32 / elapsed_ms;
                    gesture.velocity_y = gesture.velocity_y * 0.55 + instant_velocity * 0.45;
                    gesture.last_time = now;
                    send_wheel(
                        proc,
                        hwnd,
                        &mut gesture.wheel_accum,
                        gesture.last_y - point.y,
                        screen_point,
                    );
                } else {
                    let now = Instant::now();
                    let elapsed_ms = now
                        .duration_since(gesture.last_time)
                        .as_secs_f64()
                        .max(0.008) as f32
                        * 1000.0;
                    let instant_velocity = (gesture.last_y - point.y) as f32 / elapsed_ms;
                    gesture.velocity_y = gesture.velocity_y * 0.55 + instant_velocity * 0.45;
                    gesture.last_time = now;
                    dispatch(proc, hwnd, WM_MOUSEMOVE, WPARAM(1), mouse_lp);
                }
                gesture.last_y = point.y;
                state.set(Some(gesture));
            });
        } else if input.dwFlags.contains(TOUCHEVENTF_UP) {
            let gesture = GESTURE.with(Cell::take);
            let panning = gesture.is_some_and(|gesture| {
                gesture.hwnd == hwnd
                    && gesture.id == input.dwID
                    && gesture.panning
                    && !gesture.edge_triggered
            });
            let edge_triggered = gesture.is_some_and(|gesture| {
                gesture.hwnd == hwnd && gesture.id == input.dwID && gesture.edge_triggered
            });
            if !panning {
                if !edge_triggered {
                    dispatch(proc, hwnd, WM_MOUSEMOVE, WPARAM(1), mouse_lp);
                    dispatch(proc, hwnd, WM_LBUTTONUP, WPARAM(0), mouse_lp);
                }
            } else if let Some(gesture) = gesture {
                start_momentum(hwnd, screen_point, gesture.velocity_y);
            }
        }
    }

    let _ = CloseTouchInputHandle(touch_handle);
    Some(LRESULT(0))
}

fn send_wheel(
    proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    hwnd: HWND,
    wheel_accum: &mut i32,
    delta_y: i32,
    screen_point: POINT,
) {
    let delta = wheel_delta(wheel_accum, delta_y);
    if delta == 0 {
        return;
    }
    let wp = WPARAM((delta as u16 as usize) << 16);
    let lp =
        LPARAM((((screen_point.y as u16 as u32) << 16) | screen_point.x as u16 as u32) as isize);
    dispatch(proc, hwnd, WM_MOUSEWHEEL, wp, lp);
}

fn cancel_momentum(hwnd: HWND) {
    MOMENTUM.with(|state| {
        if let Some(momentum) = state.take() {
            unsafe {
                let _ = KillTimer(Some(momentum.hwnd), MOMENTUM_TIMER);
            }
        }
    });
    unsafe {
        let _ = KillTimer(Some(hwnd), MOMENTUM_TIMER);
    }
}

fn start_momentum(hwnd: HWND, screen_point: POINT, velocity_y: f32) {
    cancel_momentum(hwnd);
    if velocity_y.abs() < MOMENTUM_STOP {
        return;
    }
    MOMENTUM.set(Some(Momentum {
        hwnd,
        screen_point,
        velocity_y,
        wheel_accum: 0,
    }));
    unsafe {
        let _ = SetTimer(Some(hwnd), MOMENTUM_TIMER, 16, None);
    }
}

fn momentum_step(
    proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    hwnd: HWND,
) {
    MOMENTUM.with(|state| {
        let Some(mut momentum) = state.take() else {
            unsafe {
                let _ = KillTimer(Some(hwnd), MOMENTUM_TIMER);
            }
            return;
        };
        if momentum.hwnd != hwnd {
            unsafe {
                let _ = KillTimer(Some(momentum.hwnd), MOMENTUM_TIMER);
            }
            return;
        }

        let delta_y = (momentum.velocity_y * MOMENTUM_FRAME_MS)
            .clamp(i16::MIN as f32, i16::MAX as f32) as i32;
        send_wheel(
            proc,
            hwnd,
            &mut momentum.wheel_accum,
            delta_y,
            momentum.screen_point,
        );

        momentum.velocity_y = momentum_decay(momentum.velocity_y);
        if momentum.velocity_y.abs() < MOMENTUM_STOP {
            unsafe {
                let _ = KillTimer(Some(hwnd), MOMENTUM_TIMER);
            }
        } else {
            state.set(Some(momentum));
        }
    });
}

fn wheel_delta(wheel_accum: &mut i32, delta_y: i32) -> i32 {
    *wheel_accum += -delta_y;
    let steps = (*wheel_accum / WHEEL_PIXELS_PER_STEP).clamp(
        i16::MIN as i32 / WHEEL_DELTA_PER_STEP,
        i16::MAX as i32 / WHEEL_DELTA_PER_STEP,
    );
    *wheel_accum -= steps * WHEEL_PIXELS_PER_STEP;
    steps * WHEEL_DELTA_PER_STEP
}

fn momentum_decay(velocity: f32) -> f32 {
    velocity * MOMENTUM_DECAY
}

fn pan_started(delta_y: i32) -> bool {
    delta_y.abs() >= PAN_THRESHOLD
}

#[cfg(test)]
mod tests {
    use super::{momentum_decay, pan_started, wheel_delta, MOMENTUM_STOP, WHEEL_PIXELS_PER_STEP};

    #[test]
    fn touch_scroll_emits_standard_wheel_delta() {
        let mut accum = 0;
        assert_eq!(wheel_delta(&mut accum, -(WHEEL_PIXELS_PER_STEP)), 120);
        assert_eq!(accum, 0);
    }

    #[test]
    fn touch_scroll_accumulates_small_moves() {
        let mut accum = 0;
        assert_eq!(wheel_delta(&mut accum, -3), 0);
        assert_eq!(wheel_delta(&mut accum, -5), 120);
        assert_eq!(accum, 0);
    }

    #[test]
    fn touch_scroll_accumulates_reverse_moves() {
        let mut accum = 0;
        assert_eq!(wheel_delta(&mut accum, 3), 0);
        assert_eq!(wheel_delta(&mut accum, 5), -120);
        assert_eq!(accum, 0);
    }

    #[test]
    fn small_touch_jitter_is_not_a_pan() {
        assert!(!pan_started(11));
        assert!(pan_started(12));
        assert!(pan_started(-12));
    }

    #[test]
    fn momentum_stops_after_decay() {
        let mut velocity = MOMENTUM_STOP * 2.0;
        for _ in 0..20 {
            velocity = momentum_decay(velocity);
        }
        assert!(velocity < MOMENTUM_STOP);
    }
}
