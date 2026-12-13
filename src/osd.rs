//! Toast-style feedback shown when a remap or status event fires.
//!
//! A layered, click-through, non-activating window: it never takes focus and
//! never intercepts clicks. Supports configurable hold duration, peak opacity,
//! and animation style (`Fade`, `SlideFade`, `Instant`).

use std::sync::{Mutex, OnceLock};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, InvalidateRect, SelectObject, SetBkMode, SetTextColor, SetWindowRgn, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CALCRECT, DT_CENTER, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, FF_DONTCARE, FW_NORMAL, HGDIOBJ, OUT_DEFAULT_PRECIS,
    TRANSPARENT,
};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, KillTimer, RegisterClassW,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, SystemParametersInfoW,
    HWND_TOPMOST, LWA_ALPHA, SPI_GETWORKAREA, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_NOSIZE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_ERASEBKGND, WM_PAINT,
    WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::config::{OsdAnimation, OsdConfig};

const TIMER_TICK: usize = 0x4D01;
const TICK_MS: u32 = 20;
const FADE_IN_MS: u32 = 140;
const FADE_OUT_MS: u32 = 380;

fn background() -> COLORREF {
    COLORREF(0x0026_2626)
}

fn foreground() -> COLORREF {
    COLORREF(0x00F5_F5F5)
}

struct Osd {
    window: HWND,
    font: windows::Win32::Graphics::Gdi::HFONT,
    brush: windows::Win32::Graphics::Gdi::HBRUSH,
    text: String,
    peak_alpha: u8,
    alpha: u8,
    animation: OsdAnimation,
    target_x: i32,
    target_y: i32,
    slide_offset: i32,
    elapsed_ms: u32,
    hold_ms: u32,
    visible: bool,
}

unsafe impl Send for Osd {}

static OSD: OnceLock<Mutex<Option<Osd>>> = OnceLock::new();

fn state() -> &'static Mutex<Option<Osd>> {
    OSD.get_or_init(|| Mutex::new(None))
}

/// Show `text` according to `config` (duration, opacity, animation).
/// Must be called from the shell thread that owns the tray window.
pub fn show(text: &str, config: &OsdConfig) {
    let mut guard = match state().lock() {
        Ok(guard) => guard,
        Err(_) => return,
    };

    if guard.is_none() {
        match create() {
            Some(osd) => *guard = Some(osd),
            None => return,
        }
    }

    let Some(osd) = guard.as_mut() else {
        return;
    };

    let scale = dpi_scale();
    let line_count = text.lines().count().max(1);
    let max_units: f32 = text
        .lines()
        .map(|line| {
            line.chars()
                .map(|character| if character.is_ascii() { 1.0 } else { 2.0 })
                .sum::<f32>()
        })
        .fold(0.0, f32::max);
    let min_width = if line_count > 1 { 240.0 } else { 220.0 } * scale;
    let width = ((max_units * 8.5 + 56.0) * scale).clamp(min_width, 620.0 * scale) as i32;
    let height = if line_count > 1 {
        ((24.0 + line_count as f32 * 22.0) * scale) as i32
    } else {
        (52.0 * scale) as i32
    };

    let mut work_area = RECT::default();
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work_area as *mut _ as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }

    let x = work_area.left + ((work_area.right - work_area.left) - width) / 2;
    let y = work_area.bottom - height - (28.0 * scale) as i32;

    let peak_alpha = ((config.opacity_percent.clamp(20, 100) as u32) * 255 / 100) as u8;
    let slide_offset = (16.0 * scale).round() as i32;

    osd.text = text.to_string();
    osd.peak_alpha = peak_alpha;
    osd.animation = config.animation;
    osd.target_x = x;
    osd.target_y = y;
    osd.slide_offset = slide_offset;
    osd.elapsed_ms = 0;
    osd.hold_ms = config.duration_ms.max(TICK_MS);
    osd.visible = true;

    let (init_y, init_alpha) = match config.animation {
        OsdAnimation::Instant => (y, peak_alpha),
        OsdAnimation::Fade => (y, (peak_alpha / 4).max(16)),
        OsdAnimation::SlideFade => (y + slide_offset, (peak_alpha / 4).max(16)),
    };
    osd.alpha = init_alpha;

    unsafe {
        let _ = SetWindowPos(
            osd.window,
            Some(HWND_TOPMOST),
            x,
            init_y,
            width,
            height,
            SWP_NOACTIVATE,
        );

        let region = CreateRoundRectRgn(
            0,
            0,
            width + 1,
            height + 1,
            (14.0 * scale) as i32,
            (14.0 * scale) as i32,
        );
        SetWindowRgn(osd.window, Some(region), true);

        let _ = SetLayeredWindowAttributes(osd.window, COLORREF(0), init_alpha, LWA_ALPHA);
        let _ = ShowWindow(osd.window, SW_SHOWNOACTIVATE);
        let _ = InvalidateRect(Some(osd.window), None, true);
        SetTimer(Some(osd.window), TIMER_TICK, TICK_MS, None);
    }
}

