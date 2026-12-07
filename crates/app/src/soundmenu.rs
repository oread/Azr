use crate::popup::Popup;
use crate::{controlcenter as cc, motion, prefs, services};
use azr_core::symbols::{self, Sym};
use azr_platform::text::{render, Style};
use azr_platform::{audio, icons};
use azr_ui::gfx::Gfx;
use azr_ui::glass::Tier;
use std::cell::RefCell;
use std::collections::HashMap;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Color;
use windows::UI::Composition::{
    CompositionDrawingSurface, CompositionStretch, Compositor, ContainerVisual, SpriteVisual,
};
use windows_numerics::{Vector2, Vector3};

const WM_SOUND_CLOSE: u32 = WM_APP + 160;
const WM_SOUND_UPDATE: u32 = WM_APP + 161;
const CLOSE_TIMER: usize = 2;
const WHITE: [u8; 3] = [255, 255, 255];
const DIM: [u8; 3] = [201, 208, 219];
const PAD: f32 = 12.0;
const APP_LIST_TOP: f32 = 219.0;
const OUTPUT_LIST_TOP: f32 = 110.0;
const APP_ROW: f32 = 62.0;
const OUTPUT_ROW: f32 = 47.0;
const ROW_GAP: f32 = 6.0;
type Rect = (f32, f32, f32, f32);

fn content_height(rows: usize, row_height: f32, status_height: f32) -> f32 {
    status_height
        + if rows == 0 {
            38.0
        } else {
            rows as f32 * row_height - ROW_GAP
        }
}

fn panel_top(monitor_top: i32, bar_height: i32, work_top: i32, work_bottom: i32) -> i32 {
    monitor_top
        .saturating_add(bar_height)
        .clamp(work_top, (work_bottom - 1).max(work_top))
}

fn monitor_top(work: RECT) -> i32 {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    unsafe {
        let monitor = MonitorFromPoint(
            POINT {
                x: work.left,
                y: work.top,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            info.rcMonitor.top
        } else {
            work.top
        }
    }
}

fn hit(r: Rect, x: f32, y: f32) -> bool {
    x >= r.0 && x < r.0 + r.2 && y >= r.1 && y < r.1 + r.3
}

fn scroll_offset(current: f32, delta: f32, content: f32, viewport: f32) -> f32 {
    (current + delta).clamp(0.0, (content - viewport).max(0.0))
}

#[derive(Clone, Copy, PartialEq)]
enum VolumeTarget {
    Device,
    App(u32),
}

struct Slider {
    target: VolumeTarget,
    track: Rect,
    fill: SpriteVisual,
    thumb: Vec<SpriteVisual>,
}

enum Action {
    Back,
    Outputs,
    SelectOutput(String),
    Mute(VolumeTarget),
}

struct SoundMenu {
    comp: Compositor,
    gfx: Gfx,
    popup: Popup,
    mixer: Option<audio::Mixer>,
    snapshot: Option<audio::MixerSnapshot>,
    icons: HashMap<String, Option<CompositionDrawingSurface>>,
    actions: Vec<(Rect, Action)>,
    sliders: Vec<Slider>,
    active: Option<usize>,
    list_top: f32,
    scroll: f32,
    scroll_limit: f32,
    show_outputs: bool,
    pending_output: Option<String>,
    master: audio::Volume,
    scale: f32,
    height_limit: i32,
    top: i32,
    closing: bool,
    returning: bool,
}

thread_local! {
    static SOUND: RefCell<Option<SoundMenu>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut SoundMenu) -> R) -> Option<R> {
    SOUND.with(|cell| cell.borrow_mut().as_mut().map(f))
}

