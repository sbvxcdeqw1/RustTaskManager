use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetDpiForWindow,
    SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, VK_DELETE, VK_LEFT, VK_RIGHT, VK_TAB,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{PCWSTR, w};

use super::layout::SavedLayout;
use super::sample::{self, Process, Sampler, Snapshot};
use super::{
    charts, chrome, icons::Icons, instance, menu, performance, scroll, services, startup, theme,
    tree,
};

const SEARCH: usize = 1;
const END_TASK: usize = 2;
const FILTER: usize = 3;
const LIST: usize = 4;
const RUN_TASK: usize = 5;
const ELEVATE: usize = 6;
const RESTART_SERVICE: usize = 8;
const TITLE: usize = 9;
const NAV: usize = 20;
const SETTINGS: usize = NAV + 4;
const UPDATED: u32 = WM_APP + 1;
const PAGE_PAINT: u32 = WM_APP + 2;
const SAVE_COLUMN_ORDER: u32 = WM_APP + 3;
const TABLE_ROW_SIZE: i32 = 26;
const REFRESH: usize = 1;
const APP_TITLE: PCWSTR = w!("RustTaskManager");
const SAVE_LAYOUT: usize = 2;
const BACKGROUND: u32 = theme::WINDOW;
const LIST_BACKGROUND: u32 = theme::SURFACE;
const COLOR_TEXT: u32 = theme::TEXT;
const COLUMNS: [(PCWSTR, i32); 6] = [
    (w!("Имя процесса"), 245),
    (w!("ЦП"), 66),
    (w!("Память"), 104),
    (w!("Диск"), 98),
    (w!("Сеть"), 111),
    (w!("GPU"), 64),
];
// Reserve the right-aligned text and sort marker before the first sample arrives.
const PROCESS_WIDTH_SAMPLES: [(&str, &str); 5] = [
    ("100,0%", "100%"),
    ("999,9 ГиБ", "Память"),
    ("9999,99 МБ/с", "Диск"),
    ("9999,9 Мбит/с", "10000,0 Мбит/с"),
    ("100,0%", "100%"),
];
const SERVICES: [(PCWSTR, i32); 5] = [
    (w!("Имя"), 176),
    (w!("PID"), 65),
    (w!("Описание"), 254),
    (w!("Состояние"), 142),
    (w!("Группа"), 130),
];
const STARTUP: [(PCWSTR, i32); 3] = [
    (w!("Имя"), 260),
    (w!("Источник"), 230),
    (w!("Состояние"), 140),
];
const NAV_ITEMS: [(PCWSTR, &str); 5] = [
    (w!("Процессы"), "Процессы"),
    (w!("Производительность"), "Графики"),
    (w!("Службы"), "Службы"),
    (w!("Автозагрузка"), "Запуск"),
    (w!("Настройки"), "Настройки"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Processes,
    Performance,
    Services,
    Startup,
}

impl Page {
    fn at(index: usize) -> Self {
        [
            Self::Processes,
            Self::Performance,
            Self::Services,
            Self::Startup,
        ][index]
    }
    fn index(self) -> usize {
        self as usize
    }
    fn columns(self) -> &'static [(PCWSTR, i32)] {
        match self {
            Self::Processes => &COLUMNS,
            Self::Services => &SERVICES,
            Self::Startup => &STARTUP,
            Self::Performance => &[],
        }
    }
}

enum Request {
    Sample(Page),
    Pause,
    Services,
    ServiceAction(String, services::Action),
    Startup,
    Close,
}

struct Update {
    sampled: bool,
    snapshot: Option<Snapshot>,
    services: Option<io::Result<Vec<services::Service>>>,
    service_action_error: Option<String>,
    startup: Option<Vec<startup::Entry>>,
    icons: Arc<Icons>,
}

thread_local! { static UI: RefCell<Option<View>> = const { RefCell::new(None) }; }

pub fn run() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next();
    if mode
        .as_deref()
        .is_some_and(|arg| arg == "--sample" || arg == "--sample-processes")
    {
        let detailed = mode.as_deref().is_some_and(|arg| arg == "--sample");
        let output = args
            .next()
            .ok_or_else(|| io::Error::other("Укажи путь для отчёта"))?;
        let mut sampler = Sampler::default();
        sampler.snapshot(detailed)?;
        let inspect = args
            .next()
            .and_then(|arg| arg.to_str()?.parse::<u32>().ok());
        std::thread::sleep(Duration::from_millis(1500));
        let snapshot = sampler.snapshot(detailed)?;
        let working = snapshot
            .processes
            .iter()
            .filter(|row| row.ram.is_some())
            .count();
        let cpu = snapshot
            .processes
            .iter()
            .filter(|row| row.cpu.is_some())
            .count();
        let disk = snapshot
            .processes
            .iter()
            .filter(|row| row.disk.is_some())
            .count();
        let network = snapshot
            .processes
            .iter()
            .filter(|row| row.network.is_some())
            .count();
        let graphs = snapshot
            .graphs
            .iter()
            .map(|reading| reading.id.split(':').next().unwrap_or_default())
            .collect::<std::collections::BTreeSet<_>>();
        let service_count = services::Inventory::default()
            .snapshot(true)
            .and_then(Result::ok)
            .map(|rows| rows.len());
        let devices = snapshot
            .graphs
            .iter()
            .filter(|row| row.id.starts_with("disk:") || row.id.starts_with("net:"))
            .map(|row| (&row.title, &row.detail, &row.sidebar, row.info.len()))
            .collect::<Vec<_>>();
        let hardware = snapshot
            .graphs
            .iter()
            .filter(|reading| reading.id == "cpu" || reading.id.starts_with("gpu:"))
            .map(|reading| (&reading.id, &reading.detail, &reading.info))
            .collect::<Vec<_>>();
        let process = inspect.and_then(|pid| snapshot.processes.iter().find(|row| row.pid == pid));
        let inspected_ram = process.and_then(|row| row.ram);
        return std::fs::write(
            output,
            format!(
                "processes={}; cpu_samples={cpu}; ram_samples={working}; disk_samples={disk}; net_samples={network}; sample_ms={:.2}; trace_error={:?}; graphs={graphs:?}; startup={}; inspected_rates={:?}\nhardware={hardware:?}\ndevices={devices:?}\nservices={service_count:?}\ninspected_private_ram_bytes={inspected_ram:?}\n",
                snapshot.processes.len(),
                snapshot.elapsed_ms,
                snapshot.trace_error,
                startup::entries().len(),
                process.map(|row| (row.disk, row.network))
            ),
        );
    }
    let replacement = mode
        .as_deref()
        .is_some_and(|argument| argument == "--elevated-window");
    let Some(_primary) = instance::acquire(replacement)? else {
        return Ok(());
    };
    let (window, view) = View::create()?;
    let show = view.saved_layout.restore(window);
    UI.with(|state| state.replace(Some(view)));
    unsafe {
        ShowWindow(window, show);
        UpdateWindow(window);
    }
    with_ui(View::start);
    if replacement {
        instance::bring_forward(window);
    }
    let mut message = MSG::default();
    loop {
        match unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } {
            -1 => return Err(io::Error::last_os_error()),
            0 => {
                if let Some(mut view) = UI.with(|state| state.take()) {
                    let _ = view.outgoing.send(Request::Close);
                    if let Some(worker) = view.worker.take() {
                        let _ = worker.join();
                    }
                }
                return Ok(());
            }
            _ => unsafe {
                if message.message != WM_KEYDOWN
                    || message.wParam != VK_TAB as usize
                    || IsDialogMessageW(window, &message) == 0
                {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            },
        }
    }
}

struct RowTile(HBITMAP);

impl Drop for RowTile {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.0);
        }
    }
}

struct View {
    window: HWND,
    search: HWND,
    summary: HWND,
    end: HWND,
    filter: HWND,
    title: HWND,
    caption_buttons: [HWND; chrome::BUTTONS.len()],
    new_task: HWND,
    elevated: HWND,
    nav: Vec<HWND>,
    nav_width: i32,
    list: HWND,
    header: HWND,
    rail: HWND,
    rows: Vec<Process>,
    indices: Vec<usize>,
    column: usize,
    descending: bool,
    applications: bool,
    at_work: bool,
    sampling: bool,
    outgoing: Sender<Request>,
    incoming: Receiver<Update>,
    worker: Option<JoinHandle<()>>,
    system_cpu: Option<f64>,
    system_ram: Option<u32>,
    sample_ms: f64,
    page: Page,
    graphs: performance::Graphs,
    memory: performance::Memory,
    selected_graph: usize,
    graph_scroll: usize,
    graph_wheel_delta: i32,
    services: Vec<services::Service>,
    service_error: Option<String>,
    restarting: HWND,
    startup: Vec<startup::Entry>,
    icons: Arc<Icons>,
    trace_error: Option<i32>,
    process_tree: tree::Tree,
    expanded: HashSet<tree::ProcessId>,
    fonts: theme::Fonts,
    column_rects: [RECT; COLUMNS.len()],
    preferred_process_widths: [i32; COLUMNS.len()],
    saved_layout: SavedLayout,
    needs_column_fit: bool,
    row_icon_size: (i32, i32),
    paint_selection: isize,
    row_tiles: HashMap<(usize, bool, bool), RowTile>,
    row_dc: HDC,
    table_right: i32,
    row_sizing: HIMAGELIST,
    shares: bool,
    io_totals: [f64; 2],
    search_brush: HBRUSH,
}

impl Drop for View {
    fn drop(&mut self) {
        if !self.row_dc.is_null() {
            unsafe {
                DeleteDC(self.row_dc);
            }
        }
        if self.row_sizing != 0 {
            unsafe {
                ImageList_Destroy(self.row_sizing);
            }
        }
        if !self.search_brush.is_null() {
            unsafe {
                DeleteObject(self.search_brush);
            }
        }
    }
}