fn dpi_scale() -> f32 {
    let dpi = unsafe { GetDpiForSystem() };
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

fn create() -> Option<Osd> {
    unsafe {
        let class_name = crate::win::wide("MP14Tools.Osd");
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: crate::win::module_instance(),
            lpszClassName: crate::win::pcw(&class_name),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            crate::log::line("osd: RegisterClassW failed");
            return None;
        }

        let window = match CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            crate::win::pcw(&class_name),
            crate::win::pcw(&class_name),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(crate::win::module_instance()),
            None,
        ) {
            Ok(window) => window,
            Err(error) => {
                crate::log::line(&format!("osd: CreateWindowExW failed: {error}"));
                return None;
            }
        };

        let face = crate::win::wide("Microsoft YaHei UI");
        let font = CreateFontW(
            -((16.0 * dpi_scale()) as i32),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 as u32) | (FF_DONTCARE.0 as u32),
            PCWSTR(face.as_ptr()),
        );

        Some(Osd {
            window,
            font,
            brush: CreateSolidBrush(background()),
            text: String::new(),
            peak_alpha: 217,
            alpha: 217,
            animation: OsdAnimation::Fade,
            target_x: 0,
            target_y: 0,
            slide_offset: 16,
            elapsed_ms: 0,
            hold_ms: crate::config::OSD_HOLD_DEFAULT_MS,
            visible: false,
        })
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_PAINT => {
            paint(window);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER => {
            on_timer(wparam.0);
            LRESULT(0)
        }
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}