pub fn close(back_to_panel: bool) {
    let result = with(|s| {
        if s.closing || !s.popup.is_visible() {
            return None;
        }
        s.closing = true;
        s.returning = back_to_panel;
        let dragging = s.end_drag();
        let hwnd = s.popup.hwnd;
        azr_platform::input::end_dismiss_for(hwnd.0 as isize, WM_SOUND_CLOSE);
        s.mixer = None;
        let center = Vector3 {
            X: s.popup.rect.2 as f32 / 2.0,
            Y: 0.0,
            Z: 0.0,
        };
        if motion::pop_out(&s.comp, s.popup.root(), center, 0.75, 150).is_ok()
            && unsafe { SetTimer(Some(hwnd), CLOSE_TIMER, 165, None) } != 0
        {
            return Some((None, dragging));
        }
        Some((Some(hwnd), dragging))
    })
    .flatten();
    let Some((immediate, dragging)) = result else {
        return;
    };
    if dragging {
        unsafe {
            let _ = ReleaseCapture();
        }
    }
    if let Some(hwnd) = immediate {
        finish_close(hwnd);
    }
}

fn finish_close(hwnd: HWND) {
    let back = with(|s| {
        s.popup.hide();
        s.closing = false;
        std::mem::take(&mut s.returning).then_some(s.top)
    })
    .flatten();
    unsafe {
        let _ = KillTimer(Some(hwnd), CLOSE_TIMER);
    }
    if let Some(top) = back {
        cc::toggle(top);
    }
}

pub fn show(comp: &Compositor, work: RECT, top: i32, dpi: f32) -> bool {
    if !SOUND.with(|cell| cell.borrow().is_some()) {
        let Ok(gfx) = Gfx::shared(comp) else {
            return false;
        };
        let Ok(popup) = Popup::new_with(
            comp,
            w!("AzrSoundMixer"),
            Some(proc),
            WINDOW_EX_STYLE(0),
            prefs::glass((10.0, 10.0), 28.0 * dpi, prefs::Role::Dark),
            true,
        ) else {
            return false;
        };
        SOUND.with(|cell| {
            *cell.borrow_mut() = Some(SoundMenu {
                gfx,
                popup,
                comp: comp.clone(),
                mixer: None,
                snapshot: None,
                icons: HashMap::new(),
                actions: Vec::new(),
                sliders: Vec::new(),
                active: None,
                master: audio::latest(),
                list_top: 0.0,
                scroll: 0.0,
                scroll_limit: 0.0,
                show_outputs: false,
                pending_output: None,
                scale: 1.0,
                height_limit: 1,
                top,
                closing: false,
                returning: false,
            });
        });
    }
    with(|s| {
        let hwnd = s.popup.hwnd;
        unsafe {
            let _ = KillTimer(Some(hwnd), CLOSE_TIMER);
        }
        s.closing = false;
        s.returning = false;
        s.top = top;
        s.show_outputs = false;
        s.pending_output = None;
        s.snapshot = None;
        s.icons.clear();
        s.scroll = 0.0;
        s.master = audio::latest();
        let margin = (8.0 * dpi).ceil() as i32;
        let y = panel_top(monitor_top(work), top, work.top, work.bottom);
        s.height_limit = (work.bottom - y - margin).max(1);
        s.scale = dpi
            .min((work.right - work.left - margin * 2).max(1) as f32 / 346.0)
            .min(s.height_limit as f32 / 315.0);
        let width = (346.0 * s.scale).round().max(1.0) as i32;
        let height = (270.0 * s.scale).round().max(1.0) as i32;
        let x = (work.right - margin - width).max(work.left);
        let cond = azr_platform::sys::conditions();
        let tier = if !cond.transparency || cond.battery_saver || cond.remote_session {
            Tier::Solid
        } else {
            Tier::Full
        };
        let mut glass = prefs::glass(
            (width as f32, height as f32),
            28.0 * s.scale,
            prefs::Role::Dark,
        );
        if tier == Tier::Full {
            glass.tint.A = (glass.tint.A as f32 * 0.78).round() as u8;
            glass.blur_sigma = glass.blur_sigma.min(12.0);
        }
        let _ = s.popup.panel.set_params(glass);
        let _ = s.popup.panel.set_tier(tier);
        let _ = s.popup.panel.set_radius(28.0 * s.scale);
        if s.popup.set_rect(x, y, width, height).is_err() {
            return false;
        }
        let handle = hwnd.0 as isize;
        s.mixer = Some(audio::spawn_mixer(move || unsafe {
            let _ = PostMessageW(
                Some(HWND(handle as *mut _)),
                WM_SOUND_UPDATE,
                WPARAM(0),
                LPARAM(0),
            );
        }));
        s.render();
        s.popup.fade_in(&s.comp, true);
        s.popup.show_active();
        s.popup.raise();
        let (_, _, width, height) = s.popup.rect;
        azr_platform::input::begin_dismiss((x, y, x + width, y + height), handle, WM_SOUND_CLOSE);
        azr_platform::log::line("sound-mixer", "opened");
        true
    })
    .unwrap_or(false)
}