impl View {
    fn create() -> io::Result<(HWND, Self)> {
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let instance = GetModuleHandleW(null());
            let init = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            if InitCommonControlsEx(&init) == 0 {
                return Err(io::Error::last_os_error());
            }
            let class = instance::CLASS;
            let brush = CreateSolidBrush(BACKGROUND);
            let initial_dpi = GetDpiForSystem().max(96) as i32;
            if RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance,
                hIcon: LoadIconW(instance, 101usize as PCWSTR),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hbrBackground: brush,
                lpszClassName: class,
                ..Default::default()
            }) == 0
            {
                DeleteObject(brush);
                return Err(io::Error::last_os_error());
            }
            let window = checked(CreateWindowExW(
                0,
                class,
                APP_TITLE,
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                1110 * initial_dpi / 96,
                715 * initial_dpi / 96,
                null_mut(),
                null_mut(),
                instance,
                null(),
            ))?;
            instance::allow_activation(window);
            let dark = 1i32;
            DwmSetWindowAttribute(
                window,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&raw const dark).cast(),
                4,
            );
            let border = theme::RULE;
            let corners = DWMWCP_ROUND;
            DwmSetWindowAttribute(
                window,
                DWMWA_BORDER_COLOR as u32,
                (&raw const border).cast(),
                4,
            );
            DwmSetWindowAttribute(
                window,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&raw const corners).cast(),
                4,
            );
            SetWindowPos(
                window,
                null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            let summary = control(
                window,
                w!("STATIC"),
                w!("Загрузка процессов…"),
                0,
                WS_VISIBLE,
            )?;
            let title = control(window, w!("STATIC"), w!("Процессы"), TITLE, WS_VISIBLE)?;
            let mut caption_buttons = [null_mut(); chrome::BUTTONS.len()];
            for (slot, (id, label)) in caption_buttons.iter_mut().zip(chrome::BUTTONS) {
                *slot = control(
                    window,
                    w!("BUTTON"),
                    label,
                    id,
                    WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32,
                )?;
                chrome::track_button_hover(*slot)?;
            }
            let new_task = control(
                window,
                w!("BUTTON"),
                w!("Новая задача…"),
                RUN_TASK,
                WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32,
            )?;
            let elevated = control(
                window,
                w!("BUTTON"),
                w!("Включить диск и сеть…"),
                ELEVATE,
                WS_TABSTOP | BS_OWNERDRAW as u32,
            )?;
            let nav: Vec<_> = NAV_ITEMS
                .iter()
                .enumerate()
                .map(|(index, (label, _))| {
                    control(
                        window,
                        w!("BUTTON"),
                        *label,
                        NAV + index,
                        WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32,
                    )
                })
                .collect::<io::Result<_>>()?;
            chrome::track_button_hover(nav[SETTINGS - NAV])?;
            let search = control(
                window,
                w!("EDIT"),
                w!(""),
                SEARCH,
                WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL as u32,
            )?;
            SendMessageW(search, EM_SETCUEBANNER, 1, w!("Имя или PID") as LPARAM);
            let end = control(
                window,
                w!("BUTTON"),
                w!("Завершить процесс"),
                END_TASK,
                WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32,
            )?;
            let filter = control(
                window,
                w!("BUTTON"),
                w!("Все процессы"),
                FILTER,
                WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32,
            )?;
            let restarting = control(
                window,
                w!("BUTTON"),
                w!("Перезапуск"),
                RESTART_SERVICE,
                WS_TABSTOP | BS_OWNERDRAW as u32,
            )?;
            let list = control(
                window,
                w!("SysListView32"),
                w!(""),
                LIST,
                WS_VISIBLE
                    | WS_TABSTOP
                    | LVS_REPORT
                    | LVS_OWNERDATA
                    | LVS_SHAREIMAGELISTS
                    | LVS_SINGLESEL
                    | LVS_SHOWSELALWAYS,
            )?;
            let rail = scroll::create(window, list)?;
            let header = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
            SetWindowSubclass(list, Some(table_subclass), 1, header as usize);
            if !header.is_null() {
                let style = GetWindowLongPtrW(header, GWL_STYLE);
                SetWindowLongPtrW(header, GWL_STYLE, style | HDS_FULLDRAG as isize);
                SetWindowSubclass(header, Some(header_subclass), 1, 0);
            }
            SendMessageW(list, CCM_SETUNICODEFORMAT, 1, 0);
            SendMessageW(
                list,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                0,
                (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_HEADERDRAGDROP) as LPARAM,
            );
            SendMessageW(list, LVM_SETBKCOLOR, 0, LIST_BACKGROUND as LPARAM);
            SendMessageW(list, LVM_SETTEXTBKCOLOR, 0, LIST_BACKGROUND as LPARAM);
            SendMessageW(list, LVM_SETTEXTCOLOR, 0, COLOR_TEXT as LPARAM);
            for (index, (heading, width)) in COLUMNS.into_iter().enumerate() {
                let column = LVCOLUMNW {
                    mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                    cx: width,
                    fmt: if index > 0 { LVCFMT_RIGHT } else { LVCFMT_LEFT },
                    pszText: heading.cast_mut(),
                    ..Default::default()
                };
                SendMessageW(
                    list,
                    LVM_INSERTCOLUMNW,
                    index,
                    (&raw const column) as LPARAM,
                );
            }
            let (outgoing, requests) = mpsc::channel();
            let (results, incoming) = mpsc::channel();
            let destination = window as usize;
            let worker =
                std::thread::Builder::new()
                    .name("process-metrics".into())
                    .spawn(move || {
                        use windows_sys::Win32::System::Com::{
                            COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
                        };
                        let com = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) >= 0;
                        use windows_sys::Win32::System::Threading::{
                            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                        };
                        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                        let mut sampler = Sampler::default();
                        let mut services = services::Inventory::default();
                        let mut icons = Arc::new(Icons::default());
                        let mut autostart = Vec::new();
                        while let Ok(request) = requests.recv() {
                            let (
                                mut snapshot,
                                mut startup,
                                mut service_rows,
                                mut service_action_error,
                            ) = (None, None, None, None);
                            let sampled = matches!(request, Request::Sample(_));
                            match request {
                                Request::Close => break,
                                Request::Pause => {
                                    sampler.pause();
                                    continue;
                                }
                                Request::Services => service_rows = services.snapshot(true),
                                Request::ServiceAction(name, action) => {
                                    service_action_error = services::apply(&name, action)
                                        .err()
                                        .map(|error| format!("{name} · {error}"));
                                    service_rows = services.snapshot(true);
                                }
                                Request::Startup => {
                                    autostart = startup::entries();
                                    startup = Some(autostart.clone());
                                }
                                Request::Sample(page) => match page {
                                    Page::Performance | Page::Processes => {
                                        snapshot = sampler.snapshot(page == Page::Performance).ok()
                                    }
                                    Page::Services => {
                                        sampler.pause();
                                        service_rows = services.snapshot(false);
                                    }
                                    Page::Startup => sampler.pause(),
                                },
                            }

                            if com {
                                Icons::load(
                                    &mut icons,
                                    snapshot
                                        .iter()
                                        .flat_map(|snapshot| {
                                            snapshot
                                                .processes
                                                .iter()
                                                .filter(|row| row.foreground_app)
                                        })
                                        .filter_map(|row| row.path.as_ref())
                                        .chain(autostart.iter().filter_map(|row| row.path.as_ref()))
                                        .chain(
                                            snapshot
                                                .iter()
                                                .flat_map(|snapshot| snapshot.processes.iter())
                                                .filter_map(|row| row.path.as_ref()),
                                        ),
                                );
                            }
                            if results
                                .send(Update {
                                    sampled,
                                    snapshot,
                                    services: service_rows,
                                    service_action_error,
                                    startup,
                                    icons: icons.clone(),
                                })
                                .is_err()
                            {
                                break;
                            }
                            PostMessageW(destination as HWND, UPDATED, 0, 0);
                        }
                        drop(sampler);
                        if com {
                            CoUninitialize();
                        }
                    })?;
            let mut view = Self {
                window,
                search,
                summary,
                end,
                filter,
                title,
                caption_buttons,
                new_task,
                elevated,
                nav,
                nav_width: 0,
                list,
                header,
                rail,
                rows: Vec::new(),
                indices: Vec::new(),
                column: 0,
                descending: false,
                applications: false,
                at_work: false,
                sampling: false,
                outgoing,
                incoming,
                worker: Some(worker),
                system_cpu: None,
                system_ram: None,
                sample_ms: 0.0,
                page: Page::Processes,
                graphs: performance::Graphs::default(),
                memory: performance::Memory::default(),
                selected_graph: 0,
                graph_scroll: 0,
                graph_wheel_delta: 0,
                services: Vec::new(),
                service_error: None,
                restarting,
                startup: Vec::new(),
                icons: Arc::new(Icons::default()),
                trace_error: None,
                process_tree: tree::Tree::default(),
                expanded: HashSet::new(),
                fonts: theme::Fonts::new(0),
                column_rects: [RECT::default(); COLUMNS.len()],
                preferred_process_widths: [0; COLUMNS.len()],
                saved_layout: SavedLayout::load(),
                needs_column_fit: false,
                row_icon_size: (0, 0),
                paint_selection: -1,
                row_tiles: HashMap::new(),
                row_dc: null_mut(),
                table_right: 0,
                row_sizing: 0,
                shares: false,
                io_totals: [0.0; 2],
                search_brush: CreateSolidBrush(theme::BAR),
            };
            view.layout();
            view.restore_column_order();
            Ok((window, view))
        }
    }

    fn start(&mut self) {
        if self.sampling {
            return;
        }
        self.sampling = unsafe { SetTimer(self.window, REFRESH, 1000, None) } != 0;
        self.request();
    }

    fn stop(&mut self) {
        if self.sampling {
            let _ = self.outgoing.send(Request::Pause);
        }
        self.sampling = false;
        unsafe {
            KillTimer(self.window, REFRESH);
        }
    }

    fn request(&mut self) {
        if self.sampling && !self.at_work && self.page != Page::Startup {
            self.at_work = self.outgoing.send(Request::Sample(self.page)).is_ok();
        }
    }

    fn updated(&mut self) {
        while let Ok(update) = self.incoming.try_recv() {
            let service = self.selected_service().map(|row| row.name.clone());
            let selection = self.selected().map(|row| (row.pid, row.start));
            // A failed process snapshot can still carry valid service rows.
            // Only a completed Sample request releases the in-flight slot.
            if update.sampled {
                self.at_work = false;
            }
            if let Some(snapshot) = update.snapshot {
                let mut live = HashSet::with_capacity(snapshot.processes.len());
                self.io_totals = [0.0, 0.0];
                for row in &snapshot.processes {
                    live.insert((row.pid, row.start));
                    self.io_totals[0] += row.disk.unwrap_or_default();
                    self.io_totals[1] += row.network.unwrap_or_default();
                }
                self.expanded.retain(|pid| live.contains(pid));
                self.rows = snapshot.processes;
                self.system_cpu = snapshot.cpu;
                self.system_ram = snapshot.ram_percent;
                self.sample_ms = snapshot.elapsed_ms;
                self.memory = snapshot.memory;
                if self.trace_error != snapshot.trace_error {
                    self.trace_error = snapshot.trace_error;
                    unsafe {
                        ShowWindow(
                            self.elevated,
                            if self.page == Page::Processes && self.trace_error == Some(5) {
                                SW_SHOWNA
                            } else {
                                SW_HIDE
                            },
                        );
                    }
                    self.layout();
                }
                self.graphs.update(snapshot.graphs);
                self.selected_graph = self
                    .selected_graph
                    .min(self.graphs.series.len().saturating_sub(1));
                self.clamp_graph_scroll();
            }
            let has_services = update.services.is_some() || update.service_action_error.is_some();
            let has_startup = update.startup.is_some();
            if let Some(result) = update.services {
                match result {
                    Ok(rows) => {
                        self.services = rows;
                        self.service_error = None;
                    }
                    Err(error) => self.service_error = Some(error.to_string()),
                }
            }
            if update.service_action_error.is_some() {
                self.service_error = update.service_action_error;
            }
            if let Some(startup) = update.startup {
                self.startup = startup;
            }
            self.icons = update.icons;
            if (self.page != Page::Services || has_services)
                && (self.page != Page::Startup || has_startup)
            {
                self.rebuild(selection);
                self.select_service(service.as_deref());
            }
        }
    }

    fn tab(&mut self, page: Page) {
        if self.page == page {
            return;
        }
        let previous = self.page.columns().len();
        if matches!(page, Page::Startup | Page::Services) {
            let _ = self.outgoing.send(Request::Pause);
        }
        unsafe {
            SendMessageW(self.window, WM_SETREDRAW, 0, 0);
            SendMessageW(self.list, WM_SETREDRAW, 0, 0);
        }
        self.page = page;
        self.column = 0;
        self.descending = false;
        unsafe {
            for _ in 0..previous {
                SendMessageW(self.list, LVM_DELETECOLUMN, 0, 0);
            }
            for (index, (heading, width)) in page.columns().iter().copied().enumerate() {
                let column = LVCOLUMNW {
                    mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                    cx: width,
                    fmt: if (page == Page::Processes && index > 0)
                        || (page == Page::Services && index == 1)
                    {
                        LVCFMT_RIGHT
                    } else {
                        LVCFMT_LEFT
                    },
                    pszText: heading.cast_mut(),
                    ..Default::default()
                };
                SendMessageW(
                    self.list,
                    LVM_INSERTCOLUMNW,
                    index,
                    (&raw const column) as LPARAM,
                );
            }
            SetWindowTextW(self.title, NAV_ITEMS[page.index()].0);
            SetWindowTextW(self.search, w!(""));
            SetWindowTextW(
                self.new_task,
                if page == Page::Startup {
                    w!("Добавить в автозагрузку")
                } else {
                    w!("Новая задача…")
                },
            );
            SetWindowTextW(
                self.end,
                match page {
                    Page::Processes => w!("Завершить процесс"),
                    Page::Services => w!("Остановить"),
                    Page::Startup => w!("Настройки запуска"),
                    Page::Performance => w!("Производительность"),
                },
            );
            ShowWindow(
                self.elevated,
                if page == Page::Processes && self.trace_error == Some(5) {
                    SW_SHOWNA
                } else {
                    SW_HIDE
                },
            );
            let visible = if page == Page::Performance {
                SW_HIDE
            } else {
                SW_SHOWNA
            };
            for window in [self.search, self.list, self.rail, self.end] {
                ShowWindow(window, visible);
            }
            ShowWindow(
                self.filter,
                if matches!(page, Page::Processes | Page::Services) {
                    SW_SHOWNA
                } else {
                    SW_HIDE
                },
            );
            SetWindowTextW(
                self.filter,
                if page == Page::Services {
                    w!("Запустить")
                } else if self.applications {
                    w!("Приложения")
                } else {
                    w!("Все процессы")
                },
            );
            ShowWindow(
                self.restarting,
                if page == Page::Services {
                    SW_SHOWNA
                } else {
                    SW_HIDE
                },
            );
            if page == Page::Services {
                let _ = self.outgoing.send(Request::Services);
            }
            if page == Page::Startup {
                let _ = self.outgoing.send(Request::Startup);
            }
            for button in &self.nav {
                InvalidateRect(*button, null(), 1);
            }
            InvalidateRect(self.window, null(), 1);
        }
        self.layout();
        self.restore_column_order();
        self.rebuild(None);
        unsafe {
            if page != Page::Performance {
                SendMessageW(self.list, WM_SETREDRAW, 1, 0);
            }
            SendMessageW(self.window, WM_SETREDRAW, 1, 0);
            PostMessageW(self.window, PAGE_PAINT, 0, 0);
        }
    }

    fn layout(&mut self) {
        self.row_tiles.clear();
        let mut bounds = RECT::default();
        let dpi = unsafe { GetDpiForWindow(self.window) }.max(96) as i32;
        let px = |value| (value * dpi + 48) / 96;
        unsafe {
            if self.fonts.dpi != dpi {
                let fonts = theme::Fonts::new(dpi);
                for (control, font) in [
                    (self.search, fonts.normal),
                    (self.summary, fonts.small),
                    (self.title, fonts.title),
                    (self.list, fonts.normal),
                ] {
                    if !font.is_null() {
                        SendMessageW(control, WM_SETFONT, font as WPARAM, 1);
                    }
                }
                let inset = fonts.px(8);
                SendMessageW(
                    self.search,
                    EM_SETMARGINS,
                    (EC_LEFTMARGIN | EC_RIGHTMARGIN) as WPARAM,
                    (inset | (inset << 16)) as LPARAM,
                );
                self.fonts = fonts;
                self.nav_width = self.measure_navigation_width();
                self.measure_process_widths();
                let images = ImageList_Create(1, px(TABLE_ROW_SIZE), ILC_COLOR32, 1, 1);
                if images != 0 {
                    SendMessageW(
                        self.list,
                        LVM_SETIMAGELIST,
                        LVSIL_SMALL as usize,
                        images as LPARAM,
                    );
                    if self.row_sizing != 0 {
                        ImageList_Destroy(self.row_sizing);
                    }
                    self.row_sizing = images;
                }
            }
            GetClientRect(self.window, &mut bounds);
            let edge = px(16);
            let left = self.nav_width + px(18);
            let width = (bounds.right - left - edge).max(1);
            let actions = [
                (self.new_task, RUN_TASK),
                (self.filter, FILTER),
                (self.end, END_TASK),
                (self.restarting, RESTART_SERVICE),
            ];
            let count = match self.page {
                Page::Performance => 1,
                Page::Services => 4,
                Page::Processes => 3,
                Page::Startup => 2,
            };
            let actions = if self.page == Page::Startup {
                [actions[0], actions[2], actions[1], actions[3]]
            } else {
                actions
            };
            let gap = px(9);
            let dc = GetDC(self.window);
            let action_size = |id| {
                let text = if self.page == Page::Processes && id == FILTER {
                    "Только приложения"
                } else {
                    self.action_label(id)
                };
                (theme::text_width(dc, self.fonts.normal, text) + px(24)).max(px(100))
            };
            let mut caption_right = bounds.right - px(8);
            for &button in self.caption_buttons.iter().rev() {
                let button_width = px(chrome::BUTTON_WIDTH);
                MoveWindow(
                    button,
                    caption_right - button_width,
                    px(16),
                    button_width,
                    px(chrome::BUTTON_HEIGHT),
                    1,
                );
                caption_right -= button_width + px(chrome::BUTTON_GAP);
            }
            SetWindowTextW(
                self.caption_buttons[1],
                if IsZoomed(self.window) != 0 {
                    w!("Восстановить")
                } else {
                    w!("Развернуть")
                },
            );
            let mut action_right = caption_right - px(9);
            for &(button, command) in actions[..count].iter().rev() {
                let action_width = action_size(command);
                MoveWindow(
                    button,
                    action_right - action_width,
                    px(14),
                    action_width,
                    px(35),
                    1,
                );
                action_right -= action_width + gap;
            }
            let elevated_width = action_size(ELEVATE);
            let page_title = get_text(self.title);
            let title_space = (action_right - left).max(1);
            let large_title = theme::text_width(dc, self.fonts.title, &page_title) + px(4);
            let title_font = if title_space >= large_title {
                self.fonts.title
            } else {
                self.fonts.strong
            };
            let title_width_needed = theme::text_width(dc, title_font, &page_title) + px(4);
            ReleaseDC(self.window, dc);
            let has_search = self.page != Page::Performance;
            let search_in_header = has_search && title_space >= title_width_needed + gap + px(125);
            let search_left = if search_in_header {
                left + title_width_needed + gap
            } else {
                left
            };
            let title_width = if search_in_header {
                title_width_needed
            } else {
                title_space
            };
            SendMessageW(self.title, WM_SETFONT, title_font as WPARAM, 1);
            MoveWindow(self.title, left, px(14), title_width, px(35), 1);
            MoveWindow(
                self.elevated,
                bounds.right - edge - elevated_width,
                px(58),
                elevated_width,
                px(28),
                1,
            );
            for (index, button) in self.nav.iter().enumerate() {
                let top = if NAV + index == SETTINGS {
                    bounds.bottom - px(62)
                } else {
                    px(57 + index as i32 * 62)
                };
                MoveWindow(*button, px(8), top, self.nav_width - 2 * px(8), px(54), 1);
            }
            let search_width = if search_in_header {
                (action_right - search_left).clamp(1, px(275))
            } else {
                px(148)
            };
            MoveWindow(
                self.search,
                search_left,
                px(if search_in_header { 17 } else { 57 }),
                search_width,
                px(29),
                1,
            );
            let summary_left = if has_search && !search_in_header {
                left + search_width + gap
            } else {
                left
            };
            let summary_right = bounds.right
                - edge
                - if self.page == Page::Processes && self.trace_error == Some(5) {
                    elevated_width + gap
                } else {
                    0
                };
            MoveWindow(
                self.summary,
                summary_left,
                px(60),
                (summary_right - summary_left).max(1),
                px(22),
                1,
            );
            MoveWindow(
                self.list,
                left,
                px(91),
                width,
                (bounds.bottom - px(104)).max(1),
                1,
            );
            let gutter = self.table_gutter();
            self.fit_columns(width - gutter);
            self.needs_column_fit = false;
            scroll::layout(self.list);
        }
    }

    fn measure_navigation_width(&self) -> i32 {
        let longest = unsafe {
            let dc = GetDC(self.window);
            let width = NAV_ITEMS
                .iter()
                .map(|&(_, label)| theme::text_width(dc, self.fonts.small, label))
                .max()
                .unwrap_or_default();
            ReleaseDC(self.window, dc);
            width
        };
        let padding = 2 * self.fonts.px(8);
        (longest + 2 * padding + self.fonts.px(2)).max(self.fonts.px(theme::RAIL))
    }

    fn measure_process_widths(&mut self) {
        self.preferred_process_widths = COLUMNS.map(|(_, width)| self.fonts.px(width));
        unsafe {
            let dc = GetDC(self.list);
            if dc.is_null() {
                return;
            }
            for (index, (value, heading)) in PROCESS_WIDTH_SAMPLES.into_iter().enumerate() {
                let body = theme::text_width(dc, self.fonts.number, value) + self.fonts.px(20);
                let title = theme::text_width(dc, self.fonts.strong, heading) + self.fonts.px(35);
                let preferred = &mut self.preferred_process_widths[index + 1];
                *preferred = (*preferred).max(body).max(title);
            }
            ReleaseDC(self.list, dc);
        }
    }

    fn restore_column_order(&self) {
        let count = self.page.columns().len();
        if let Some(order) = self.saved_layout.order(self.page.index(), count) {
            unsafe {
                SendMessageW(
                    self.list,
                    LVM_SETCOLUMNORDERARRAY,
                    count,
                    order.as_ptr() as LPARAM,
                );
            }
        }
    }

    fn record_column_order(&mut self) {
        let count = self.page.columns().len();
        let mut order = [0; COLUMNS.len()];
        if count > 0
            && unsafe {
                SendMessageW(
                    self.list,
                    LVM_GETCOLUMNORDERARRAY,
                    count,
                    order.as_mut_ptr() as LPARAM,
                )
            } != 0
            && self
                .saved_layout
                .record_order(self.page.index(), &order[..count])
        {
            self.schedule_layout_save();
        }
    }

    fn table_gutter(&self) -> i32 {
        scroll::gutter(self.list)
    }

    fn fit_columns(&self, available: i32) {
        let columns = self.page.columns();
        if columns.is_empty() {
            return;
        }

        let mut widths = [0; COLUMNS.len()];
        let mut flexible = None;
        for (index, (_, preferred)) in columns.iter().copied().enumerate() {
            widths[index] = if let Some(width) = self.saved_layout.column(self.page.index(), index)
            {
                self.scale(width)
            } else {
                flexible.get_or_insert(index);
                if index == 0 {
                    self.scale(160)
                } else if self.page == Page::Processes {
                    self.preferred_process_widths[index]
                } else {
                    self.scale(preferred)
                }
            };
        }
        let spare = (available - widths.iter().sum::<i32>()).max(0);
        // Keep the saved widths as minimums when every column has been resized.
        widths[flexible.unwrap_or(0)] += spare;
        unsafe {
            for (index, &width) in widths.iter().take(columns.len()).enumerate() {
                if SendMessageW(self.list, LVM_GETCOLUMNWIDTH, index, 0) != width as isize {
                    SendMessageW(self.list, LVM_SETCOLUMNWIDTH, index, width as LPARAM);
                }
            }
        }
    }

    fn record_column(&mut self, index: usize, pixels: i32) {
        if index < self.page.columns().len() && pixels > 0 {
            let dpi = window_dpi(self.window);
            let width = ((i64::from(pixels) * 96 + i64::from(dpi / 2)) / i64::from(dpi))
                .min(i64::from(i32::MAX)) as i32;
            if self
                .saved_layout
                .record_column(self.page.index(), index, width)
            {
                self.needs_column_fit = true;
                self.schedule_layout_save();
            }
        }
    }

    fn schedule_layout_save(&self) {
        unsafe {
            SetTimer(self.window, SAVE_LAYOUT, 350, None);
        }
    }

    fn save_layout(&mut self) {
        unsafe {
            KillTimer(self.window, SAVE_LAYOUT);
        }
        let _ = self.saved_layout.flush();
    }

    fn save_and_fit_columns(&mut self) {
        if self.needs_column_fit {
            unsafe {
                let header = SendMessageW(self.list, LVM_GETHEADER, 0, 0) as HWND;
                if GetCapture() == header {
                    return;
                }
                let mut area = RECT::default();
                if GetWindowRect(self.list, &mut area) != 0 {
                    self.fit_columns(area.right - area.left - self.table_gutter());
                }
            }
            self.needs_column_fit = false;
        }
        scroll::layout(self.list);
        self.save_layout();
    }

    fn rebuild(&mut self, keep: Option<(u32, Option<u64>)>) {
        self.row_tiles.clear();
        let query = get_text(self.search).trim().to_lowercase();
        if self.page != Page::Processes {
            self.rebuild_page(&query);
            return;
        }
        let column = self.column;
        let descending = self.descending;
        // Process labels may come from file metadata and depend on branch size.
        // Resolve each sort key once, only for rows that actually participate.
        let keys: Vec<std::cell::OnceCell<String>> = if column == 0 {
            vec![std::cell::OnceCell::new(); self.rows.len()]
        } else {
            Vec::new()
        };
        let key = |i: usize, members: usize| {
            keys[i].get_or_init(|| self.process_label(&self.rows[i], members).to_lowercase())
        };
        let mut composed = tree::build(
            &self.rows,
            &query,
            self.applications,
            &self.expanded,
            |row, query| {
                row.name.to_lowercase().contains(query)
                    || self
                        .icons
                        .label(row.path.as_deref())
                        .is_some_and(|label| label.to_lowercase().contains(query))
            },
            |left, right, left_load, right_load| match column {
                0 => {
                    let value = key(left, left_load.members).cmp(key(right, right_load.members));
                    if descending { value.reverse() } else { value }
                }
                1..=5 => order_float(
                    left_load.resources.metrics[column - 1].available(),
                    right_load.resources.metrics[column - 1].available(),
                    descending,
                ),
                _ => Ordering::Equal,
            },
        );
        self.indices = std::mem::take(&mut composed.indices);
        self.process_tree = composed;
        unsafe {
            let current = SendMessageW(
                self.list,
                LVM_GETNEXTITEM,
                usize::MAX,
                LVNI_SELECTED as LPARAM,
            );
            let restored = keep.and_then(|id| {
                self.indices.iter().position(|&n| {
                    self.rows
                        .get(n)
                        .is_some_and(|row| (row.pid, row.start) == id)
                })
            });
            let current_count = SendMessageW(self.list, LVM_GETITEMCOUNT, 0, 0);
            let mask = LVIS_SELECTED | LVIS_FOCUSED;
            let changed = usize::try_from(current).ok() != restored;
            if changed && current >= 0 {
                let clear = LVITEMW {
                    stateMask: mask,
                    ..Default::default()
                };
                SendMessageW(
                    self.list,
                    LVM_SETITEMSTATE,
                    current as usize,
                    (&raw const clear) as LPARAM,
                );
            }
            if current_count != self.indices.len() as isize {
                SendMessageW(
                    self.list,
                    LVM_SETITEMCOUNT,
                    self.indices.len(),
                    (LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL) as LPARAM,
                );
            }
            if changed && let Some(position) = restored {
                let state = LVITEMW {
                    state: mask,
                    stateMask: mask,
                    ..Default::default()
                };
                SendMessageW(
                    self.list,
                    LVM_SETITEMSTATE,
                    position,
                    (&raw const state) as LPARAM,
                );
            }
            InvalidateRect(self.list, null(), 0);
            let trace = match self.trace_error {
                Some(5) => "Диск и сеть по процессам требуют прав администратора",
                Some(_) => "Сбор диска и сети по процессам недоступен",
                None => "",
            };
            let summary = if trace.is_empty() {
                format!(
                    "{} из {} процессов  ·  Сбор показаний {:.1} мс",
                    self.indices
                        .iter()
                        .filter(|&&index| index < self.rows.len())
                        .count(),
                    self.rows.len(),
                    self.sample_ms
                )
            } else {
                trace.to_owned()
            };
            SetWindowTextW(self.summary, wide(&summary).as_ptr());
            self.load_headers();
        }
    }

    fn load_headers(&self) {
        let header = unsafe { SendMessageW(self.list, LVM_GETHEADER, 0, 0) as HWND };
        unsafe {
            InvalidateRect(header, null(), 0);
        }
    }

    fn headline(&self, index: usize) -> Option<String> {
        if self.page != Page::Processes {
            return None;
        }
        match index {
            1 => self.system_cpu.map(|cpu| format!("{cpu:.0}%")),
            2 => self.system_ram.map(|ram| format!("{ram}%")),
            3 => self
                .graphs
                .series
                .iter()
                .filter(|series| series.reading.id.starts_with("disk:"))
                .map(|series| series.reading.value)
                .reduce(f64::max)
                .map(|busy| format!("{busy:.0}%")),
            4 => {
                let mut networks = self
                    .graphs
                    .series
                    .iter()
                    .filter(|series| series.reading.id.starts_with("net:"));
                let first = networks.next()?.reading.value;
                let total = first + networks.map(|series| series.reading.value).sum::<f64>();
                Some(format!("{:.1} Мбит/с", total * 0.000008).replace('.', ","))
            }
            5 => self
                .graphs
                .series
                .iter()
                .filter(|series| series.reading.id.starts_with("gpu:"))
                .map(|series| series.reading.value)
                .reduce(f64::max)
                .map(|usage| format!("{usage:.0}%")),
            _ => None,
        }
    }

    fn paint_header(&self, dc: HDC, area: RECT, index: usize) {
        let Some((label, _)) = self.page.columns().get(index) else {
            return;
        };
        let selected = self.column == index;
        theme::fill(dc, area, if selected { theme::SECTION } else { theme::BAR });
        theme::fill(
            dc,
            RECT {
                top: area.bottom - 1,
                ..area
            },
            theme::RULE,
        );
        theme::fill(
            dc,
            RECT {
                left: area.right - 1,
                ..area
            },
            theme::RULE,
        );
        let inset = self.scale(10);
        let arrow = selected && area.right - area.left >= self.scale(39);
        let text = RECT {
            left: area.left + if arrow { self.scale(23) } else { inset },
            right: area.right - inset,
            ..area
        };
        let label = unsafe {
            let mut length = 0;
            while *label.add(length) != 0 {
                length += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(*label, length))
        };
        let numbers = (self.page == Page::Processes && index > 0)
            || (self.page == Page::Services && index == 1);
        let align = if numbers { DT_RIGHT } else { DT_LEFT };
        if let Some(value) = self.headline(index) {
            theme::text(
                dc,
                self.fonts.strong,
                &value,
                RECT {
                    bottom: area.top + self.scale(24),
                    ..text
                },
                theme::TEXT,
                align,
            );
            theme::text(
                dc,
                self.fonts.small,
                &label,
                RECT {
                    top: area.top + self.scale(22),
                    ..text
                },
                theme::MUTED,
                align,
            );
        } else {
            theme::text(dc, self.fonts.normal, &label, text, theme::MUTED, align);
        }
        if arrow {
            let center = area.left + self.scale(11);
            let y = (area.top + area.bottom) / 2
                - if self.descending {
                    self.scale(2)
                } else {
                    -self.scale(2)
                };
            let sign = if self.descending { 1 } else { -1 };
            let unit = self.scale(3);
            for offset in -unit..=unit {
                let x = center + offset;
                let y = y + sign * (unit - offset.abs());
                theme::fill(
                    dc,
                    RECT {
                        left: x,
                        top: y,
                        right: x + 1,
                        bottom: y + 1,
                    },
                    theme::ACCENT,
                );
            }
        }
    }

    fn toggle_branch(&mut self, display_index: usize, expand: Option<bool>) {
        if self.page != Page::Processes || !get_text(self.search).trim().is_empty() {
            return;
        }
        let Some(&row_index) = self.indices.get(display_index) else {
            return;
        };
        let Some(branch) = self
            .process_tree
            .branches
            .get(row_index)
            .filter(|branch| branch.children)
        else {
            return;
        };
        let row = &self.rows[row_index];
        let id = (row.pid, row.start);
        if expand.unwrap_or(branch.closed) {
            self.expanded.insert(id);
        } else {
            self.expanded.remove(&id);
        }
        self.rebuild(Some(id));
    }

    fn action_label(&self, id: usize) -> &str {
        match id {
            RUN_TASK if self.page == Page::Startup => "＋  Добавить в автозагрузку",
            RUN_TASK => "＋  Новая задача",
            ELEVATE => "Включить диск и сеть…",
            FILTER if self.page == Page::Services => "Запустить",
            FILTER if self.applications => "Только приложения",
            FILTER => "Все процессы",
            END_TASK if self.page == Page::Startup => "Настройки запуска",
            END_TASK if self.page == Page::Services => "Остановить",
            RESTART_SERVICE => "Перезапуск",
            _ => "Завершить задачу",
        }
    }

    fn paint_button(&self, draw: &DRAWITEMSTRUCT) -> bool {
        let id = draw.CtlID as usize;
        if chrome::BUTTONS.iter().any(|&(command, _)| command == id) {
            chrome::paint_button(
                draw.hDC,
                &self.fonts,
                draw.rcItem,
                id,
                chrome::ButtonState {
                    pressed: draw.itemState & ODS_SELECTED != 0,
                    hot: chrome::button_is_hot(draw.hwndItem),
                    maximized: unsafe { IsZoomed(self.window) } != 0,
                },
            );
            return true;
        }
        let is_navigation = (NAV..NAV + NAV_ITEMS.len()).contains(&id);
        if !matches!(id, RUN_TASK | END_TASK | FILTER | ELEVATE | RESTART_SERVICE) && !is_navigation
        {
            return false;
        }
        let dc = draw.hDC;
        let rect = draw.rcItem;
        let pressed = draw.itemState & ODS_SELECTED != 0;
        let focused = draw.itemState & ODS_FOCUS != 0;
        if is_navigation {
            let index = id - NAV;
            let active = index == self.page.index();
            theme::fill(dc, rect, theme::BAR);
            if active
                || pressed
                || focused
                || (id == SETTINGS && chrome::button_is_hot(draw.hwndItem))
            {
                theme::rounded(dc, rect, self.scale(9), theme::SELECTED);
            }
            if active {
                theme::rounded(
                    dc,
                    RECT {
                        left: rect.left + self.scale(4),
                        top: rect.top + self.scale(7),
                        bottom: rect.top + self.scale(26),
                        right: rect.left + self.scale(6),
                    },
                    self.scale(2),
                    theme::ACCENT,
                );
            }
            let center = rect.left + (rect.right - rect.left - self.scale(20)) / 2;
            theme::glyph(
                dc,
                &self.fonts,
                index,
                center,
                rect.top + self.scale(5),
                if active { theme::ACCENT } else { theme::MUTED },
            );
            theme::text(
                dc,
                self.fonts.small,
                NAV_ITEMS[index].1,
                RECT {
                    left: rect.left + self.scale(8),
                    right: rect.right - self.scale(8),
                    top: rect.top + self.scale(28),
                    bottom: rect.bottom - self.scale(5),
                },
                if active { theme::TEXT } else { theme::MUTED },
                DT_CENTER,
            );
        } else {
            theme::fill(dc, rect, theme::WINDOW);
            let available = if self.page == Page::Services {
                service_action(id).is_none_or(|action| {
                    self.selected_service()
                        .is_some_and(|row| row.allows(action))
                })
            } else {
                id != END_TASK || self.page != Page::Processes || self.selected().is_some()
            };
            let color = if pressed || id == RUN_TASK {
                theme::SELECTED
            } else {
                theme::BAR
            };
            theme::rounded(dc, rect, self.scale(8), color);
            theme::text(
                dc,
                self.fonts.normal,
                self.action_label(id),
                RECT {
                    left: rect.left + self.scale(10),
                    right: rect.right - self.scale(10),
                    ..rect
                },
                if !available {
                    theme::MUTED
                } else if id == RUN_TASK {
                    theme::ACCENT
                } else {
                    theme::TEXT
                },
                DT_CENTER,
            );
            if focused {
                theme::keyboard_focus(dc, rect);
            }
        }
        true
    }

    fn rebuild_page(&mut self, query: &str) {
        let matches = |name: &str| query.is_empty() || name.to_lowercase().contains(query);
        let column = self.column;
        let descending = self.descending;
        let sort = |order: Ordering| if descending { order.reverse() } else { order };
        let summary = match self.page {
            Page::Performance => {
                self.indices.clear();
                unsafe {
                    InvalidateRect(self.window, &self.chart_area(), 0);
                }
                "Графики ресурсов компьютера · обновление раз в секунду".to_owned()
            }
            Page::Services => {
                self.indices = self
                    .services
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| {
                        matches(&row.name)
                            || matches(&row.description)
                            || matches(row.status())
                            || row.group.as_deref().is_some_and(matches)
                            || (!query.is_empty() && row.pid > 0 && row.pid.to_string() == query)
                    })
                    .map(|(index, _)| index)
                    .collect();
                self.indices.sort_by(|&a, &b| {
                    let (left, right) = (&self.services[a], &self.services[b]);
                    sort(match column {
                        1 => left.pid.cmp(&right.pid),
                        2 => left.description.cmp(&right.description),
                        3 => left.status().cmp(right.status()),
                        4 => left.group.cmp(&right.group),
                        _ => left
                            .name
                            .to_ascii_lowercase()
                            .cmp(&right.name.to_ascii_lowercase()),
                    })
                });
                self.service_error
                    .clone()
                    .unwrap_or_else(|| format!("Служб найдено · {}", self.indices.len()))
            }
            Page::Startup => {
                self.indices = self
                    .startup
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| matches(&row.name))
                    .map(|(index, _)| index)
                    .collect();
                self.indices.sort_by(|&a, &b| {
                    let (left, right) = (&self.startup[a], &self.startup[b]);
                    sort(match column {
                        1 => left.source.cmp(right.source),
                        2 => left.enabled.cmp(&right.enabled),
                        _ => left.name.to_lowercase().cmp(&right.name.to_lowercase()),
                    })
                });
                format!(
                    "Реестр и папки автозагрузки Windows · записей: {}",
                    self.indices.len()
                )
            }
            Page::Processes => return,
        };
        unsafe {
            SendMessageW(
                self.list,
                LVM_SETITEMCOUNT,
                self.indices.len(),
                (LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL) as LPARAM,
            );
            InvalidateRect(self.list, null(), 0);
            SetWindowTextW(self.summary, wide(&summary).as_ptr());
        }
    }

    fn scale(&self, value: i32) -> i32 {
        (value * unsafe { GetDpiForWindow(self.window) }.max(96) as i32 + 48) / 96
    }

    fn chart_area(&self) -> RECT {
        let mut area = RECT::default();
        unsafe {
            GetClientRect(self.window, &mut area);
        }
        area.left = self.nav_width + self.scale(18);
        area.top = self.scale(92);
        area.bottom -= self.scale(12);
        area
    }

    fn chart_click(&mut self, x: i32, y: i32) {
        if self.page != Page::Performance {
            return;
        }
        let area = self.chart_area();
        let sidebar = self.chart_sidebar();
        if x >= sidebar.left && x < sidebar.right && y >= sidebar.top && y < sidebar.bottom {
            let index =
                self.graph_scroll + ((y - area.top) / self.scale(charts::ROW_HEIGHT)) as usize;
            if index < self.graphs.series.len() && index != self.selected_graph {
                self.selected_graph = index;
                unsafe {
                    InvalidateRect(self.window, &area, 0);
                }
            }
        }
    }

    fn chart_sidebar(&self) -> RECT {
        let area = self.chart_area();
        RECT {
            right: area.left + self.scale(charts::RESOURCE_WIDTH + 18),
            bottom: area.top + self.graph_capacity() as i32 * self.scale(charts::ROW_HEIGHT),
            ..area
        }
    }

    fn graph_capacity(&self) -> usize {
        let area = self.chart_area();
        ((area.bottom - area.top - self.scale(12)) / self.scale(charts::ROW_HEIGHT)).max(0) as usize
    }

    fn max_graph_scroll(&self) -> usize {
        self.graphs
            .series
            .len()
            .saturating_sub(self.graph_capacity())
    }

    fn clamp_graph_scroll(&mut self) {
        self.graph_scroll = self.graph_scroll.min(self.max_graph_scroll());
    }

    fn chart_wheel(&mut self, delta: i16, mut point: POINT) {
        if self.page != Page::Performance || self.max_graph_scroll() == 0 {
            self.graph_wheel_delta = 0;
            return;
        }
        let sidebar = self.chart_sidebar();
        if unsafe { ScreenToClient(self.window, &mut point) } == 0
            || point.x < sidebar.left
            || point.x >= sidebar.right
            || point.y < sidebar.top
            || point.y >= sidebar.bottom
        {
            return;
        }
        self.graph_wheel_delta += i32::from(delta);
        let lines = self.graph_wheel_delta / WHEEL_DELTA as i32;
        self.graph_wheel_delta %= WHEEL_DELTA as i32;
        let next = self
            .graph_scroll
            .saturating_add_signed(-(lines as isize))
            .min(self.max_graph_scroll());
        if next != self.graph_scroll {
            self.graph_scroll = next;
            unsafe {
                InvalidateRect(self.window, &sidebar, 0);
            }
        }
    }

    fn paint(&self, dc: HDC) {
        let mut client = RECT::default();
        unsafe {
            GetClientRect(self.window, &mut client);
        }
        theme::fill(
            dc,
            RECT {
                right: self.nav_width,
                ..client
            },
            theme::BAR,
        );
        theme::fill(
            dc,
            RECT {
                left: self.nav_width - 1,
                right: self.nav_width,
                ..client
            },
            theme::RULE,
        );
        unsafe {
            let icon = GetClassLongPtrW(self.window, GCLP_HICON) as HICON;
            if !icon.is_null() {
                let side = self.scale(26);
                DrawIconEx(
                    dc,
                    (self.nav_width - side) / 2,
                    self.scale(17),
                    icon,
                    side,
                    side,
                    0,
                    null_mut(),
                    DI_NORMAL,
                );
            }
        }
        if self.page != Page::Performance {
            return;
        }
        let rect = self.chart_area();
        let mut clip = RECT::default();
        let mut dirty = RECT::default();
        unsafe {
            GetClipBox(dc, &mut clip);
            if IntersectRect(&mut dirty, &rect, &clip) == 0 {
                return;
            }
            let mut buffer_dc = null_mut();
            let buffer =
                BeginBufferedPaint(dc, &dirty, BPBF_COMPATIBLEBITMAP, null(), &mut buffer_dc);
            let surface = if buffer == 0 { dc } else { buffer_dc };
            charts::fill(surface, rect, BACKGROUND);
            let font = SelectObject(surface, self.fonts.normal);
            charts::draw(
                surface,
                rect,
                &self.fonts,
                &self.graphs,
                self.selected_graph,
                self.graph_scroll,
                &self.memory,
            );
            SelectObject(surface, font);
            if buffer != 0 {
                EndBufferedPaint(buffer, 1);
            }
        }
    }

    fn read_column_rects(&mut self) {
        let mut client = RECT::default();
        let mut origin = POINT::default();
        unsafe {
            GetClientRect(self.list, &mut client);
            MapWindowPoints(self.header, self.list, &mut origin, 1);
        }
        let old_columns = self.column_rects;
        let old_right = self.table_right;
        self.table_right = client.right;
        self.column_rects.fill(RECT::default());
        for index in 0..self.page.columns().len() {
            let mut item = RECT::default();
            if unsafe {
                SendMessageW(
                    self.header,
                    HDM_GETITEMRECT,
                    index,
                    (&raw mut item) as LPARAM,
                )
            } != 0
            {
                item.left += origin.x;
                item.right += origin.x;
                self.column_rects[index] = item;
            }
        }
        if old_right != self.table_right
            || old_columns
                .iter()
                .zip(&self.column_rects)
                .any(|(a, b)| a.left != b.left || a.right != b.right)
        {
            self.row_tiles.clear();
        }
    }

    fn process_cell(&mut self, draw: &mut NMLVCUSTOMDRAW) -> LRESULT {
        let stage = draw.nmcd.dwDrawStage;
        if stage == CDDS_PREPAINT {
            self.read_column_rects();
            let (mut width, mut height) = (0, 0);
            if self.icons.images != 0 {
                unsafe {
                    ImageList_GetIconSize(self.icons.images as HIMAGELIST, &mut width, &mut height);
                }
            }
            self.row_icon_size = (width, height);
            self.paint_selection = unsafe {
                SendMessageW(
                    self.list,
                    LVM_GETNEXTITEM,
                    usize::MAX,
                    LVNI_SELECTED as LPARAM,
                )
            };
            return CDRF_NOTIFYITEMDRAW as LRESULT;
        }
        if stage != CDDS_ITEMPREPAINT {
            return CDRF_DODEFAULT as LRESULT;
        }
        let Some(&index) = self.indices.get(draw.nmcd.dwItemSpec) else {
            return CDRF_DODEFAULT as LRESULT;
        };
        let dc = draw.nmcd.hdc;
        let mut bounds = RECT {
            left: LVIR_BOUNDS as i32,
            ..Default::default()
        };
        let mut row = if unsafe {
            SendMessageW(
                self.list,
                LVM_GETITEMRECT,
                draw.nmcd.dwItemSpec,
                (&raw mut bounds) as LPARAM,
            )
        } != 0
        {
            bounds
        } else {
            draw.nmcd.rc
        };
        row.left = 0;
        row.right = self.table_right;
        if row.bottom <= row.top {
            return CDRF_DODEFAULT as LRESULT;
        }
        let section = self.page == Page::Processes
            && matches!(index, tree::APPLICATIONS | tree::BACKGROUND | tree::WINDOWS);
        let selected = !section && self.paint_selection == draw.nmcd.dwItemSpec as isize;
        let focused = selected && draw.nmcd.uItemState & CDIS_FOCUS != 0;
        // A wheel gesture keeps most previously painted rows in view. Reuse
        // their pixels until a new snapshot, layout change or selection.
        if self.page == Page::Processes && row.right > row.left && row.right <= 4096 {
            let width = row.right - row.left;
            let height = row.bottom - row.top;
            let key = (draw.nmcd.dwItemSpec, selected, focused);
            unsafe {
                if self.row_dc.is_null() {
                    self.row_dc = CreateCompatibleDC(dc);
                }
                if !self.row_dc.is_null() {
                    let cached = self.row_tiles.get(&key);
                    if let Some(tile) = cached {
                        let old = SelectObject(self.row_dc, tile.0);
                        BitBlt(
                            dc,
                            row.left,
                            row.top,
                            width,
                            height,
                            self.row_dc,
                            0,
                            0,
                            SRCCOPY,
                        );
                        SelectObject(self.row_dc, old);
                        return CDRF_SKIPDEFAULT as LRESULT;
                    }
                    if self.row_tiles.len() >= 64 {
                        self.row_tiles.clear();
                    }
                    let bitmap = CreateCompatibleBitmap(dc, width, height);
                    if !bitmap.is_null() {
                        let old = SelectObject(self.row_dc, bitmap);
                        let mut origin = POINT::default();
                        SetViewportOrgEx(self.row_dc, -row.left, -row.top, &mut origin);
                        self.draw_table_row(self.row_dc, row, index, section, selected, focused);
                        SetViewportOrgEx(self.row_dc, origin.x, origin.y, null_mut());
                        BitBlt(
                            dc,
                            row.left,
                            row.top,
                            width,
                            height,
                            self.row_dc,
                            0,
                            0,
                            SRCCOPY,
                        );
                        SelectObject(self.row_dc, old);
                        self.row_tiles.insert(key, RowTile(bitmap));
                        return CDRF_SKIPDEFAULT as LRESULT;
                    }
                }
            }
        }
        self.draw_table_row(dc, row, index, section, selected, focused);
        CDRF_SKIPDEFAULT as LRESULT
    }

    fn draw_table_row(
        &self,
        dc: HDC,
        row: RECT,
        index: usize,
        section: bool,
        selected: bool,
        focused: bool,
    ) {
        let px = |value| self.fonts.px(value);
        let inset = px(9);
        let base = if selected {
            theme::SELECTED
        } else if section {
            theme::SECTION
        } else {
            theme::SURFACE
        };
        theme::fill(dc, row, base);
        let content = RECT {
            bottom: row.bottom - 1,
            ..row
        };
        if section {
            let inset = px(12);
            theme::text(
                dc,
                self.fonts.strong,
                &self.cell(index, 0),
                RECT {
                    left: row.left + inset,
                    right: row.right - inset,
                    ..content
                },
                theme::ACCENT,
                DT_LEFT,
            );
        } else {
            let branch = (self.page == Page::Processes).then(|| self.process_tree.branches[index]);
            for column in 0..self.page.columns().len() {
                let RECT { left, right, .. } = self.column_rects[column];
                if right <= 0 || left >= row.right || right <= left {
                    continue;
                }
                let cell = RECT { left, right, ..row };
                if !selected
                    && column > 0
                    && let Some(branch) = branch
                    && let Some(value) = branch.resources.metrics[column - 1].available()
                {
                    let scale =
                        [30.0, 2_500_000_000.0, 30_000_000.0, 12_000_000.0, 100.0][column - 1];
                    let heat = ((value / scale).clamp(0.0, 1.0).sqrt() * 52.0).round() as u32;
                    let heatmap =
                        ((43 + heat) << 16) | ((30 + heat * 3 / 4) << 8) | (21 + heat / 3);
                    theme::fill(dc, cell, heatmap);
                }
                let mut text = RECT {
                    left: left + inset,
                    right: right - inset,
                    ..content
                };
                if column == 0 && self.page != Page::Services {
                    let middle = (content.top + content.bottom) / 2;
                    let depth = branch.map_or(0, |branch| branch.depth.min(14));
                    let indent = px(depth as i32 * 13);
                    let x = text.left + indent;
                    if let Some(branch) = branch.filter(|branch| branch.children) {
                        let p = px(4);
                        let points = if branch.closed {
                            [
                                POINT { x, y: middle - p },
                                POINT {
                                    x: x + p,
                                    y: middle,
                                },
                                POINT { x, y: middle + p },
                            ]
                        } else {
                            [
                                POINT {
                                    x: x - p,
                                    y: middle - 2,
                                },
                                POINT {
                                    x,
                                    y: middle + p - 2,
                                },
                                POINT {
                                    x: x + p,
                                    y: middle - 2,
                                },
                            ]
                        };
                        theme::stroke(dc, &points, theme::MUTED, px(2).max(1));
                    }
                    let (icon_width, icon_height) = self.row_icon_size;
                    let icon_x = x + px(25) - icon_width / 2;
                    let icon_y = middle - icon_height / 2;
                    if icon_width > 0
                        && icon_x + icon_width <= text.right
                        && icon_height <= content.bottom - content.top
                    {
                        let icon = self.row_icon(index);
                        if icon >= 0 {
                            unsafe {
                                ImageList_Draw(
                                    self.icons.images as HIMAGELIST,
                                    icon,
                                    dc,
                                    icon_x,
                                    icon_y,
                                    ILD_TRANSPARENT,
                                );
                            }
                        }
                    }
                    text.left = x + px(41);
                }
                let value = self.cell(index, column as i32);
                let number = (self.page == Page::Processes && column > 0)
                    || (self.page == Page::Services && column == 1);
                if text.right > text.left {
                    theme::text(
                        dc,
                        if number {
                            self.fonts.number
                        } else if self.page == Page::Processes && column == 0 {
                            self.fonts.name
                        } else {
                            self.fonts.normal
                        },
                        &value,
                        text,
                        if value == "—" || (column == 1 && self.page == Page::Processes) {
                            theme::MUTED
                        } else {
                            theme::TEXT
                        },
                        if number { DT_RIGHT } else { DT_LEFT },
                    );
                }
                theme::fill(
                    dc,
                    RECT {
                        left: right - 1,
                        ..cell
                    },
                    theme::RULE,
                );
            }
        }
        theme::fill(
            dc,
            RECT {
                top: row.bottom - 1,
                ..row
            },
            theme::RULE,
        );
        if focused {
            theme::outline(dc, row);
        }
    }

    fn selected(&self) -> Option<&Process> {
        if self.page != Page::Processes {
            return None;
        }
        let row = unsafe {
            SendMessageW(
                self.list,
                LVM_GETNEXTITEM,
                usize::MAX,
                LVNI_SELECTED as LPARAM,
            )
        };
        let index = *self.indices.get(usize::try_from(row).ok()?)?;
        self.rows.get(index)
    }

    fn selected_service(&self) -> Option<&services::Service> {
        if self.page != Page::Services {
            return None;
        }
        let row = unsafe {
            SendMessageW(
                self.list,
                LVM_GETNEXTITEM,
                usize::MAX,
                LVNI_SELECTED as LPARAM,
            )
        };
        self.indices
            .get(row as usize)
            .and_then(|&index| self.services.get(index))
    }

    fn select_service(&self, name: Option<&str>) {
        if self.page != Page::Services {
            return;
        }
        let row = name.and_then(|name| {
            self.indices
                .iter()
                .position(|&index| self.services[index].name == name)
        });
        let state = LVITEMW {
            stateMask: LVIS_SELECTED,
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                self.list,
                LVM_SETITEMSTATE,
                usize::MAX,
                (&raw const state) as LPARAM,
            );
            if let Some(row) = row {
                let state = LVITEMW {
                    state: LVIS_SELECTED,
                    ..state
                };
                SendMessageW(
                    self.list,
                    LVM_SETITEMSTATE,
                    row,
                    (&raw const state) as LPARAM,
                );
            }
            for button in [self.filter, self.end, self.restarting] {
                InvalidateRect(button, null(), 0);
            }
        }
    }

    fn refresh_view(&mut self) {
        let service = self.selected_service().map(|row| row.name.clone());
        let keep = self.selected().map(|row| (row.pid, row.start));
        self.rebuild(keep);
        self.select_service(service.as_deref());
    }

    fn row_icon(&self, index: usize) -> i32 {
        let path = match self.page {
            Page::Processes => self.rows.get(index).and_then(|row| row.path.as_deref()),
            Page::Services => None,
            Page::Startup => self.startup.get(index).and_then(|row| row.path.as_deref()),
            Page::Performance => None,
        };
        self.icons.index(path)
    }

    fn process_label<'a>(&'a self, row: &'a Process, members: usize) -> &'a str {
        if row.foreground_app || members > 1 {
            self.icons.label(row.path.as_deref()).unwrap_or(&row.name)
        } else {
            &row.name
        }
    }

    fn cell(&self, index: usize, column: i32) -> String {
        match self.page {
            Page::Processes
                if matches!(index, tree::APPLICATIONS | tree::BACKGROUND | tree::WINDOWS) =>
            {
                if column != 0 {
                    return String::new();
                }
                if index == tree::APPLICATIONS {
                    format!("Приложения ({})", self.process_tree.applications)
                } else if index == tree::BACKGROUND {
                    format!("Фоновые процессы ({})", self.process_tree.background)
                } else {
                    format!("Процессы Windows ({})", self.process_tree.windows)
                }
            }
            Page::Processes => {
                let row = &self.rows[index];
                let branch = self.process_tree.branches[index];
                match column {
                    0 => {
                        let label = self.process_label(row, branch.members);
                        if branch.children {
                            format!("{label}  ({})", branch.members)
                        } else {
                            label.to_owned()
                        }
                    }
                    1..=5 => self.resource_value(branch.resources, (column - 1) as usize),
                    _ => String::new(),
                }
            }
            Page::Services => {
                let row = &self.services[index];
                match column {
                    0 => format!("⚙  {}", row.name),
                    1 if row.pid != 0 => row.pid.to_string(),
                    2 => row.description.clone(),
                    3 => row.status().into(),
                    4 => row.group.clone().unwrap_or_default(),
                    _ => String::new(),
                }
            }
            Page::Startup => {
                let row = &self.startup[index];
                match column {
                    0 => row.name.clone(),
                    1 => row.source.into(),
                    2 => match row.enabled {
                        Some(true) => "Включено",
                        Some(false) => "Отключено",
                        None => "—",
                    }
                    .into(),
                    _ => String::new(),
                }
            }
            Page::Performance => String::new(),
        }
    }

    fn resource_value(&self, resources: tree::Resources, index: usize) -> String {
        let metric = resources.metrics[index];
        let Some(value) = metric.available() else {
            return "—".into();
        };
        let formatted = if self.shares && (1..=3).contains(&index) {
            let total = if index == 1 {
                self.memory.total as f64
            } else {
                self.io_totals[index - 2]
            };
            if total <= 0.0 {
                return "—".into();
            }
            format!("{:.1}%", value * 100.0 / total)
        } else {
            match index {
                0 | 4 if value < 0.05 => "0%".to_owned(),
                0 | 4 => format!("{value:.1}%"),
                1 => performance::bytes(value as u64),
                2 => performance::disk_rate(value),
                3 if value == 0.0 => "0 кбит/с".to_owned(),
                3 if value >= 125_000.0 => format!("{:.1} Мбит/с", value * 0.000008),
                3 => format!("{:.1} кбит/с", value * 0.008),
                _ => String::new(),
            }
        };
        formatted.replace('.', ",")
    }

    fn display(&self, item: &mut LVITEMW) {
        let Some(&row) = self.indices.get(item.iItem as usize) else {
            return;
        };
        if item.mask & LVIF_IMAGE != 0 {
            item.iImage = self.row_icon(row);
        }
        if item.mask & LVIF_TEXT == 0 || item.pszText.is_null() || item.cchTextMax <= 0 {
            return;
        }
        let text = self.cell(row, item.iSubItem);
        let encoded = text
            .encode_utf16()
            .take(item.cchTextMax.saturating_sub(1) as usize)
            .chain([0]);
        for (index, value) in encoded.enumerate() {
            unsafe {
                item.pszText.add(index).write(value);
            }
        }
    }
}

