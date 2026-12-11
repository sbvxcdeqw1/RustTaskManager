use windows_sys::Win32::Foundation::{POINT, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SPI_GETFONTSMOOTHING, SPI_GETFONTSMOOTHINGTYPE, SystemParametersInfoW,
};
use windows_sys::core::{PCWSTR, w};

pub const WINDOW: u32 = 0x001d_1713;
pub const BAR: u32 = 0x0024_1c17;
pub const SURFACE: u32 = 0x0021_1a14;
pub const SECTION: u32 = 0x002a_221b;
pub const RULE: u32 = 0x0038_2e25;
pub const TEXT: u32 = 0x00f6_ede7;
pub const MUTED: u32 = 0x00bb_aa99;
pub const ACCENT: u32 = 0x00c5_df65;
pub const SELECTED: u32 = 0x003f_3825;
pub const FOCUS: u32 = 0x0096_c45d;
pub const RAIL: i32 = 82;
pub const ROW_FONT_SIZE: i32 = 17;
pub const NAME_FACE: PCWSTR = w!("Segoe UI Semibold");

pub struct Fonts {
    pub normal: HFONT,
    pub name: HFONT,
    pub small: HFONT,
    pub strong: HFONT,
    pub title: HFONT,
    pub number: HFONT,
    pub dpi: i32,
}

impl Fonts {
    pub fn new(dpi: i32) -> Self {
        let px = |value: i32| (value * dpi + 48) / 96;
        let quality = if clear_type() {
            CLEARTYPE_NATURAL_QUALITY
        } else {
            u32::from(ANTIALIASED_QUALITY)
        };
        let font = |family: PCWSTR, size, weight| unsafe {
            CreateFontW(
                -px(size),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                quality,
                0,
                family,
            )
        };
        Self {
            normal: font(w!("Segoe UI"), ROW_FONT_SIZE, 400),
            name: font(NAME_FACE, ROW_FONT_SIZE, 400),
            small: font(w!("Segoe UI"), 14, 400),
            strong: font(w!("Segoe UI"), 17, 600),
            title: font(w!("Segoe UI"), 25, 600),
            number: font(w!("Segoe UI"), 16, 400),
            dpi,
        }
    }

    pub fn px(&self, value: i32) -> i32 {
        (value * self.dpi + 48) / 96
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for font in [
            self.normal,
            self.name,
            self.small,
            self.strong,
            self.title,
            self.number,
        ] {
            if !font.is_null() {
                unsafe {
                    DeleteObject(font);
                }
            }
        }
    }
}

pub fn clear_type() -> bool {
    const FE_FONTSMOOTHINGCLEARTYPE: u32 = 2;
    let (mut enabled, mut kind) = (0i32, 0u32);
    unsafe {
        SystemParametersInfoW(SPI_GETFONTSMOOTHING, 0, (&raw mut enabled).cast(), 0) != 0
            && enabled != 0
            && SystemParametersInfoW(SPI_GETFONTSMOOTHINGTYPE, 0, (&raw mut kind).cast(), 0) != 0
            && kind == FE_FONTSMOOTHINGCLEARTYPE
    }
}

pub fn text(dc: HDC, font: HFONT, value: &str, mut rect: RECT, color: u32, align: u32) {
    unsafe {
        let previous = if font.is_null() {
            SelectObject(dc, GetStockObject(DEFAULT_GUI_FONT))
        } else {
            SelectObject(dc, font)
        };
        let wide: Vec<u16> = value.encode_utf16().chain([0]).collect();
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, color);
        DrawTextW(
            dc,
            wide.as_ptr(),
            -1,
            &mut rect,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX | align,
        );
        SelectObject(dc, previous);
    }
}

pub fn text_width(dc: HDC, font: HFONT, value: &str) -> i32 {
    if dc.is_null() || font.is_null() {
        return 0;
    }
    let text: Vec<u16> = value.encode_utf16().collect();
    unsafe {
        let previous = SelectObject(dc, font);
        let mut size = SIZE::default();
        GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32, &mut size);
        SelectObject(dc, previous);
        size.cx
    }
}

pub fn fill(dc: HDC, rect: RECT, color: u32) {
    unsafe {
        SetDCBrushColor(dc, color);
        FillRect(dc, &rect, GetStockObject(DC_BRUSH));
    }
}

pub fn rounded(dc: HDC, rect: RECT, radius: i32, color: u32) {
    unsafe {
        let prior_brush = SelectObject(dc, GetStockObject(DC_BRUSH));
        let prior_pen = SelectObject(dc, GetStockObject(NULL_PEN));
        SetDCBrushColor(dc, color);
        RoundRect(
            dc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            radius,
            radius,
        );
        SelectObject(dc, prior_pen);
        SelectObject(dc, prior_brush);
    }
}

pub fn stroke(dc: HDC, points: &[POINT], color: u32, width: i32) {
    unsafe {
        let pen = CreatePen(PS_SOLID, width, color);
        if pen.is_null() {
            return;
        }
        let prior = SelectObject(dc, pen);
        Polyline(dc, points.as_ptr(), points.len() as i32);
        SelectObject(dc, prior);
        DeleteObject(pen);
    }
}

pub fn glyph(dc: HDC, fonts: &Fonts, index: usize, x: i32, y: i32, color: u32) {
    let segments: &[&[(i32, i32)]] = match index {
        0 => &[
            &[(2, 2), (9, 2), (9, 18), (2, 18), (2, 2)],
            &[(13, 2), (19, 2), (19, 9), (13, 9), (13, 2)],
            &[(13, 13), (19, 13), (19, 18), (13, 18), (13, 13)],
        ],
        1 => &[&[(1, 16), (5, 16), (9, 5), (13, 18), (16, 11), (20, 11)]],
        2 => &[
            &[
                (18, 7),
                (15, 3),
                (6, 3),
                (2, 7),
                (2, 15),
                (6, 19),
                (15, 19),
                (19, 15),
                (19, 8),
            ],
            &[(10, 6), (10, 11), (14, 13)],
        ],
        4 => &[
            &[(2, 4), (19, 4)],
            &[(2, 10), (19, 10)],
            &[(2, 16), (19, 16)],
            &[(7, 2), (7, 6)],
            &[(14, 8), (14, 12)],
            &[(9, 14), (9, 18)],
        ],
        _ => &[
            &[(3, 5), (18, 5), (18, 18), (3, 18), (3, 5)],
            &[(7, 11), (10, 8), (13, 11)],
            &[(10, 8), (10, 15)],
        ],
    };
    for segment in segments {
        let points: Vec<_> = segment
            .iter()
            .map(|&(dx, dy)| POINT {
                x: x + fonts.px(dx),
                y: y + fonts.px(dy),
            })
            .collect();
        stroke(dc, &points, color, fonts.px(2).max(1));
    }
}

pub fn outline(dc: HDC, rect: RECT) {
    unsafe {
        let brush = CreateSolidBrush(FOCUS);
        FrameRect(dc, &rect, brush);
        DeleteObject(brush);
    }
}

pub fn keyboard_focus(dc: HDC, rect: RECT) {
    outline(dc, rect);
}