impl SoundMenu {
    fn shape(
        &self,
        parent: &ContainerVisual,
        r: Rect,
        radius: f32,
        alpha: u8,
        rgb: [u8; 3],
    ) -> Option<SpriteVisual> {
        let v = self.comp.CreateSpriteVisual().ok()?;
        let color = Color {
            A: alpha,
            R: rgb[0],
            G: rgb[1],
            B: rgb[2],
        };
        let brush = self.comp.CreateColorBrushWithColor(color).ok()?;
        v.SetBrush(&brush).ok()?;
        v.SetSize(Vector2 { X: r.2, Y: r.3 }).ok()?;
        v.SetOffset(Vector3 {
            X: r.0,
            Y: r.1,
            Z: 0.0,
        })
        .ok()?;
        let geometry = self.comp.CreateRoundedRectangleGeometry().ok()?;
        geometry.SetSize(Vector2 { X: r.2, Y: r.3 }).ok()?;
        geometry
            .SetCornerRadius(Vector2 {
                X: radius,
                Y: radius,
            })
            .ok()?;
        let clip = self.comp.CreateGeometricClip().ok()?;
        clip.SetGeometry(&geometry).ok()?;
        v.SetClip(&clip).ok()?;
        parent.Children().ok()?.InsertAtTop(&v).ok()?;
        Some(v)
    }

    fn image(&self, parent: &ContainerVisual, surface: &CompositionDrawingSurface, r: Rect) {
        let draw = || -> windows::core::Result<()> {
            let brush = self.comp.CreateSurfaceBrushWithSurface(surface)?;
            brush.SetStretch(CompositionStretch::Uniform)?;
            let v = self.comp.CreateSpriteVisual()?;
            v.SetBrush(&brush)?;
            v.SetSize(Vector2 { X: r.2, Y: r.3 })?;
            v.SetOffset(Vector3 {
                X: r.0,
                Y: r.1,
                Z: 0.0,
            })?;
            parent.Children()?.InsertAtTop(&v)
        };
        let _ = draw();
    }

    fn text(
        &self,
        parent: &ContainerVisual,
        value: &str,
        size: f32,
        weight: i32,
        color: [u8; 3],
        r: Rect,
    ) {
        let px = (size * self.scale).round().max(1.0) as i32;
        let Some(mut bitmap) = render(
            value,
            &Style { px, weight },
            r.2.max(1.0) as i32,
            r.3.max(1.0) as i32,
        ) else {
            return;
        };
        for pixel in bitmap.bgra.chunks_exact_mut(4) {
            let alpha = pixel[3] as u32;
            pixel[0] = (color[2] as u32 * alpha / 255) as u8;
            pixel[1] = (color[1] as u32 * alpha / 255) as u8;
            pixel[2] = (color[0] as u32 * alpha / 255) as u8;
        }
        if let Ok(surface) = self.gfx.surface_from_bgra(bitmap.w, bitmap.h, &bitmap.bgra) {
            self.image(
                parent,
                &surface,
                (r.0, r.1, bitmap.w as f32, bitmap.h as f32),
            );
        }
    }