unsafe fn paint(window: HWND) {
    let mut paint_struct = Default::default();
    let device = BeginPaint(window, &mut paint_struct);

    let mut client = RECT::default();
    let _ = GetClientRect(window, &mut client);

    if let Ok(guard) = state().lock() {
        if let Some(osd) = guard.as_ref() {
            FillRect(device, &client, osd.brush);
            SetBkMode(device, TRANSPARENT);
            SetTextColor(device, foreground());

            let previous = SelectObject(device, HGDIOBJ(osd.font.0));
            let mut text: Vec<u16> = osd.text.encode_utf16().collect();
            if osd.text.contains('\n') {
                let mut measure = client;
                let text_h = DrawTextW(
                    device,
                    &mut text,
                    &mut measure,
                    DT_CENTER | DT_NOPREFIX | DT_WORDBREAK | DT_CALCRECT,
                );
                let client_h = client.bottom - client.top;
                let top_pad = ((client_h - text_h) / 2).max(0);
                let mut bounds = RECT {
                    left: client.left + 8,
                    top: client.top + top_pad,
                    right: client.right - 8,
                    bottom: client.bottom,
                };
                DrawTextW(
                    device,
                    &mut text,
                    &mut bounds,
                    DT_CENTER | DT_NOPREFIX | DT_WORDBREAK,
                );
            } else {
                let mut bounds = client;
                DrawTextW(
                    device,
                    &mut text,
                    &mut bounds,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
            SelectObject(device, previous);
        }
    }

    let _ = EndPaint(window, &paint_struct);
}

unsafe fn on_timer(identifier: usize) {
    if identifier != TIMER_TICK {
        return;
    }

    let Ok(mut guard) = state().lock() else {
        return;
    };
    let Some(osd) = guard.as_mut() else {
        return;
    };

    if !osd.visible {
        let _ = KillTimer(Some(osd.window), TIMER_TICK);
        return;
    }

    osd.elapsed_ms = osd.elapsed_ms.saturating_add(TICK_MS);

    match osd.animation {
        OsdAnimation::Instant => {
            if osd.elapsed_ms >= osd.hold_ms {
                hide_osd(osd);
            }
        }
        OsdAnimation::Fade | OsdAnimation::SlideFade => {
            let fade_in = if osd.hold_ms > FADE_IN_MS * 2 {
                FADE_IN_MS
            } else {
                osd.hold_ms / 3
            };
            let is_slide = osd.animation == OsdAnimation::SlideFade;

            if osd.elapsed_ms < fade_in && fade_in > 0 {
                let t = (osd.elapsed_ms as f32 / fade_in as f32).clamp(0.0, 1.0);
                let ease = 1.0 - (1.0 - t) * (1.0 - t);
                let alpha = ((osd.peak_alpha as f32) * ease).round() as u8;
                osd.alpha = alpha;
                let _ = SetLayeredWindowAttributes(osd.window, COLORREF(0), alpha, LWA_ALPHA);
                if is_slide {
                    let y = osd.target_y + ((osd.slide_offset as f32) * (1.0 - ease)).round() as i32;
                    let _ = SetWindowPos(
                        osd.window,
                        None,
                        osd.target_x,
                        y,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            } else if osd.elapsed_ms < osd.hold_ms {
                if osd.alpha != osd.peak_alpha {
                    osd.alpha = osd.peak_alpha;
                    let _ =
                        SetLayeredWindowAttributes(osd.window, COLORREF(0), osd.peak_alpha, LWA_ALPHA);
                    if is_slide {
                        let _ = SetWindowPos(
                            osd.window,
                            None,
                            osd.target_x,
                            osd.target_y,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
            } else {
                let faded = osd.elapsed_ms - osd.hold_ms;
                if faded >= FADE_OUT_MS {
                    hide_osd(osd);
                } else {
                    let t = (faded as f32 / FADE_OUT_MS as f32).clamp(0.0, 1.0);
                    let remain = 1.0 - t;
                    let alpha = ((osd.peak_alpha as f32) * remain).round() as u8;
                    if alpha == 0 {
                        hide_osd(osd);
                    } else {
                        osd.alpha = alpha;
                        let _ =
                            SetLayeredWindowAttributes(osd.window, COLORREF(0), alpha, LWA_ALPHA);
                        if is_slide {
                            let y = osd.target_y + ((osd.slide_offset as f32) * t).round() as i32;
                            let _ = SetWindowPos(
                                osd.window,
                                None,
                                osd.target_x,
                                y,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                            );
                        }
                    }
                }
            }
        }
    }
}

unsafe fn hide_osd(osd: &mut Osd) {
    let _ = KillTimer(Some(osd.window), TIMER_TICK);
    let _ = SetLayeredWindowAttributes(osd.window, COLORREF(0), 0, LWA_ALPHA);
    let _ = ShowWindow(osd.window, SW_HIDE);
    osd.alpha = 0;
    osd.visible = false;
}

pub fn dispose() {
    if let Ok(mut guard) = state().lock() {
        if let Some(osd) = guard.take() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(osd.font.0));
                let _ = DeleteObject(HGDIOBJ(osd.brush.0));
            }
        }
    }
}