fn service_action(id: usize) -> Option<services::Action> {
    match id {
        FILTER => Some(services::Action::Start),
        END_TASK => Some(services::Action::Stop),
        RESTART_SERVICE => Some(services::Action::Restart),
        _ => None,
    }
}

fn control_service(id: usize) {
    with_ui(|ui| {
        if ui.page == Page::Services
            && let Some(action) = service_action(id)
            && let Some(row) = ui.selected_service().filter(|row| row.allows(action))
        {
            let _ = ui
                .outgoing
                .send(Request::ServiceAction(row.name.clone(), action));
        }
    });
}

fn open_file_properties(owner: HWND, path: &std::path::Path) -> io::Result<()> {
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_FLAG_NO_UI, SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW, ShellExecuteExW,
    };

    let target: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut execute = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST | SEE_MASK_FLAG_NO_UI,
        hwnd: owner,
        lpVerb: w!("properties"),
        lpFile: target.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut execute) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn run_action() {
    let mut page = Page::Processes;
    with_ui(|ui| page = ui.page);
    match page {
        Page::Processes => end_selected(),
        Page::Services => control_service(END_TASK),
        Page::Startup => startup::open_settings(),
        Page::Performance => {}
    }
}

fn choose_task(window: HWND) {
    let mut page = Page::Processes;
    with_ui(|ui| page = ui.page);
    let startup_page = page == Page::Startup;
    let mut name = vec![0u16; 32768];
    let filters: Vec<u16> = "Приложения (*.exe)\0*.exe\0\0".encode_utf16().collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: window,
        lpstrFilter: filters.as_ptr(),
        lpstrFile: name.as_mut_ptr(),
        nMaxFile: name.len() as u32,
        lpstrTitle: if startup_page {
            w!("Добавить программу в автозагрузку")
        } else {
            w!("Выбрать приложение для запуска")
        },
        Flags: OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut dialog) } != 0 {
        let length = name
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(name.len());
        let path = std::ffi::OsString::from_wide(&name[..length]);
        if startup_page {
            match startup::add(std::path::Path::new(&path)) {
                Ok(()) => with_ui(|ui| {
                    unsafe { SetWindowTextW(ui.search, w!("")) };
                    let _ = ui.outgoing.send(Request::Startup);
                }),
                Err(problem) => error(&problem.to_string()),
            }
        } else if let Err(problem) = std::process::Command::new(path).spawn() {
            error(&problem.to_string());
        }
    }
}