    fn symbol(&self, parent: &ContainerVisual, sym: Sym, r: Rect) {
        let px = r.2.round().max(1.0) as u32;
        if let Ok(surface) = self
            .gfx
            .surface_from_bgra(px, px, &symbols::render(sym, px, WHITE))
        {
            self.image(parent, &surface, r);
        }
    }

    fn button(&self, parent: &ContainerVisual, sym: Sym, r: Rect) {
        let _ = self.shape(parent, r, r.3 / 2.0, 45, WHITE);
        let size = 17.0 * self.scale;
        self.symbol(
            parent,
            sym,
            (
                r.0 + (r.2 - size) / 2.0,
                r.1 + (r.3 - size) / 2.0,
                size,
                size,
            ),
        );
    }

    fn slider(&mut self, parent: &ContainerVisual, target: VolumeTarget, track: Rect, level: f32) {
        let s = self.scale;
        let th = 10.0 * s;
        let y = track.1 + (track.3 - th) / 2.0;
        let r = (track.0, y, track.2, th);
        let _ = self.shape(parent, r, th / 2.0, 45, WHITE);
        let Some(fill) = self.shape(parent, r, th / 2.0, 240, WHITE) else {
            return;
        };
        let (kw, kh) = (cc::KNOB.0 * s, cc::KNOB.1 * s);
        let thumb: Vec<_> = [-1.0, 0.0, 1.5]
            .into_iter()
            .zip(cc::DROP_IDLE)
            .filter_map(|(inset, c)| {
                let inset = inset * s;
                let h = kh - 2.0 * inset;
                self.shape(
                    parent,
                    (r.0, r.1, kw - 2.0 * inset, h),
                    h / 2.0,
                    c.A,
                    [c.R, c.G, c.B],
                )
            })
            .collect();
        cc::place_slider(&fill, &thumb, track, level, s);
        self.sliders.push(Slider {
            target,
            track,
            fill,
            thumb,
        });
    }

