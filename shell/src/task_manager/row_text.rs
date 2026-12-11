use std::ptr::null_mut;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::HDC;
use windows_sys::Win32::Graphics::GdiPlus::*;
use windows_sys::core::w;

use super::theme;

pub struct RowText {
    token: usize,
    font: *mut GpFont,
    format: *mut GpStringFormat,
    brush: *mut GpSolidFill,
    hint: TextRenderingHint,
}

impl RowText {
    pub fn new(dpi: i32) -> Option<Self> {
        let mut renderer = Self {
            token: 0,
            font: null_mut(),
            format: null_mut(),
            brush: null_mut(),
            hint: if theme::clear_type() {
                TextRenderingHintClearTypeGridFit
            } else {
                TextRenderingHintAntiAliasGridFit
            },
        };
        unsafe {
            let startup = GdiplusStartupInput {
                GdiplusVersion: 1,
                ..Default::default()
            };
            if GdiplusStartup(&mut renderer.token, &startup, null_mut()) != Ok {
                return None;
            }
            let mut family = null_mut();
            let style = if GdipCreateFontFamilyFromName(theme::NAME_FACE, null_mut(), &mut family)
                == Ok
            {
                FontStyleRegular
            } else if GdipCreateFontFamilyFromName(w!("Segoe UI"), null_mut(), &mut family) == Ok {
                FontStyleBold
            } else {
                return None;
            };
            let font_status = GdipCreateFont(
                family,
                theme::ROW_FONT_SIZE as f32 * dpi as f32 / 96.0,
                style,
                UnitPixel,
                &mut renderer.font,
            );
            GdipDeleteFontFamily(family);
            let color = theme::TEXT;
            let argb = 0xff00_0000 | (color.swap_bytes() >> 8);
            if font_status != Ok
                || GdipCreateStringFormat(StringFormatFlagsNoWrap, 0, &mut renderer.format) != Ok
                || GdipSetStringFormatLineAlign(renderer.format, StringAlignmentCenter) != Ok
                || GdipSetStringFormatTrimming(renderer.format, StringTrimmingEllipsisCharacter)
                    != Ok
                || GdipCreateSolidFill(argb, &mut renderer.brush) != Ok
            {
                return None;
            }
        }
        Some(renderer)
    }

    pub fn draw(&self, dc: HDC, labels: &[(String, RECT)]) -> bool {
        if labels.is_empty() {
            return true;
        }
        unsafe {
            let mut graphics = null_mut();
            if GdipCreateFromHDC(dc, &mut graphics) != Ok {
                return false;
            }
            let ready = GdipSetPageUnit(graphics, UnitPixel) == Ok
                && GdipSetTextRenderingHint(graphics, self.hint) == Ok;
            let painted = ready
                && labels.iter().all(|(label, rect)| {
                    let area = RectF {
                        X: rect.left as f32,
                        Y: rect.top as f32,
                        Width: (rect.right - rect.left) as f32,
                        Height: (rect.bottom - rect.top) as f32,
                    };
                    let value: Vec<_> = label.encode_utf16().collect();
                    GdipDrawString(
                        graphics,
                        value.as_ptr(),
                        value.len() as i32,
                        self.font,
                        &area,
                        self.format,
                        self.brush.cast(),
                    ) == Ok
                });
            GdipDeleteGraphics(graphics);
            painted
        }
    }
}

impl Drop for RowText {
    fn drop(&mut self) {
        unsafe {
            if !self.brush.is_null() {
                GdipDeleteBrush(self.brush.cast());
            }
            if !self.format.is_null() {
                GdipDeleteStringFormat(self.format);
            }
            if !self.font.is_null() {
                GdipDeleteFont(self.font);
            }
            if self.token != 0 {
                GdiplusShutdown(self.token);
            }
        }
    }
}