fn elevate(window: HWND) {
    let Ok(path) = std::env::current_exe() else {
        return;
    };
    let filename: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let result = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            window,
            w!("runas"),
            filename.as_ptr(),
            instance::REPLACE,
            null(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize > 32 {
        unsafe {
            PostMessageW(window, WM_CLOSE, 0, 0);
        }
    }
}

fn settings_menu(window: HWND) {
    let mut button = RECT::default();
    if unsafe { GetWindowRect(GetDlgItem(window, SETTINGS as i32), &mut button) } == 0 {
        return;
    }
    let enabled = super::integration::enabled();
    let point = POINT {
        x: button.left,
        y: button.top,
    };
    if menu::show_settings(window, point, enabled.as_ref().is_ok_and(|value| *value))
        && let Err(problem) = enabled.and_then(|active| super::integration::change(window, !active))
    {
        error(&problem.to_string());
    }
}

fn filter_action() {
    control_service(FILTER);
    with_ui(|ui| {
        if ui.page == Page::Processes {
            ui.applications = !ui.applications;
            unsafe {
                SetWindowTextW(
                    ui.filter,
                    if ui.applications {
                        w!("Приложения")
                    } else {
                        w!("Все процессы")
                    },
                );
            }
            ui.refresh_view();
        }
    });
}

fn order_float(left: Option<f64>, right: Option<f64>, descending: bool) -> Ordering {
    match (left, right) {
        (Some(a), Some(b)) if descending => b.total_cmp(&a),
        (Some(a), Some(b)) => a.total_cmp(&b),
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        _ => Ordering::Equal,
    }
}

#[test]
fn unavailable_metrics_follow_real_zeroes_in_both_directions() {
    for descending in [true, false] {
        let mut samples = [None, Some(0.), Some(2.)];
        samples.sort_by(|a, b| order_float(*a, *b, descending));
        assert_eq!(samples[2], None);
        assert_eq!(samples[0], Some(if descending { 2. } else { 0. }));
    }
}

fn table_menu(window: HWND, display: Option<usize>, point: Option<POINT>) {
    let mut target = None;
    with_ui(|ui| {
        if !matches!(ui.page, Page::Processes | Page::Startup) {
            return;
        }
        let display = match display {
            Some(display) => display,
            None => {
                let selected = unsafe {
                    SendMessageW(
                        ui.list,
                        LVM_GETNEXTITEM,
                        usize::MAX,
                        LVNI_SELECTED as LPARAM,
                    )
                };
                let Ok(display) = usize::try_from(selected) else {
                    return;
                };
                display
            }
        };
        let Some(&index) = ui.indices.get(display) else {
            return;
        };
        let mut point = point.unwrap_or_else(|| {
            let mut bounds = RECT::default();
            unsafe {
                SendMessageW(
                    ui.list,
                    LVM_GETITEMRECT,
                    display,
                    (&raw mut bounds) as LPARAM,
                );
            }
            POINT {
                x: ui.scale(28),
                y: bounds.bottom,
            }
        });
        unsafe {
            ClientToScreen(ui.list, &mut point);
            let mask = LVIS_SELECTED | LVIS_FOCUSED;
            let clear = LVITEMW {
                stateMask: mask,
                ..Default::default()
            };
            SendMessageW(
                ui.list,
                LVM_SETITEMSTATE,
                usize::MAX,
                (&raw const clear) as LPARAM,
            );
            let marker = LVITEMW {
                state: mask,
                stateMask: mask,
                ..Default::default()
            };
            SendMessageW(
                ui.list,
                LVM_SETITEMSTATE,
                display,
                (&raw const marker) as LPARAM,
            );
        }
        target = Some((ui.page, index, point));
    });
    match target {
        Some((Page::Startup, index, point)) => startup_menu(window, index, point),
        Some((Page::Processes, index, point)) => process_menu(window, index, point),
        _ => {}
    }
}

fn startup_menu(window: HWND, index: usize, point: POINT) {
    let mut entry = None;
    with_ui(|ui| entry = ui.startup.get(index).cloned());
    let Some(entry) = entry else { return };
    let enabled = entry.enabled.unwrap_or(true);
    if menu::show_startup(window, point, enabled) {
        if let Err(problem) = startup::set_enabled(&entry, !enabled) {
            error(&problem.to_string());
        }
        with_ui(|ui| {
            let _ = ui.outgoing.send(Request::Startup);
        });
    }
}

fn process_menu(window: HWND, index: usize, point: POINT) {
    let mut selection = None;
    with_ui(|ui| {
        if let Some(row) = ui.rows.get(index).cloned() {
            selection = Some((row, ui.process_tree.branches[index], ui.shares));
        }
    });
    let Some((row, branch, shares)) = selection else {
        return;
    };
    let actionable = row.start.is_some() && row.pid > 4 && row.pid != std::process::id();
    let command = menu::show(
        window,
        point,
        branch.children.then_some(branch.closed),
        shares,
        row.path.is_some(),
        actionable,
    );
    match command {
        menu::BRANCH => with_ui(|ui| {
            let display = ui.indices.iter().position(|&index| {
                ui.rows
                    .get(index)
                    .is_some_and(|item| item.pid == row.pid && item.start == row.start)
            });
            if let Some(display) = display {
                ui.toggle_branch(display, Some(branch.closed));
            }
        }),
        menu::END => {
            if let Some(start) = row.start {
                end_process(row.pid, start);
            }
        }
        menu::VALUES | menu::SHARES => with_ui(|ui| {
            ui.shares = command == menu::SHARES;
            ui.refresh_view();
        }),
        menu::DETAILS => {
            let path = row
                .path
                .as_deref()
                .map_or_else(|| "—".into(), |path| path.to_string_lossy());
            let message = wide(&format!(
                "{}\n\nPID: {}\nРодительский PID: {}\n\n{}",
                row.name, row.pid, row.parent, path
            ));
            unsafe {
                MessageBoxW(
                    window,
                    message.as_ptr(),
                    w!("Сведения о процессе"),
                    MB_OK | MB_ICONINFORMATION,
                );
            }
        }
        menu::PROPERTIES => {
            if let Some(path) = row.path.as_deref()
                && let Err(cause) = open_file_properties(window, path)
            {
                error(&format!(
                    "Не удалось открыть свойства файла «{}».\n\n{cause}",
                    row.name
                ));
            }
        }
        menu::LOCATION => {
            if let Some(path) = row.path.as_ref() {
                let path = path.parent().unwrap_or(path);
                let target: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
                if unsafe {
                    windows_sys::Win32::UI::Shell::ShellExecuteW(
                        window,
                        w!("open"),
                        target.as_ptr(),
                        null(),
                        null(),
                        SW_SHOWNORMAL,
                    )
                } as isize
                    <= 32
                {
                    error("Windows не удалось открыть выбранный путь.");
                }
            }
        }
        menu::SEARCH => {
            use std::fmt::Write;
            let mut url = String::from("https://www.google.com/search?q=");
            for byte in row.name.bytes() {
                if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
                    url.push(byte as char);
                } else {
                    let _ = write!(url, "%{byte:02X}");
                }
            }
            let target = wide(&url);
            unsafe {
                windows_sys::Win32::UI::Shell::ShellExecuteW(
                    window,
                    w!("open"),
                    target.as_ptr(),
                    null(),
                    null(),
                    SW_SHOWNORMAL,
                );
            }
        }
        menu::ECO => {
            if let Some(start) = row.start
                && let Err(problem) = sample::toggle_eco(row.pid, start)
            {
                error(&problem.to_string());
            }
        }
        menu::DUMP => {
            if let Some(start) = row.start {
                save_dump(window, &row, start);
            }
        }
        _ => {}
    }
}