    fn render(&mut self) {
        let s = self.scale;
        let (list_top, row_size, rows) = if self.show_outputs {
            (
                OUTPUT_LIST_TOP,
                OUTPUT_ROW,
                self.snapshot.as_ref().map_or(0, |snap| snap.outputs.len()),
            )
        } else {
            (
                APP_LIST_TOP,
                APP_ROW,
                self.snapshot.as_ref().map_or(0, |snap| snap.sessions.len()),
            )
        };
        let status_size = if self.show_outputs
            && (self.pending_output.is_some()
                || self
                    .snapshot
                    .as_ref()
                    .is_some_and(|snap| snap.switch_failed))
        {
            28.0
        } else {
            0.0
        };
        let body_height = content_height(rows, row_size, status_size) * s;
        let (x, y, width, old_height) = self.popup.rect;
        let height = (((list_top + PAD) * s + body_height).min(460.0 * s).ceil() as i32)
            .clamp(1, self.height_limit);
        if height != old_height {
            let _ = self.popup.set_rect(x, y, width, height);
            azr_platform::input::update_dismiss_for(
                (x, y, x + width, y + height),
                self.popup.hwnd.0 as isize,
                WM_SOUND_CLOSE,
            );
        }
        let root = self.popup.content.clone();
        let Ok(children) = root.Children() else {
            return;
        };
        let _ = children.RemoveAll();
        self.actions.clear();
        self.sliders.clear();
        let w = self.popup.rect.2 as f32;
        let h = self.popup.rect.3 as f32;
        let pad = PAD * s;
        let inner = w - 2.0 * pad;
        let back = (pad, 12.0 * s, 36.0 * s, 36.0 * s);
        self.button(&root, Sym::ChevronLeft, back);
        self.actions.push((back, Action::Back));
        self.text(
            &root,
            prefs::tr("Sound"),
            17.0,
            650,
            WHITE,
            (pad + 48.0 * s, 18.0 * s, inner - 48.0 * s, 27.0 * s),
        );
        let outputs = self
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.outputs.clone())
            .unwrap_or_default();
        let current = outputs
            .iter()
            .find(|output| output.selected)
            .map(|output| output.name.clone())
            .unwrap_or_else(audio::output_name);
        let output = if current.is_empty() {
            prefs::tr("Default output")
        } else {
            &current
        };
        let card = (pad, 51.0 * s, inner, 50.0 * s);
        let _ = self.shape(&root, card, 17.0 * s, 27, WHITE);
        self.symbol(
            &root,
            Sym::Headphones,
            (pad + 13.0 * s, 65.0 * s, 23.0 * s, 23.0 * s),
        );
        self.text(
            &root,
            prefs::tr("Output device"),
            11.0,
            500,
            DIM,
            (pad + 46.0 * s, 56.0 * s, inner - 82.0 * s, 18.0 * s),
        );
        self.text(
            &root,
            output,
            13.0,
            600,
            WHITE,
            (pad + 46.0 * s, 74.0 * s, inner - 82.0 * s, 22.0 * s),
        );
        let arrow = if self.show_outputs {
            Sym::ChevronUp
        } else {
            Sym::ChevronDown
        };
        self.symbol(
            &root,
            arrow,
            (w - pad - 29.0 * s, 69.0 * s, 14.0 * s, 14.0 * s),
        );
        self.actions.push((card, Action::Outputs));
        if !self.show_outputs {
            let _ = self.shape(
                &root,
                (pad, 110.0 * s, inner, 70.0 * s),
                17.0 * s,
                17,
                WHITE,
            );
            self.text(
                &root,
                prefs::tr("Device volume"),
                13.0,
                600,
                WHITE,
                (pad + 12.0 * s, 117.0 * s, inner - 82.0 * s, 20.0 * s),
            );
            let level = format!("{}%", (self.master.level * 100.0).round() as u32);
            self.text(
                &root,
                &level,
                12.0,
                500,
                DIM,
                (w - pad - 50.0 * s, 117.0 * s, 41.0 * s, 20.0 * s),
            );
            let mute = (pad + 9.0 * s, 139.0 * s, 34.0 * s, 34.0 * s);
            self.button(
                &root,
                if self.master.muted {
                    Sym::SpeakerMute
                } else {
                    Sym::Speaker
                },
                mute,
            );
            self.actions
                .push((mute, Action::Mute(VolumeTarget::Device)));
            self.symbol(
                &root,
                Sym::SpeakerWave,
                (w - pad - 34.0 * s, 146.0 * s, 20.0 * s, 20.0 * s),
            );
            self.slider(
                &root,
                VolumeTarget::Device,
                (pad + 52.0 * s, 141.0 * s, inner - 94.0 * s, 30.0 * s),
                self.master.level,
            );
            self.text(
                &root,
                prefs::tr("Volume mixer"),
                14.0,
                650,
                WHITE,
                (pad + 4.0 * s, 191.0 * s, inner - 4.0 * s, 22.0 * s),
            );
        }
        self.list_top = list_top * s;
        let viewport = h - self.list_top - pad;
        if viewport <= 0.0 {
            return;
        }
        let list = match self.comp.CreateContainerVisual() {
            Ok(v) => v,
            Err(_) => return,
        };
        let _ = list.SetSize(Vector2 { X: w, Y: h });
        let Ok(clip) = self
            .comp
            .CreateInsetClipWithInsets(0.0, self.list_top, 0.0, pad)
        else {
            return;
        };
        let _ = list.SetClip(&clip);
        let _ = children.InsertAtTop(&list);
        let sessions = self
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.sessions.clone())
            .unwrap_or_default();
        let output_status = if self.pending_output.is_some() {
            Some(prefs::tr("Switching output…"))
        } else if self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.switch_failed)
        {
            Some(prefs::tr("Could not switch output"))
        } else {
            None
        };
        let row_height = row_size * s;
        let status_height = status_size * s;
        self.scroll_limit = (body_height - viewport).max(0.0);
        self.scroll = scroll_offset(self.scroll, 0.0, body_height, viewport);
        let start = self.list_top - self.scroll;
        if self.show_outputs {
            if let Some(status) = output_status {
                self.text(
                    &list,
                    status,
                    12.0,
                    500,
                    DIM,
                    (pad + 6.0 * s, start, inner - 12.0 * s, 25.0 * s),
                );
            }
            for (i, output) in outputs.iter().enumerate() {
                let y = start + status_height + i as f32 * row_height;
                if y + row_height <= self.list_top || y >= h - pad {
                    continue;
                }
                let r = (pad, y, inner, 41.0 * s);
                let _ = self.shape(
                    &list,
                    r,
                    14.0 * s,
                    if output.selected { 55 } else { 27 },
                    WHITE,
                );
                self.symbol(
                    &list,
                    Sym::Headphones,
                    (pad + 12.0 * s, y + 11.0 * s, 19.0 * s, 19.0 * s),
                );
                self.text(
                    &list,
                    &output.name,
                    13.0,
                    550,
                    WHITE,
                    (pad + 41.0 * s, y + 10.0 * s, inner - 78.0 * s, 24.0 * s),
                );
                if output.selected {
                    self.symbol(
                        &list,
                        Sym::Check,
                        (w - pad - 30.0 * s, y + 12.0 * s, 17.0 * s, 17.0 * s),
                    );
                }
                let first = y.max(self.list_top);
                let last = (y + r.3).min(h - pad);
                if last > first {
                    self.actions.push((
                        (pad, first, inner, last - first),
                        Action::SelectOutput(output.id.clone()),
                    ));
                }
            }
        } else {
            for (i, session) in sessions.iter().enumerate() {
                let y = start + i as f32 * row_height;
                if y + row_height <= self.list_top || y >= h - pad {
                    continue;
                }
                let _ = self.shape(&list, (pad, y, inner, 56.0 * s), 16.0 * s, 17, WHITE);
                let icon = (pad + 8.0 * s, y + 11.0 * s, 34.0 * s, 34.0 * s);
                let _ = self.shape(&list, icon, 11.0 * s, 32, WHITE);
                let surface = session.image.as_ref().and_then(|path| {
                    self.icons
                        .entry(path.clone())
                        .or_insert_with(|| {
                            let bitmap = icons::load(path, 48)?;
                            self.gfx
                                .surface_from_bgra(bitmap.w, bitmap.h, &bitmap.bgra)
                                .ok()
                        })
                        .clone()
                });
                if let Some(surface) = surface {
                    self.image(
                        &list,
                        &surface,
                        (icon.0 + 5.0 * s, icon.1 + 5.0 * s, 24.0 * s, 24.0 * s),
                    );
                } else {
                    self.symbol(
                        &list,
                        Sym::Grid,
                        (icon.0 + 7.0 * s, icon.1 + 7.0 * s, 20.0 * s, 20.0 * s),
                    );
                }
                self.text(
                    &list,
                    &session.name,
                    13.0,
                    600,
                    WHITE,
                    (pad + 52.0 * s, y + 5.0 * s, inner - 114.0 * s, 22.0 * s),
                );
                let volume = format!("{}%", (session.level * 100.0).round() as u32);
                self.text(
                    &list,
                    &volume,
                    11.0,
                    500,
                    DIM,
                    (w - pad - 51.0 * s, y + 6.0 * s, 42.0 * s, 20.0 * s),
                );
                let mute = (w - pad - 41.0 * s, y + 23.0 * s, 30.0 * s, 30.0 * s);
                let target = VolumeTarget::App(session.pid);
                self.button(
                    &list,
                    if session.muted {
                        Sym::SpeakerMute
                    } else {
                        Sym::SpeakerWave
                    },
                    mute,
                );
                let first = mute.1.max(self.list_top);
                let last = (mute.1 + mute.3).min(h - pad);
                if last > first {
                    self.actions
                        .push(((mute.0, first, mute.2, last - first), Action::Mute(target)));
                }
                self.slider(
                    &list,
                    target,
                    (pad + 52.0 * s, y + 23.0 * s, inner - 105.0 * s, 30.0 * s),
                    session.level,
                );
            }
        }
        if rows == 0 {
            let key = if self.snapshot.is_none() {
                "Loading…"
            } else if self.show_outputs {
                "No output devices"
            } else {
                "No apps are playing sound"
            };
            self.text(
                &list,
                prefs::tr(key),
                13.0,
                500,
                DIM,
                (
                    pad + 8.0 * s,
                    start + status_height + 9.0 * s,
                    inner - 16.0 * s,
                    25.0 * s,
                ),
            );
        }
    }

    fn set_slider(&mut self, index: usize, x: f32) {
        let slider = &self.sliders[index];
        let edge = cc::KNOB.0 * self.scale / 2.0;
        let dx = x - slider.track.0;
        let level = if dx <= edge {
            0.0
        } else if dx >= slider.track.2 - edge {
            1.0
        } else {
            dx / slider.track.2
        };
        cc::place_slider(&slider.fill, &slider.thumb, slider.track, level, self.scale);
        match slider.target {
            VolumeTarget::Device => {
                self.master.level = level;
                if level > 0.0 {
                    self.master.muted = false;
                }
                services::set_volume(level);
            }
            VolumeTarget::App(pid) => {
                if let Some(mixer) = &self.mixer {
                    let _ = mixer
                        .commands
                        .send(audio::MixerCmd::SetLevel { pid, level });
                }
                if let Some(session) = self
                    .snapshot
                    .as_mut()
                    .and_then(|snap| snap.sessions.iter_mut().find(|s| s.pid == pid))
                {
                    session.level = level;
                    if level > 0.0 {
                        session.muted = false;
                    }
                }
            }
        }
    }

    fn end_drag(&mut self) -> bool {
        if let Some(index) = self.active.take() {
            cc::raindrop(&self.comp, &self.sliders[index].thumb, false);
            return true;
        }
        false
    }

    fn click(&mut self, x: f32, y: f32) -> bool {
        if self.closing {
            return false;
        }
        if let Some((_, action)) = self.actions.iter().find(|(r, _)| hit(*r, x, y)) {
            match action {
                Action::Back if !self.show_outputs => return true,
                Action::Back => {
                    self.show_outputs = false;
                    self.scroll = 0.0;
                }
                Action::Outputs => {
                    self.show_outputs = !self.show_outputs;
                    self.scroll = 0.0;
                }
                Action::SelectOutput(id) => {
                    if self.pending_output.is_some() {
                        return false;
                    }
                    if let Some(mixer) = &self.mixer {
                        if mixer
                            .commands
                            .send(audio::MixerCmd::SetOutput(id.clone()))
                            .is_ok()
                        {
                            self.pending_output = Some(id.clone());
                        }
                    }
                }
                Action::Mute(VolumeTarget::Device) => {
                    services::toggle_mute();
                    self.master.muted = !self.master.muted;
                }
                Action::Mute(VolumeTarget::App(pid)) => {
                    if let Some(session) = self
                        .snapshot
                        .as_mut()
                        .and_then(|snap| snap.sessions.iter_mut().find(|s| s.pid == *pid))
                    {
                        session.muted = !session.muted;
                        if let Some(mixer) = &self.mixer {
                            let _ = mixer.commands.send(audio::MixerCmd::SetMuted {
                                pid: *pid,
                                muted: session.muted,
                            });
                        }
                    }
                }
            }
            self.render();
        } else if let Some(index) = self.sliders.iter().position(|slider| {
            hit(slider.track, x, y)
                && (slider.target == VolumeTarget::Device
                    || (y >= self.list_top && y < self.popup.rect.3 as f32 - PAD * self.scale))
        }) {
            self.active = Some(index);
            cc::raindrop(&self.comp, &self.sliders[index].thumb, true);
            self.set_slider(index, x);
        }
        false
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(result) = crate::touch::handle_message(hwnd, msg, wp, lp, proc, false) {
        return result;
    }
    match msg {
        WM_SOUND_CLOSE | WM_DISPLAYCHANGE => close(false),
        WM_TIMER if wp.0 == CLOSE_TIMER => finish_close(hwnd),
        WM_SOUND_UPDATE => {
            with(|s| {
                if s.active.is_some() {
                    return;
                }
                let Some(snapshot) = s.mixer.as_ref().and_then(|m| m.snapshots.try_iter().last())
                else {
                    return;
                };
                if let Some(id) = &s.pending_output {
                    if snapshot.switch_failed {
                        s.pending_output = None;
                    } else if snapshot
                        .outputs
                        .iter()
                        .any(|output| &output.id == id && output.selected)
                    {
                        s.pending_output = None;
                        s.show_outputs = false;
                        s.scroll = 0.0;
                    }
                }
                let master = audio::latest();
                if s.snapshot.as_ref() != Some(&snapshot) || s.master != master {
                    s.snapshot = Some(snapshot);
                    s.master = master;
                    s.render();
                }
            });
        }
        WM_LBUTTONDOWN => {
            let (x, y) = (lp.0 as i16 as f32, (lp.0 >> 16) as i16 as f32);
            let back = with(|s| s.click(x, y)).unwrap_or(false);
            if back {
                close(true);
            } else if with(|s| s.active.is_some()).unwrap_or(false) {
                let _ = SetCapture(hwnd);
            }
        }
        WM_MOUSEMOVE => {
            with(|s| {
                if let Some(index) = s.active {
                    s.set_slider(index, lp.0 as i16 as f32);
                }
            });
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            with(|s| {
                if s.end_drag() {
                    s.render();
                }
            });
            if msg == WM_LBUTTONUP {
                let _ = ReleaseCapture();
            }
        }
        WM_MOUSEWHEEL => {
            with(|s| {
                if s.active.is_some() || s.closing {
                    return;
                }
                let delta = (wp.0 >> 16) as i16 as f32 / -120.0 * 56.0 * s.scale;
                let next = (s.scroll + delta).clamp(0.0, s.scroll_limit);
                if next != s.scroll {
                    s.scroll = next;
                    s.render();
                }
            });
        }
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => close(false),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::{content_height, scroll_offset, APP_LIST_TOP, APP_ROW, PAD};

    #[test]
    fn popup_touches_menu_bar_on_primary_and_secondary_displays() {
        use super::panel_top;
        assert_eq!(panel_top(0, 26, 26, 1080), 26);
        assert_eq!(panel_top(-900, 30, -870, 0), -870);
        assert_eq!(panel_top(0, 26, 40, 1080), 40);
        assert_eq!(panel_top(0, 0, 0, 1080), 0);
    }

    #[test]
    fn two_app_rows_fit_without_an_empty_tail() {
        assert_eq!(APP_LIST_TOP + content_height(2, APP_ROW, 0.0) + PAD, 349.0);
        assert_eq!(content_height(0, APP_ROW, 0.0), 38.0);
    }

    #[test]
    fn scroll_is_clamped_to_available_session_rows() {
        assert_eq!(scroll_offset(0.0, 50.0, 500.0, 200.0), 50.0);
        assert_eq!(scroll_offset(250.0, 100.0, 500.0, 200.0), 300.0);
        assert_eq!(scroll_offset(0.0, 100.0, 120.0, 200.0), 0.0);
    }
}
