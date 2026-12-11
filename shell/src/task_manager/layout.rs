use std::fmt::Write;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, SW_HIDE, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SW_SHOWNORMAL,
    SetWindowPlacement, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
};

const PAGES: usize = 4;
const COLUMNS: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Placement {
    bounds: [i32; 4],
    maximized: bool,
}

impl Placement {
    fn read(window: HWND) -> Option<Self> {
        let mut placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        if unsafe { GetWindowPlacement(window, &mut placement) } == 0 {
            return None;
        }
        let rect = placement.rcNormalPosition;
        Self::new(
            [rect.left, rect.top, rect.right, rect.bottom],
            placement.showCmd == SW_SHOWMAXIMIZED as u32
                || (placement.showCmd == SW_SHOWMINIMIZED as u32
                    && placement.flags & WPF_RESTORETOMAXIMIZED != 0),
        )
    }

    fn new(bounds: [i32; 4], maximized: bool) -> Option<Self> {
        let [left, top, right, bottom] = bounds;
        let width = right.checked_sub(left)?;
        let height = bottom.checked_sub(top)?;
        ((160..=65_536).contains(&width) && (100..=65_536).contains(&height))
            .then_some(Self { bounds, maximized })
    }

    fn restore(self, window: HWND) -> i32 {
        let [left, top, right, bottom] = self.bounds;
        let placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            showCmd: SW_HIDE as u32,
            rcNormalPosition: RECT {
                left,
                top,
                right,
                bottom,
            },
            ..Default::default()
        };
        // The placement rectangle uses workspace coordinates, including on secondary monitors.
        if unsafe { SetWindowPlacement(window, &placement) } != 0 && self.maximized {
            SW_SHOWMAXIMIZED
        } else {
            SW_SHOWNORMAL
        }
    }
}

#[derive(Default)]
struct State {
    placement: Option<Placement>,
    columns: [[Option<i32>; COLUMNS]; PAGES],
    orders: [Vec<i32>; PAGES],
}

impl State {
    fn load(path: &Path) -> Self {
        fs::read_to_string(path).map_or_else(|_| Self::default(), |content| Self::parse(&content))
    }

    fn parse(content: &str) -> Self {
        let mut state = Self::default();
        for line in content.lines() {
            let mut fields = line.split_whitespace();
            match fields.next() {
                Some("window") => {
                    if let Some(position) = parse_placement(&mut fields) {
                        state.placement = Some(position);
                    }
                }
                Some("order") => {
                    let page = fields.next().and_then(|field| field.parse::<usize>().ok());
                    let order: Option<Vec<i32>> = fields.map(|field| field.parse().ok()).collect();
                    if let (Some(page), Some(order)) = (page, order)
                        && page < PAGES
                        && valid_order(&order)
                    {
                        state.orders[page] = order;
                    }
                }
                Some("column") => {
                    if let (Some(page), Some(column), Some(width)) = (
                        fields.next().and_then(|field| field.parse::<usize>().ok()),
                        fields.next().and_then(|field| field.parse::<usize>().ok()),
                        fields.next().and_then(|field| field.parse::<i32>().ok()),
                    ) && page < PAGES
                        && column < COLUMNS
                        && (16..=8192).contains(&width)
                    {
                        state.columns[page][column] = Some(width);
                    }
                }
                _ => {}
            }
        }
        state
    }

    fn encode(&self) -> String {
        let mut text = String::new();
        if let Some(Placement {
            bounds: [left, top, right, bottom],
            maximized,
        }) = self.placement
        {
            let _ = writeln!(
                text,
                "window {left} {top} {right} {bottom} {}",
                u8::from(maximized)
            );
        }
        for (page, order) in self.orders.iter().enumerate() {
            if !order.is_empty() {
                let _ = write!(text, "order {page}");
                for &column in order {
                    let _ = write!(text, " {column}");
                }
                text.push('\n');
            }
        }
        for (page, columns) in self.columns.iter().enumerate() {
            for (column, width) in columns.iter().enumerate() {
                if let Some(width) = width {
                    let _ = writeln!(text, "column {page} {column} {width}");
                }
            }
        }
        text
    }
}

fn valid_order(order: &[i32]) -> bool {
    if !(1..=COLUMNS).contains(&order.len()) {
        return false;
    }
    let mut seen = [false; COLUMNS];
    order.iter().all(|&column| {
        let index = column as usize;
        index < order.len() && !std::mem::replace(&mut seen[index], true)
    })
}