fn save_dump(window: HWND, process: &Process, start: u64) {
    let mut name = vec![0u16; 32768];
    let initial = format!(
        "{}-{}.dmp",
        process.name.trim_end_matches(".exe"),
        process.pid
    );
    for (slot, unit) in name.iter_mut().zip(initial.encode_utf16()) {
        *slot = unit;
    }
    let filter: Vec<u16> = "Диагностический дамп (*.dmp)\0*.dmp\0\0"
        .encode_utf16()
        .collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: window,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: name.as_mut_ptr(),
        nMaxFile: name.len() as u32,
        lpstrTitle: w!("Сохранить диагностический дамп"),
        lpstrDefExt: w!("dmp"),
        Flags: OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetSaveFileNameW(&mut dialog) } == 0 {
        return;
    }
    let end = name
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(name.len());
    let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(&name[..end]));
    let pid = process.pid;
    if let Err(problem) = std::thread::Builder::new()
        .name("diagnostic-dump".into())
        .spawn(move || {
            if let Err(problem) = sample::dump(pid, start, &path) {
                error(&problem.to_string());
            }
        })
    {
        error(&problem.to_string());
    }
}

fn end_selected() {
    let mut task = None;
    with_ui(|ui| {
        if let Some(row) = ui
            .selected()
            .filter(|row| row.pid > 4 && row.pid != std::process::id())
        {
            task = row.start.map(|start| (row.pid, start));
        }
    });
    if let Some((pid, start)) = task {
        end_process(pid, start);
    }
}

