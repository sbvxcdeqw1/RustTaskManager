use std::cell::Cell;
use std::io;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    LVIR_BOUNDS, LVM_GETHEADER, LVM_GETITEMRECT, LVM_GETTOPINDEX, LVM_SCROLL,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

use super::theme;

pub const CONTROL: usize = 7;
const HORIZONTAL: usize = 14;

thread_local! {
    static GRAB: Cell<Option<i32>> = const { Cell::new(None) };
}

pub fn create(parent: HWND, table: HWND) -> io::Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(null());
        let class = w!("RustExplorer.ProcessScroll");
        if RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: class,
            ..Default::default()
        }) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let create = |id, style| {
            let window = CreateWindowExW(
                0,
                class,
                w!(""),
                WS_CHILD | WS_CLIPSIBLINGS | style,
                0,
                0,
                0,
                0,
                parent,
                id as HMENU,
                instance,
                null(),
            );
            if window.is_null() {
                return Err(io::Error::last_os_error());
            }
            SetWindowLongPtrW(window, GWLP_USERDATA, table as isize);
            Ok(window)
        };
        let vertical = create(CONTROL, WS_VISIBLE)?;
        create(HORIZONTAL, 0)?;
        Ok(vertical)
    }
}

pub fn gutter(table: HWND) -> i32 {
    unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, GetDpiForWindow(table).max(96)) }
        .max(scale(table, 12))
}

