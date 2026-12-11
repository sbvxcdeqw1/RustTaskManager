use std::ptr::null;

use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, DT_LEFT, DeleteObject};
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_DISABLED, ODS_GRAYED, ODS_SELECTED, ODT_MENU,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::theme::{self, Fonts};

pub const BRANCH: usize = 1;
pub const END: usize = 2;
pub const VALUES: usize = 3;
pub const SHARES: usize = 4;
pub const DETAILS: usize = 5;
pub const LOCATION: usize = 6;
pub const SEARCH: usize = 7;
pub const PROPERTIES: usize = 8;
pub const ECO: usize = 9;
pub const DUMP: usize = 10;

struct Entry {
    label: &'static str,
    checked: bool,
    arrow: bool,
}

pub fn show(
    owner: HWND,
    point: POINT,
    closed: Option<bool>,
    shares: bool,
    path: bool,
    can_end: bool,
) -> usize {
    let items = [
        Entry {
            label: if closed == Some(false) {
                "Свернуть ветку"
            } else {
                "Развернуть ветку"
            },
            checked: false,
            arrow: false,
        },
        Entry {
            label: "Завершить задачу",
            checked: false,
            arrow: false,
        },
        Entry {
            label: "Значения ресурсов",
            checked: false,
            arrow: true,
        },
        Entry {
            label: "Абсолютные значения",
            checked: !shares,
            arrow: false,
        },
        Entry {
            label: "Доли от итога",
            checked: shares,
            arrow: false,
        },
        Entry {
            label: "Подробно",
            checked: false,
            arrow: false,
        },
        Entry {
            label: "Открыть расположение файла",
            checked: false,
            arrow: false,
        },
        Entry {
            label: "Поиск в Интернете",
            checked: false,
            arrow: false,
        },
        Entry {
            label: "Свойства файла",
            checked: false,
            arrow: false,
        },
        Entry {
            label: "Переключить экономию ЦП",
            checked: false,
            arrow: false,
        },
        Entry {
            label: "Сохранить диагностический дамп…",
            checked: false,
            arrow: false,
        },
        Entry {
            label: "",
            checked: false,
            arrow: false,
        },
    ];
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }
        let background = CreateSolidBrush(theme::BAR);
        let appearance = MENUINFO {
            cbSize: std::mem::size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND | MIM_APPLYTOSUBMENUS,
            hbrBack: background,
            ..Default::default()
        };
        let sub = CreatePopupMenu();
        let append = |menu, id, index: usize, enabled, extra| {
            let item = &items[index];
            AppendMenuW(
                menu,
                MF_OWNERDRAW | if enabled { 0 } else { MF_GRAYED } | extra,
                id,
                (item as *const Entry).cast::<u16>(),
            )
        };
        append(menu, BRANCH, 0, closed.is_some(), 0);
        append(menu, END, 1, can_end, 0);
        if !sub.is_null() {
            append(sub, VALUES, 3, true, 0);
            append(sub, SHARES, 4, true, 0);
            if append(menu, sub as usize, 2, true, MF_POPUP) == 0 {
                DestroyMenu(sub);
            }
        }
        append(menu, 0xfff0, 11, false, 0);
        append(menu, ECO, 9, can_end, 0);
        append(menu, DUMP, 10, can_end, 0);
        append(menu, 0xfff1, 11, false, 0);
        append(menu, DETAILS, 5, true, 0);
        append(menu, LOCATION, 6, path, 0);
        append(menu, SEARCH, 7, true, 0);
        append(menu, PROPERTIES, 8, path, 0);
        SetMenuInfo(menu, &appearance);
        SetForegroundWindow(owner);
        let selected = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            0,
            owner,
            null(),
        );
        DestroyMenu(menu);
        DeleteObject(background);
        selected as usize
    }
}

pub fn show_settings(owner: HWND, point: POINT, checked: bool) -> bool {
    show_single(
        owner,
        point,
        "Заменить Диспетчер задач Windows",
        checked,
        TPM_BOTTOMALIGN,
    )
}

pub fn show_startup(owner: HWND, point: POINT, enabled: bool) -> bool {
    let label = if enabled {
        "Отключить"
    } else {
        "Включить"
    };
    show_single(owner, point, label, false, TPM_RIGHTBUTTON)
}

fn show_single(
    owner: HWND,
    point: POINT,
    label: &'static str,
    checked: bool,
    alignment: u32,
) -> bool {
    let entry = Entry {
        label,
        checked,
        arrow: false,
    };
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return false;
        }
        let background = CreateSolidBrush(theme::BAR);
        SetMenuInfo(
            menu,
            &MENUINFO {
                cbSize: size_of::<MENUINFO>() as u32,
                fMask: MIM_BACKGROUND,
                hbrBack: background,
                ..Default::default()
            },
        );
        AppendMenuW(menu, MF_OWNERDRAW, 1, (&raw const entry).cast());
        let selected = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | alignment,
            point.x,
            point.y,
            0,
            owner,
            null(),
        );
        DestroyMenu(menu);
        DeleteObject(background);
        selected == 1
    }
}

pub fn measure(fonts: &Fonts, measure: &mut MEASUREITEMSTRUCT) -> bool {
    if measure.CtlType != ODT_MENU || measure.itemData == 0 {
        return false;
    }
    let entry = unsafe { &*(measure.itemData as *const Entry) };
    measure.itemWidth = fonts.px(306) as u32;
    measure.itemHeight = fonts.px(if entry.label.is_empty() { 8 } else { 31 }) as u32;
    true
}

pub fn draw(fonts: &Fonts, draw: &DRAWITEMSTRUCT) -> bool {
    if draw.CtlType != ODT_MENU || draw.itemData == 0 {
        return false;
    }
    // The owner-drawn menu is synchronous. TrackPopupMenu keeps these entries alive.
    let entry = unsafe { &*(draw.itemData as *const Entry) };
    let rect = draw.rcItem;
    theme::fill(draw.hDC, rect, theme::BAR);
    if entry.label.is_empty() {
        let y = rect.top + (rect.bottom - rect.top) / 2;
        theme::fill(
            draw.hDC,
            RECT {
                left: rect.left + fonts.px(8),
                right: rect.right - fonts.px(8),
                top: y,
                bottom: y + 1,
            },
            theme::RULE,
        );
        return true;
    }
    if draw.itemState & ODS_SELECTED != 0 {
        let inset = fonts.px(3);
        theme::rounded(
            draw.hDC,
            RECT {
                left: rect.left + inset,
                right: rect.right - inset,
                top: rect.top + 1,
                bottom: rect.bottom - 1,
            },
            fonts.px(6),
            theme::SELECTED,
        );
    }
    let foreground = if draw.itemState & (ODS_DISABLED | ODS_GRAYED) != 0 {
        theme::MUTED
    } else {
        theme::TEXT
    };
    if entry.checked {
        theme::text(
            draw.hDC,
            fonts.strong,
            "✓",
            RECT {
                left: rect.left + fonts.px(11),
                ..rect
            },
            theme::ACCENT,
            DT_LEFT,
        );
    }
    theme::text(
        draw.hDC,
        fonts.normal,
        entry.label,
        RECT {
            left: rect.left + fonts.px(30),
            right: rect.right - fonts.px(24),
            ..rect
        },
        foreground,
        DT_LEFT,
    );
    if entry.arrow {
        theme::text(
            draw.hDC,
            fonts.strong,
            "›",
            RECT {
                left: rect.right - fonts.px(19),
                ..rect
            },
            theme::ACCENT,
            DT_LEFT,
        );
    }
    true
}