fn end_process(pid: u32, start: u64) {
    if let Err(problem) = sample::terminate(pid, start) {
        error(&problem.to_string());
    }
    with_ui(View::request);
}

fn checked(window: HWND) -> io::Result<HWND> {
    if window.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(window)
    }
}

fn control(window: HWND, class: PCWSTR, text: PCWSTR, id: usize, style: u32) -> io::Result<HWND> {
    unsafe {
        let child = checked(CreateWindowExW(
            0,
            class,
            text,
            WS_CHILD | style,
            0,
            0,
            0,
            0,
            window,
            id as HMENU,
            GetModuleHandleW(null()),
            null(),
        ))?;
        SendMessageW(
            child,
            WM_SETFONT,
            GetStockObject(DEFAULT_GUI_FONT) as WPARAM,
            0,
        );
        Ok(child)
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn get_text(edit: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(edit);
        let mut chars = vec![0; len as usize + 1];
        let actual = GetWindowTextW(edit, chars.as_mut_ptr(), len + 1);
        String::from_utf16_lossy(&chars[..actual as usize])
    }
}

pub fn error(message: &str) {
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(message).as_ptr(),
            APP_TITLE,
            MB_OK | MB_ICONERROR,
        );
    }
}

fn with_ui(callback: impl FnOnce(&mut View)) {
    UI.with(|state| {
        if let Ok(mut state) = state.try_borrow_mut()
            && let Some(view) = state.as_mut()
        {
            callback(view);
        }
    });
}

