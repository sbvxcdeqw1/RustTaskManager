use super::performance::{Graphs, Memory, Series, bytes};
use super::theme;
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;

pub const RESOURCE_WIDTH: i32 = 232;
pub const ROW_HEIGHT: i32 = 67;

pub fn draw(
    dc: HDC,
    panel: RECT,
    fonts: &theme::Fonts,
    graphs: &Graphs,
    selected: usize,
    first: usize,
    memory: &Memory,
) {
    let dpi = fonts.dpi;
    let px = |value| fonts.px(value);
    let left = panel.left + px(RESOURCE_WIDTH + 18);
    let right = panel.right - px(16);
    let row = px(ROW_HEIGHT);
    let capacity = ((panel.bottom - panel.top - px(12)) / row).max(0) as usize;
    for (index, series) in graphs.series.iter().enumerate().skip(first).take(capacity) {
        let top = panel.top + (index - first) as i32 * row;
        if index == selected {
            fill(
                dc,
                RECT {
                    left: panel.left,
                    top,
                    right: left - px(10),
                    bottom: top + row - px(3),
                },
                theme::SELECTED,
            );
        }
        let spark = RECT {
            left: panel.left + px(6),
            top: top + px(8),
            right: panel.left + px(49),
            bottom: top + px(52),
        };
        fill(dc, spark, theme::SECTION);
        line(dc, spark, series);
        label(
            dc,
            &series.reading.title,
            RECT {
                left: panel.left + px(57),
                top: top + px(4),
                right: left - px(13),
                bottom: top + px(24),
            },
            0x00fe_f2f7,
        );
        let statistic = series.reading.temperature.map_or_else(
            || series.reading.sidebar.clone(),
            |degrees| format!("{} · {degrees:.0} °C", series.reading.sidebar),
        );
        let statistic_area = RECT {
            left: panel.left + px(57),
            top: top + px(29),
            right: left - px(13),
            bottom: top + px(51),
        };
        if let Some(note) = &series.reading.sidebar_note {
            for (index, line) in [&statistic, note].into_iter().enumerate() {
                let line_top = top + px(24 + index as i32 * 19);
                label(
                    dc,
                    line,
                    RECT {
                        top: line_top,
                        bottom: line_top + px(19),
                        ..statistic_area
                    },
                    series.reading.color,
                );
            }
        } else {
            label(dc, &statistic, statistic_area, series.reading.color);
        }
    }
    let mut clip = RECT::default();
    if unsafe { GetClipBox(dc, &mut clip) } != 0 && clip.right <= left {
        return;
    }
    let Some(series) = graphs.series.get(selected) else {
        label(dc, "Собираю показания Windows…", panel, 0x00ea_d9e6);
        return;
    };
    let top = panel.top + px(68);
    let lower = if series.reading.id == "memory" {
        px(164)
    } else {
        px(58 + 22 * series.reading.info.len() as i32)
    };
    let bottom = (panel.bottom - lower).max(top + px(60));
    if right <= left + px(20) {
        return;
    }
    let title_font = unsafe {
        CreateFontW(
            -px(29),
            0,
            0,
            0,
            FW_SEMIBOLD as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY as u32,
            0,
            windows_sys::core::w!("Segoe UI"),
        )
    };
    unsafe {
        let previous = SelectObject(dc, title_font);
        label(
            dc,
            &series.reading.title,
            RECT {
                left,
                top: panel.top,
                right,
                bottom: panel.top + px(36),
            },
            0x00ff_f2f8,
        );
        if !title_font.is_null() {
            SelectObject(dc, previous);
            DeleteObject(title_font);
        }
    }
    label(
        dc,
        &series.reading.detail,
        RECT {
            left,
            top: panel.top + px(40),
            right,
            bottom: top,
        },
        series.reading.color,
    );
    if series.reading.id.starts_with("gpu:") && panel.bottom - top > px(285) {
        gpu(
            dc,
            RECT {
                left,
                top,
                right,
                bottom: panel.bottom,
            },
            dpi,
            series,
        );
        return;
    }
    let split = series.reading.id.starts_with("disk:") && bottom - top >= px(180);
    let primary_bottom = if split { bottom - px(98) } else { bottom };
    let surface = RECT {
        left,
        top,
        right,
        bottom: primary_bottom,
    };
    fill(dc, surface, theme::SURFACE);
    for step in 0..=6 {
        let x = left + (right - left) * step / 6;
        fill(
            dc,
            RECT {
                left: x,
                right: x + 1,
                top,
                bottom: primary_bottom,
            },
            theme::RULE,
        );
    }
    for step in 0..=4 {
        let y = top + (primary_bottom - top - 1) * step / 4;
        fill(
            dc,
            RECT {
                left,
                right,
                top: y,
                bottom: y + 1,
            },
            theme::RULE,
        );
    }
    if series.reading.id.starts_with("net:") {
        throughput(dc, surface, series);
    } else {
        line(dc, surface, series);
    }
    if split {
        let label_area = RECT {
            top: primary_bottom + px(3),
            bottom: primary_bottom + px(25),
            ..surface
        };
        label(dc, "Чтение / запись", label_area, theme::MUTED);
        let plot = RECT {
            top: label_area.bottom + px(1),
            bottom,
            ..surface
        };
        fill(dc, plot, theme::SURFACE);
        throughput(dc, plot, series);
    }
    label(
        dc,
        "Последние 60 секунд",
        RECT {
            left,
            top: bottom + px(8),
            right,
            bottom: bottom + px(29),
        },
        0x00d6_c1cf,
    );
    if series.reading.id == "memory" && memory.total > 0 {
        let occupied = (right - left) as f64
            * (memory.total.saturating_sub(memory.available)) as f64
            / memory.total as f64;
        let strip = RECT {
            left,
            top: bottom + px(33),
            right,
            bottom: bottom + px(47),
        };
        fill(dc, strip, theme::SECTION);
        fill(
            dc,
            RECT {
                right: left + occupied as i32,
                ..strip
            },
            series.reading.color,
        );
        for (index, value) in [
            format!(
                "Занято {}  ·  Доступно {}",
                bytes(memory.total.saturating_sub(memory.available)),
                bytes(memory.available)
            ),
            format!(
                "Выделено {} / {}  ·  Кэш {}",
                bytes(memory.committed),
                bytes(memory.limit),
                bytes(memory.cache)
            ),
            format!(
                "Выгружаемый пул {}  ·  Невыгружаемый {}",
                bytes(memory.paged),
                bytes(memory.nonpaged)
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let top = bottom + px(58 + index as i32 * 23);
            label(
                dc,
                &value,
                RECT {
                    left,
                    top,
                    right,
                    bottom: top + px(22),
                },
                0x00f0_dde8,
            );
        }
    } else {
        for (index, value) in series.reading.info.iter().enumerate() {
            let top = bottom + px(36 + index as i32 * 22);
            label(
                dc,
                value,
                RECT {
                    left,
                    top,
                    right,
                    bottom: top + px(21),
                },
                theme::TEXT,
            );
        }
    }
}

fn gpu(dc: HDC, area: RECT, dpi: i32, series: &Series) {
    let px = |value| (value * dpi + 48) / 96;
    let gap = px(10);
    let width = area.right - area.left;
    let height = area.bottom - area.top;
    let footer = px(70);
    let card_height = ((height - footer - gap * 3) / 4).max(px(44));
    let half = (width - gap) / 2;
    for (index, track) in series.reading.tracks.iter().enumerate() {
        let (left, top, width) = if index < 4 {
            (
                area.left + (index % 2) as i32 * (half + gap),
                area.top + (index / 2) as i32 * (card_height + gap),
                half,
            )
        } else {
            (
                area.left,
                area.top + (index as i32 - 2) * (card_height + gap),
                width,
            )
        };
        let right = left + width;
        label(
            dc,
            track.title,
            RECT {
                left,
                top,
                right,
                bottom: top + px(18),
            },
            theme::TEXT,
        );
        let value = track.value.map_or("—".to_owned(), |usage| {
            if track.memory {
                bytes(usage as u64)
            } else {
                format!("{usage:.1}%")
            }
        });
        let number = RECT {
            left,
            top,
            right: right - px(3),
            bottom: top + px(18),
        };
        theme::text(
            dc,
            unsafe { GetStockObject(DEFAULT_GUI_FONT) } as HFONT,
            &value,
            number,
            series.reading.color,
            DT_RIGHT,
        );
        let plot = RECT {
            left,
            top: top + px(20),
            right,
            bottom: top + card_height,
        };
        fill(dc, plot, theme::SURFACE);
        for step in 0..=4 {
            let x = left + width * step / 4;
            fill(
                dc,
                RECT {
                    left: x,
                    right: x + 1,
                    ..plot
                },
                theme::RULE,
            );
        }
        for step in 0..=2 {
            let y = plot.top + (plot.bottom - plot.top) * step / 2;
            fill(
                dc,
                RECT {
                    top: y,
                    bottom: y + 1,
                    ..plot
                },
                theme::RULE,
            );
        }
        if let Some(history) = series.auxiliary.get(index) {
            let offset = 60 - history.len();
            let mut segment = Vec::new();
            for (step, sample) in history.iter().enumerate() {
                if let Some(sample) = sample {
                    segment.push(POINT {
                        x: left + (width - 1) * (step + offset) as i32 / 59,
                        y: plot.bottom
                            - 1
                            - ((plot.bottom - plot.top - 2) as f64
                                * (sample / track.ceiling).clamp(0.0, 1.0))
                                as i32,
                    });
                } else if !segment.is_empty() {
                    if segment.len() >= 2 {
                        theme::stroke(dc, &segment, series.reading.color, 2);
                    }
                    segment.clear();
                }
            }
            if segment.len() >= 2 {
                theme::stroke(dc, &segment, series.reading.color, 2);
            }
        }
    }
    for (index, value) in series.reading.info.iter().enumerate() {
        let top = area.top + 4 * (card_height + gap) + index as i32 * px(19);
        label(
            dc,
            value,
            RECT {
                left: area.left,
                top,
                right: area.right,
                bottom: top + px(19),
            },
            theme::TEXT,
        );
    }
}

fn throughput(dc: HDC, rect: RECT, series: &Series) {
    let peak = series
        .auxiliary
        .iter()
        .flat_map(|samples| samples.iter().flatten())
        .copied()
        .fold(1024.0, f64::max);
    for (index, samples) in series.auxiliary.iter().enumerate() {
        let color = if index == 0 {
            series.reading.color
        } else {
            theme::ACCENT
        };
        let mut segment = Vec::with_capacity(samples.len());
        let offset = 60 - samples.len();
        for (index, sample) in samples.iter().enumerate() {
            if let Some(value) = sample {
                segment.push(POINT {
                    x: rect.left + ((offset + index) as i32 * (rect.right - rect.left - 1)) / 59,
                    y: rect.bottom
                        - 1
                        - (value / peak * f64::from(rect.bottom - rect.top - 2)) as i32,
                });
            } else if !segment.is_empty() {
                theme::stroke(dc, &segment, color, 1);
                segment.clear();
            }
        }
        theme::stroke(dc, &segment, color, 1);
    }
}

fn line(dc: HDC, rect: RECT, series: &Series) {
    if series.points.len() < 2 {
        return;
    }
    let max = series
        .reading
        .ceiling
        .unwrap_or_else(|| series.points.iter().copied().fold(1024.0, f64::max));
    let base = 60 - series.points.len();
    let points: Vec<_> = series
        .points
        .iter()
        .enumerate()
        .map(|(index, value)| POINT {
            x: rect.left + ((index + base) as i32 * (rect.right - rect.left - 1)) / 59,
            y: rect.bottom
                - 1
                - ((value / max).clamp(0.0, 1.0) * f64::from(rect.bottom - rect.top - 2)) as i32,
        })
        .collect();
    unsafe {
        let pen = CreatePen(PS_SOLID, 2, series.reading.color);
        if pen.is_null() {
            return;
        }
        let previous = SelectObject(dc, pen);
        Polyline(dc, points.as_ptr(), points.len() as i32);
        SelectObject(dc, previous);
        DeleteObject(pen);
    }
}

pub fn fill(dc: HDC, rect: RECT, color: u32) {
    unsafe {
        SetDCBrushColor(dc, color);
        FillRect(dc, &rect, GetStockObject(DC_BRUSH));
    }
}

pub fn label(dc: HDC, text: &str, mut rect: RECT, color: u32) {
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe {
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, color);
        DrawTextW(
            dc,
            wide.as_ptr(),
            -1,
            &mut rect,
            DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
    }
}