pub fn layout(table: HWND) {
    unsafe {
        let parent = GetParent(table);
        let vertical = GetDlgItem(parent, CONTROL as i32);
        let horizontal = GetDlgItem(parent, HORIZONTAL as i32);
        let mut area = RECT::default();
        if vertical.is_null() || horizontal.is_null() || GetWindowRect(table, &mut area) == 0 {
            return;
        }
        let gutter = gutter(table);
        let width = area.right - area.left - gutter;
        let height = area.bottom - area.top;
        if width <= 0 || height <= 0 {
            return;
        }
        let client_bottom = bounds(table).bottom.clamp(0, height);
        let has_horizontal = IsWindowVisible(table) != 0
            && GetWindowLongPtrW(table, GWL_STYLE) & WS_HSCROLL as isize != 0
            && client_bottom < height;
        let clipped_height = if has_horizontal {
            client_bottom
        } else {
            height
        };
        let mut current = RECT::default();
        // Keep the native ranges and clip both native scrollbars.
        if GetWindowRgnBox(table, &mut current) == 0
            || current.right != width
            || current.bottom != clipped_height
        {
            let region = CreateRectRgn(0, 0, width, clipped_height);
            if !region.is_null() && SetWindowRgn(table, region, 1) == 0 {
                DeleteObject(region);
            }
        }
        let mut origin = POINT {
            x: area.left,
            y: area.top,
        };
        ScreenToClient(parent, &mut origin);
        let header = SendMessageW(table, LVM_GETHEADER, 0, 0) as HWND;
        let header_height = bounds(header).bottom.clamp(0, height - 1);
        SetWindowPos(
            vertical,
            HWND_TOP,
            origin.x + width,
            origin.y + header_height,
            gutter,
            height - header_height,
            SWP_NOACTIVATE,
        );
        if has_horizontal {
            SetWindowPos(
                horizontal,
                HWND_TOP,
                origin.x,
                origin.y + client_bottom,
                width,
                height - client_bottom,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        } else {
            ShowWindow(horizontal, SW_HIDE);
        }
        sync(table);
    }
}

pub fn sync(table: HWND) {
    unsafe {
        let parent = GetParent(table);
        for id in [CONTROL, HORIZONTAL] {
            let rail = GetDlgItem(parent, id as i32);
            if !rail.is_null() && IsWindowVisible(rail) != 0 {
                InvalidateRect(rail, null(), 0);
            }
        }
    }
}

#[derive(Debug)]
struct Thumb {
    track_top: i32,
    travel: i32,
    height: i32,
    top: i32,
    first: i32,
    steps: i32,
}

impl Thumb {
    fn new(
        top: i32,
        bottom: i32,
        first: i32,
        last: i32,
        page: u32,
        position: i32,
        minimum: i32,
    ) -> Option<Self> {
        let span = bottom.checked_sub(top)?;
        let count = i64::from(last) - i64::from(first) + 1;
        if span < 2 || page == 0 || count <= i64::from(page) {
            return None;
        }
        let steps = i32::try_from(count - i64::from(page)).ok()?;
        let height = ((i64::from(span) * i64::from(page)) / count) as i32;
        let height = height.clamp(minimum.min(span - 1).max(1), span - 1);
        let travel = span - height;
        let offset = position.saturating_sub(first).clamp(0, steps);
        let thumb_top = top
            + ((i64::from(offset) * i64::from(travel) + i64::from(steps / 2)) / i64::from(steps))
                as i32;
        Some(Self {
            track_top: top,
            travel,
            height,
            top: thumb_top,
            first,
            steps,
        })
    }

    fn position(&self, top: i32) -> i32 {
        let offset = top.saturating_sub(self.track_top).clamp(0, self.travel);
        self.first
            + ((i64::from(offset) * i64::from(self.steps) + i64::from(self.travel / 2))
                / i64::from(self.travel)) as i32
    }
}

fn bounds(window: HWND) -> RECT {
    let mut rect = RECT::default();
    unsafe {
        GetClientRect(window, &mut rect);
    }
    rect
}

fn scale(window: HWND, value: i32) -> i32 {
    (value * unsafe { GetDpiForWindow(window) }.max(96) as i32 + 48) / 96
}

fn scroll_info(table: HWND, horizontal: bool) -> Option<SCROLLINFO> {
    let mut info = SCROLLINFO {
        cbSize: size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
        ..Default::default()
    };
    let bar = if horizontal { SB_HORZ } else { SB_VERT };
    (unsafe { GetScrollInfo(table, bar, &mut info) } != 0).then_some(info)
}

fn geometry(rail: HWND, table: HWND, horizontal: bool) -> (RECT, Option<Thumb>) {
    let rect = bounds(rail);
    let extent = if horizontal { rect.right } else { rect.bottom };
    let inset = scale(rail, 3);
    let thumb = scroll_info(table, horizontal).and_then(|info| {
        Thumb::new(
            inset,
            extent - inset,
            info.nMin,
            info.nMax,
            info.nPage,
            info.nPos,
            scale(rail, 27),
        )
    });
    (rect, thumb)
}

fn paint(rail: HWND, table: HWND, dc: HDC, horizontal: bool) {
    let (rect, thumb) = geometry(rail, table, horizontal);
    theme::fill(dc, rect, theme::SURFACE);
    if let Some(thumb) = thumb {
        let width = scale(rail, 5).max(2);
        let thumb_bounds = if horizontal {
            let top = (rect.bottom - width) / 2;
            RECT {
                left: thumb.top,
                right: thumb.top + thumb.height,
                top,
                bottom: top + width,
            }
        } else {
            let left = (rect.right - width) / 2;
            RECT {
                left,
                right: left + width,
                top: thumb.top,
                bottom: thumb.top + thumb.height,
            }
        };
        theme::rounded(
            dc,
            thumb_bounds,
            width,
            if GRAB.get().is_some() {
                0x008c_7760
            } else {
                0x006a_5847
            },
        );
    }
}

fn move_to(table: HWND, position: i32, horizontal: bool) {
    unsafe {
        if horizontal {
            if let Some(info) = scroll_info(table, true) {
                let distance = position.saturating_sub(info.nPos);
                if distance != 0 {
                    SendMessageW(table, LVM_SCROLL, distance as isize as WPARAM, 0);
                }
            }
            return;
        }
        let current = SendMessageW(table, LVM_GETTOPINDEX, 0, 0) as i32;
        if current == position || current < 0 {
            return;
        }
        let mut row = RECT {
            left: LVIR_BOUNDS as i32,
            ..Default::default()
        };
        if SendMessageW(
            table,
            LVM_GETITEMRECT,
            current as usize,
            (&raw mut row) as LPARAM,
        ) != 0
        {
            let distance = position
                .saturating_sub(current)
                .saturating_mul(row.bottom - row.top);
            SendMessageW(table, LVM_SCROLL, 0, distance as LPARAM);
        }
    }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let table = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as HWND;
    if table.is_null() {
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }
    let horizontal = unsafe { GetDlgCtrlID(window) } == HORIZONTAL as i32;
    let coordinate = if horizontal {
        lparam as i16
    } else {
        (lparam >> 16) as i16
    } as i32;
    match message {
        WM_ERASEBKGND => return 1,
        WM_PAINT => unsafe {
            let mut paint_info = PAINTSTRUCT::default();
            let dc = BeginPaint(window, &mut paint_info);
            paint(window, table, dc, horizontal);
            EndPaint(window, &paint_info);
        },
        WM_PRINTCLIENT => paint(window, table, wparam as HDC, horizontal),
        WM_LBUTTONDOWN => {
            if let Some(thumb) = geometry(window, table, horizontal)
                .1
                .filter(|thumb| coordinate >= thumb.track_top)
            {
                let grab = if (thumb.top..thumb.top + thumb.height).contains(&coordinate) {
                    coordinate - thumb.top
                } else {
                    thumb.height / 2
                };
                GRAB.set(Some(grab));
                unsafe {
                    SetCapture(window);
                }
                move_to(table, thumb.position(coordinate - grab), horizontal);
                sync(table);
            }
        }
        WM_MOUSEMOVE => {
            if let Some(grab) = GRAB.get()
                && let Some(thumb) = geometry(window, table, horizontal).1
            {
                move_to(table, thumb.position(coordinate - grab), horizontal);
            }
        }
        WM_LBUTTONUP | WM_CANCELMODE => {
            GRAB.set(None);
            unsafe {
                if GetCapture() == window {
                    ReleaseCapture();
                }
            }
            sync(table);
        }
        WM_CAPTURECHANGED => {
            GRAB.set(None);
            sync(table);
        }
        WM_MOUSEWHEEL => unsafe {
            return SendMessageW(table, message, wparam, lparam);
        },
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    0
}

#[cfg(test)]
mod tests {
    use super::Thumb;

    #[test]
    fn maps_drag_to_first_and_last_page() {
        let thumb = Thumb::new(50, 550, 0, 199, 25, 100, 25).unwrap();
        assert_eq!(thumb.position(10), 0);
        assert_eq!(thumb.position(550), 175);
        assert!((thumb.position(thumb.top) - 100).abs() <= 1);
    }

    #[test]
    fn no_thumb_when_rows_fit() {
        assert!(Thumb::new(50, 550, 0, 8, 25, 0, 25).is_none());
    }
}