unsafe extern "system" fn table_subclass(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    header: usize,
) -> LRESULT {
    if message == WM_KEYDOWN && wparam == VK_DELETE as WPARAM {
        if lparam & (1 << 30) == 0 {
            end_selected();
        }
        return 0;
    }
    let notice = (message == WM_NOTIFY && lparam != 0)
        .then(|| unsafe { &*(lparam as *const NMHDR) })
        .filter(|notice| notice.hwndFrom as usize == header);
    let reorder_finished = notice.is_some_and(|notice| notice.code == HDN_ENDDRAG);
    let columns_changed = message == LVM_SETCOLUMNWIDTH
        || message == LVM_SETCOLUMNORDERARRAY
        || reorder_finished
        || notice.is_some_and(|notice| {
            matches!(
                notice.code,
                HDN_ITEMCHANGEDA | HDN_ITEMCHANGEDW | HDN_ENDTRACKA | HDN_ENDTRACKW
            )
        });
    let changed_width = notice
        .filter(|notice| matches!(notice.code, HDN_ITEMCHANGEDA | HDN_ITEMCHANGEDW))
        .and_then(|_| unsafe {
            let header = &*(lparam as *const NMHEADERW);
            let index = usize::try_from(header.iItem).ok()?;
            let item = header.pitem.as_ref()?;
            (item.mask & HDI_WIDTH != 0).then_some((index, item.cxy))
        });
    if message == WM_NCDESTROY {
        unsafe {
            RemoveWindowSubclass(window, Some(table_subclass), id);
        }
    }
    let result = unsafe { DefSubclassProc(window, message, wparam, lparam) };
    if let Some((index, width)) = changed_width {
        // Layout-driven changes occur inside the view borrow and are not user overrides.
        with_ui(|ui| ui.record_column(index, width));
    }
    if reorder_finished {
        with_ui(|ui| unsafe {
            PostMessageW(ui.window, SAVE_COLUMN_ORDER, ui.page.index(), 0);
        });
    }
    if columns_changed {
        unsafe {
            InvalidateRect(header as HWND, null(), 0);
            InvalidateRect(window, null(), 0);
        }
    }
    if columns_changed || matches!(message, WM_SIZE | LVM_SETITEMCOUNT) {
        scroll::layout(window);
    } else if matches!(
        message,
        WM_VSCROLL
            | WM_HSCROLL
            | WM_MOUSEWHEEL
            | WM_MOUSEHWHEEL
            | WM_KEYDOWN
            | LVM_SCROLL
            | LVM_ENSUREVISIBLE
    ) {
        scroll::sync(window);
    }
    result
}

