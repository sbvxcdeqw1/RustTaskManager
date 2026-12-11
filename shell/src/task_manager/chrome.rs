use std::{io, ptr::null};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HDC, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
    ScreenToClient,
};
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{PCWSTR, w};

use super::theme::{self, Fonts};

pub const MINIMIZE: usize = 11;
pub const MAXIMIZE: usize = 12;
pub const CLOSE: usize = 13;
pub const BUTTONS: [(usize, PCWSTR); 3] = [
    (MINIMIZE, w!("Свернуть")),
    (MAXIMIZE, w!("Развернуть")),
    (CLOSE, w!("Закрыть")),
];
pub const BUTTON_WIDTH: i32 = 31;
pub const BUTTON_HEIGHT: i32 = 30;
pub const BUTTON_GAP: i32 = 3;
pub const DRAG_HEIGHT: i32 = 55;

pub fn layout_client(window: HWND, lparam: LPARAM) {
    if lparam == 0 || unsafe { IsZoomed(window) } == 0 {
        return;
    }
    // Both forms of WM_NCCALCSIZE start with the proposed client rectangle.
    unsafe {
        let client = &mut *(lparam as *mut RECT);
        let monitor = MonitorFromRect(client, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info) != 0 {
            *client = info.rcWork;
        }
    }
}

pub fn hit_test(window: HWND, lparam: LPARAM, title: HWND) -> LRESULT {
    let mut point = POINT {
        x: lparam as i16 as i32,
        y: (lparam >> 16) as i16 as i32,
    };
    unsafe {
        let dpi = GetDpiForWindow(window).max(96);
        let mut outer = RECT::default();
        if GetWindowRect(window, &mut outer) == 0 {
            return HTCLIENT as LRESULT;
        }
        if IsZoomed(window) == 0 {
            let padding = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
            let border_x = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + padding;
            let border_y = GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + padding;
            let horizontal = if point.x < outer.left + border_x {
                -1
            } else if point.x >= outer.right - border_x {
                1
            } else {
                0
            };
            let vertical = if point.y < outer.top + border_y {
                -1
            } else if point.y >= outer.bottom - border_y {
                1
            } else {
                0
            };
            let resize = match (horizontal, vertical) {
                (-1, -1) => HTTOPLEFT,
                (0, -1) => HTTOP,
                (1, -1) => HTTOPRIGHT,
                (-1, 0) => HTLEFT,
                (1, 0) => HTRIGHT,
                (-1, 1) => HTBOTTOMLEFT,
                (0, 1) => HTBOTTOM,
                (1, 1) => HTBOTTOMRIGHT,
                _ => HTCLIENT,
            };
            if resize != HTCLIENT {
                return resize as LRESULT;
            }
        }
        if ScreenToClient(window, &mut point) != 0
            && (0..((DRAG_HEIGHT * dpi as i32 + 48) / 96)).contains(&point.y)
        {
            let child = ChildWindowFromPointEx(window, point, CWP_SKIPINVISIBLE);
            if child.is_null() || child == window || child == title {
                return HTCAPTION as LRESULT;
            }
        }
    }
    HTCLIENT as LRESULT
}

pub fn toggle_maximized(window: HWND) {
    unsafe {
        let show = if IsZoomed(window) != 0 {
            SW_RESTORE
        } else {
            SW_MAXIMIZE
        };
        ShowWindow(window, show);
    }
}

pub fn track_button_hover(window: HWND) -> io::Result<()> {
    if unsafe { SetWindowSubclass(window, Some(button_subclass), 1, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn button_is_hot(window: HWND) -> bool {
    unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) != 0 }
}

unsafe extern "system" fn button_subclass(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    unsafe {
        match message {
            WM_MOUSEMOVE if !button_is_hot(window) => {
                let mut tracking = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: window,
                    dwHoverTime: 0,
                };
                if TrackMouseEvent(&mut tracking) != 0 {
                    SetWindowLongPtrW(window, GWLP_USERDATA, 1);
                    InvalidateRect(window, null(), 0);
                }
            }
            WM_MOUSELEAVE => {
                SetWindowLongPtrW(window, GWLP_USERDATA, 0);
                InvalidateRect(window, null(), 0);
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(window, Some(button_subclass), id);
            }
            _ => {}
        }
        DefSubclassProc(window, message, wparam, lparam)
    }
}

pub struct ButtonState {
    pub pressed: bool,
    pub hot: bool,
    pub maximized: bool,
}

pub fn paint_button(dc: HDC, fonts: &Fonts, rect: RECT, command: usize, state: ButtonState) {
    theme::fill(dc, rect, theme::WINDOW);
    if state.pressed || state.hot {
        let background = if command == CLOSE {
            0x0044_344f
        } else {
            theme::SELECTED
        };
        theme::rounded(dc, rect, fonts.px(7), background);
    }
    let half = fonts.px(5).max(3);
    let x = (rect.left + rect.right) / 2;
    let y = (rect.top + rect.bottom) / 2;
    let stroke = |coordinates: &[(i32, i32)]| {
        let points: Vec<_> = coordinates
            .iter()
            .map(|&(dx, dy)| POINT {
                x: x + dx,
                y: y + dy,
            })
            .collect();
        theme::stroke(dc, &points, theme::TEXT, fonts.px(1).max(1));
    };
    match command {
        MINIMIZE => stroke(&[(-half, 0), (half, 0)]),
        MAXIMIZE if state.maximized => {
            let offset = fonts.px(2).max(1);
            stroke(&[
                (-half + offset, -half - offset),
                (half + offset, -half - offset),
                (half + offset, half - offset),
                (half, half - offset),
            ]);
            stroke(&[
                (-half, -half),
                (half, -half),
                (half, half),
                (-half, half),
                (-half, -half),
            ]);
        }
        MAXIMIZE => stroke(&[
            (-half, -half),
            (half, -half),
            (half, half),
            (-half, half),
            (-half, -half),
        ]),
        CLOSE => {
            let width = fonts.px(1).max(1);
            for offset in -half..=half {
                for dy in [offset, -offset] {
                    let left = x + offset - width / 2;
                    let top = y + dy - width / 2;
                    theme::fill(
                        dc,
                        RECT {
                            left,
                            top,
                            right: left + width,
                            bottom: top + width,
                        },
                        theme::TEXT,
                    );
                }
            }
        }
        _ => {}
    }
}