fn parse_placement(fields: &mut std::str::SplitWhitespace<'_>) -> Option<Placement> {
    let mut bounds = [0; 4];
    for value in &mut bounds {
        *value = fields.next()?.parse().ok()?;
    }
    let maximized = match fields.next()? {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    Placement::new(bounds, maximized)
}

pub struct SavedLayout {
    path: Option<PathBuf>,
    state: State,
    dirty_position: bool,
    dirty_columns: [[bool; COLUMNS]; PAGES],
    dirty_orders: [bool; PAGES],
}

impl SavedLayout {
    pub fn load() -> Self {
        let path = std::env::var_os("LOCALAPPDATA")
            .map(|path| PathBuf::from(path).join("RustExplorer/task-manager-layout-v1.txt"));
        let state = path.as_deref().map_or_else(State::default, State::load);
        Self {
            path,
            state,
            dirty_position: false,
            dirty_columns: [[false; COLUMNS]; PAGES],
            dirty_orders: [false; PAGES],
        }
    }

    pub fn restore(&self, window: HWND) -> i32 {
        self.state
            .placement
            .map_or(SW_SHOWNORMAL, |placement| placement.restore(window))
    }

    pub fn record_position(&mut self, window: HWND) -> bool {
        let Some(position) = Placement::read(window) else {
            return false;
        };
        if self.state.placement == Some(position) {
            return false;
        }
        self.state.placement = Some(position);
        self.dirty_position = true;
        true
    }

    pub fn order(&self, page: usize, count: usize) -> Option<&[i32]> {
        let saved = &self.state.orders[page];
        (!saved.is_empty() && saved.len() == count).then_some(saved.as_slice())
    }

    pub fn record_order(&mut self, page: usize, order: &[i32]) -> bool {
        if self.state.orders[page] == order || !valid_order(order) {
            return false;
        }
        self.state.orders[page].clear();
        self.state.orders[page].extend_from_slice(order);
        self.dirty_orders[page] = true;
        true
    }

    pub fn column(&self, page: usize, column: usize) -> Option<i32> {
        self.state.columns[page][column]
    }

    pub fn record_column(&mut self, page: usize, column: usize, width: i32) -> bool {
        let width = Some(width.clamp(16, 8192));
        if self.state.columns[page][column] == width {
            return false;
        }
        self.state.columns[page][column] = width;
        self.dirty_columns[page][column] = true;
        true
    }

    pub fn flush(&mut self) -> io::Result<()> {
        let Some(path) = self.path.as_deref() else {
            return Ok(());
        };
        if !self.dirty_position
            && !self.dirty_orders.iter().any(|&value| value)
            && !self.dirty_columns.iter().flatten().any(|&value| value)
        {
            return Ok(());
        }
        let mut merged = State::load(path);
        if self.dirty_position {
            merged.placement = self.state.placement;
        }
        for (page, &dirty) in self.dirty_orders.iter().enumerate() {
            if dirty {
                merged.orders[page].clone_from(&self.state.orders[page]);
            }
        }
        for (page, columns) in self.dirty_columns.iter().enumerate() {
            for (column, &dirty) in columns.iter().enumerate() {
                if dirty {
                    merged.columns[page][column] = self.state.columns[page][column];
                }
            }
        }
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        fs::write(&temporary, merged.encode())?;
        if let Err(error) = fs::rename(&temporary, path) {
            let _ = fs::remove_file(temporary);
            return Err(error);
        }
        self.dirty_position = false;
        self.dirty_columns = [[false; COLUMNS]; PAGES];
        self.dirty_orders = [false; PAGES];
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_monitor_coordinates_and_per_page_widths() {
        let input =
            "window -1600 40 -430 810 1\norder 0 2 0 1 3 5 4\ncolumn 0 2 145\ncolumn 2 2 270\n";
        assert_eq!(State::parse(input).encode(), input);
    }

    #[test]
    fn ignores_invalid_fields_and_keeps_valid_preferences() {
        let state = State::parse(
            "window 900 700 10 5 0\ncolumn 99 0 180\ncolumn 0 1 -12\ncolumn 3 2 180\n",
        );
        assert!(state.placement.is_none());
        assert_eq!(state.columns[0][1], None);
        assert_eq!(state.columns[3][2], Some(180));
        assert!(!valid_order(&[0, 0, 2]));
        assert!(!valid_order(&[-1, 0]));
        assert!(!valid_order(&[0, 2]));
    }
}