unsafe extern "system" fn header_subclass(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match message {
        WM_ERASEBKGND => return 1,
        WM_PAINT => unsafe {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(window, &mut paint);
            draw_header(window, dc);
            EndPaint(window, &paint);
            return 0;
        },
        WM_PRINTCLIENT => {
            draw_header(window, wparam as HDC);
            return 0;
        }
        _ => {}
    }
    if message == WM_NCDESTROY {
        unsafe {
            RemoveWindowSubclass(window, Some(header_subclass), id);
        }
    }
    let result = unsafe { DefSubclassProc(window, message, wparam, lparam) };
    if message == HDM_LAYOUT && result != 0 && lparam != 0 {
        let layout = unsafe { &*(lparam as *const HDLAYOUT) };
        let height = ((window_dpi(window) * 52 + 48) / 96).max(1);
        unsafe {
            (*layout.prc).top += height - (*layout.pwpos).cy;
            (*layout.pwpos).cy = height;
        }
    }
    result
}

fn draw_header(window: HWND, dc: HDC) {
    let mut bounds = RECT::default();
    unsafe {
        GetClientRect(window, &mut bounds);
    }
    theme::fill(dc, bounds, theme::BAR);
    with_ui(|ui| {
        for index in 0..ui.page.columns().len() {
            let mut item = RECT::default();
            if unsafe { SendMessageW(window, HDM_GETITEMRECT, index, (&raw mut item) as LPARAM) }
                != 0
                && item.right > bounds.left
                && item.left < bounds.right
            {
                ui.paint_header(dc, item, index);
            }
        }
    });
    theme::fill(
        dc,
        RECT {
            top: bounds.bottom - 1,
            ..bounds
        },
        theme::RULE,
    );
}

fn window_dpi(window: HWND) -> i32 {
    unsafe { GetDpiForWindow(window).max(96) as i32 }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        instance::ACTIVATE if wparam == 0 && lparam == 0 => instance::bring_forward(window),
        WM_NCCALCSIZE => {
            chrome::layout_client(window, lparam);
            return 0;
        }
        WM_NCHITTEST => unsafe {
            return chrome::hit_test(window, lparam, GetDlgItem(window, TITLE as i32));
        },
        WM_NCACTIVATE => unsafe {
            return DefWindowProcW(window, message, wparam, -1);
        },
        WM_SIZE => with_ui(|ui| {
            if wparam == SIZE_MINIMIZED as usize {
                ui.stop();
            } else {
                ui.layout();
                ui.clamp_graph_scroll();
                if unsafe { IsWindowVisible(window) } != 0 {
                    ui.start();
                }
            }
        }),
        WM_SHOWWINDOW => with_ui(|ui| {
            if wparam == 0 {
                ui.stop();
            } else {
                ui.start();
            }
        }),
        WM_DPICHANGED => unsafe {
            let rect = &*(lparam as *const RECT);
            SetWindowPos(
                window,
                null_mut(),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        },
        WM_GETMINMAXINFO => unsafe {
            let dpi = GetDpiForWindow(window).max(96) as i32;
            let bounds = &mut *(lparam as *mut MINMAXINFO);
            bounds.ptMinTrackSize.x = 880 * dpi / 96;
            bounds.ptMinTrackSize.y = 420 * dpi / 96;
        },
        WM_CTLCOLOREDIT => unsafe {
            let mut brush = null_mut();
            with_ui(|ui| brush = ui.search_brush);
            SetTextColor(wparam as HDC, COLOR_TEXT);
            SetBkColor(wparam as HDC, theme::BAR);
            if !brush.is_null() {
                return brush as LRESULT;
            }
        },
        WM_CTLCOLORSTATIC => unsafe {
            SetTextColor(wparam as HDC, COLOR_TEXT);
            SetBkColor(wparam as HDC, BACKGROUND);
            return GetClassLongPtrW(window, GCLP_HBRBACKGROUND) as LRESULT;
        },
        WM_COMMAND => match wparam & 0xffff {
            SEARCH if (wparam >> 16) & 0xffff == EN_CHANGE as usize => with_ui(View::refresh_view),
            END_TASK => run_action(),
            RESTART_SERVICE => control_service(RESTART_SERVICE),
            RUN_TASK => choose_task(window),
            ELEVATE => elevate(window),
            chrome::MINIMIZE => unsafe {
                ShowWindow(window, SW_MINIMIZE);
            },
            chrome::MAXIMIZE => chrome::toggle_maximized(window),
            chrome::CLOSE => unsafe {
                SendMessageW(window, WM_CLOSE, 0, 0);
            },
            SETTINGS => settings_menu(window),
            id if (NAV..SETTINGS).contains(&id) => with_ui(|ui| ui.tab(Page::at(id - NAV))),
            FILTER => filter_action(),
            _ => {}
        },
        WM_MEASUREITEM => unsafe {
            let item = &mut *(lparam as *mut MEASUREITEMSTRUCT);
            let mut handled = false;
            with_ui(|ui| handled = menu::measure(&ui.fonts, item));
            if handled {
                return 1;
            }
        },
        WM_DRAWITEM => unsafe {
            let item = &*(lparam as *const DRAWITEMSTRUCT);
            let mut handled = false;
            with_ui(|ui| handled = menu::draw(&ui.fonts, item) || ui.paint_button(item));
            if handled {
                return 1;
            }
        },
        WM_CONTEXTMENU if lparam == -1 => table_menu(window, None, None),
        WM_PRINTCLIENT => {
            with_ui(|ui| ui.paint(wparam as HDC));
            return 0;
        }
        WM_PAINT => unsafe {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(window, &mut paint);
            with_ui(|ui| ui.paint(dc));
            EndPaint(window, &paint);
        },
        WM_LBUTTONUP => {
            with_ui(|ui| ui.chart_click(lparam as i16 as i32, (lparam >> 16) as i16 as i32))
        }
        WM_MOUSEWHEEL => with_ui(|ui| {
            let point = POINT {
                x: lparam as i16 as i32,
                y: (lparam >> 16) as i16 as i32,
            };
            ui.chart_wheel((wparam >> 16) as i16, point);
        }),
        WM_NOTIFY if wparam == LIST => unsafe {
            let header = &*(lparam as *const NMHDR);
            match header.code {
                NM_CUSTOMDRAW => {
                    let mut style = CDRF_DODEFAULT as LRESULT;
                    with_ui(|ui| style = ui.process_cell(&mut *(lparam as *mut NMLVCUSTOMDRAW)));
                    return style;
                }
                LVN_GETDISPINFOW => {
                    with_ui(|ui| ui.display(&mut (*(lparam as *mut NMLVDISPINFOW)).item))
                }
                LVN_ITEMCHANGED => with_ui(|ui| {
                    InvalidateRect(ui.end, null(), 0);
                    if ui.page == Page::Services {
                        for button in [ui.filter, ui.end, ui.restarting] {
                            InvalidateRect(button, null(), 0);
                        }
                    }
                }),
                LVN_COLUMNCLICK => {
                    let column = (*(lparam as *const NMLISTVIEW)).iSubItem as usize;
                    with_ui(|ui| {
                        ui.descending = if ui.column == column {
                            !ui.descending
                        } else {
                            (ui.page == Page::Processes && column > 0)
                                || (ui.page == Page::Services && column == 1)
                        };
                        ui.column = column;
                        ui.refresh_view();
                    });
                }
                NM_RCLICK => {
                    let click = &*(lparam as *const NMITEMACTIVATE);
                    if let Ok(index) = usize::try_from(click.iItem) {
                        table_menu(window, Some(index), Some(click.ptAction));
                        return 1;
                    }
                }
                NM_CLICK | NM_DBLCLK => {
                    let click = &*(lparam as *const NMITEMACTIVATE);
                    if click.iSubItem == 0 && click.iItem >= 0 {
                        with_ui(|ui| {
                            if ui.page != Page::Processes {
                                return;
                            }
                            let Some(&index) = ui.indices.get(click.iItem as usize) else {
                                return;
                            };
                            let Some(branch) = ui
                                .process_tree
                                .branches
                                .get(index)
                                .filter(|branch| branch.children)
                            else {
                                return;
                            };
                            let start = ui.column_rects[0].left
                                + ui.scale(9 + branch.depth.min(14) as i32 * 13);
                            let arrow = (start - ui.scale(4)..=start + ui.scale(12))
                                .contains(&click.ptAction.x);
                            if (header.code == NM_CLICK && arrow)
                                || (header.code == NM_DBLCLK && !arrow)
                            {
                                ui.toggle_branch(click.iItem as usize, None);
                            }
                        });
                    }
                }

                LVN_KEYDOWN => {
                    let key = (*(lparam as *const NMLVKEYDOWN)).wVKey;
                    if matches!(key, VK_LEFT | VK_RIGHT) {
                        with_ui(|ui| {
                            let index = SendMessageW(
                                ui.list,
                                LVM_GETNEXTITEM,
                                usize::MAX,
                                LVNI_SELECTED as LPARAM,
                            );
                            if index >= 0 {
                                ui.toggle_branch(index as usize, Some(key == VK_RIGHT));
                            }
                        });
                    }
                }
                _ => {}
            }
        },
        WM_WINDOWPOSCHANGED => unsafe {
            let result = DefWindowProcW(window, message, wparam, lparam);
            if IsWindowVisible(window) != 0 {
                with_ui(|ui| {
                    if ui.saved_layout.record_position(window) {
                        ui.schedule_layout_save();
                    }
                });
            }
            return result;
        },
        WM_CLOSE => {
            with_ui(|ui| {
                ui.saved_layout.record_position(window);
                ui.save_layout();
            });
            return unsafe { DefWindowProcW(window, message, wparam, lparam) };
        }
        SAVE_COLUMN_ORDER => with_ui(|ui| {
            if wparam == ui.page.index() {
                ui.record_column_order();
            }
        }),
        WM_TIMER if wparam == SAVE_LAYOUT => with_ui(View::save_and_fit_columns),
        WM_TIMER if wparam == REFRESH => with_ui(View::request),
        UPDATED => with_ui(View::updated),
        PAGE_PAINT => unsafe {
            RedrawWindow(
                window,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
            );
        },
        WM_DESTROY => unsafe {
            with_ui(View::stop);
            PostQuitMessage(0);
        },
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    0
}
