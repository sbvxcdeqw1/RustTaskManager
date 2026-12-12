use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::path::PathBuf;
use std::time::Instant;

use super::{performance, tracing::Trace};
use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone)]
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    pub start: Option<u64>,
    pub name: String,
    pub foreground_app: bool,
    pub cpu: Option<f64>,
    pub ram: Option<u64>,
    pub disk: Option<f64>,
    pub network: Option<f64>,
    pub gpu: Option<f64>,
    pub path: Option<PathBuf>,
}

pub struct Snapshot {
    pub processes: Vec<Process>,
    pub cpu: Option<f64>,
    pub ram_percent: Option<u32>,
    pub elapsed_ms: f64,
    pub memory: performance::Memory,
    pub graphs: Vec<performance::Reading>,
    pub trace_error: Option<i32>,
}

#[derive(Clone, Copy)]
struct Raw {
    start: u64,
    cpu: u64,
    at: Instant,
}

#[derive(Default)]
pub struct Sampler {
    previous: HashMap<u32, Raw>,
    path_buffer: Vec<u16>,
    system: Option<(u64, u64)>,
    previous_time: Option<Instant>,
    counters: Option<performance::Counters>,
    trace: Option<Trace>,
    trace_error: Option<i32>,
    paths: HashMap<(u32, u64), Option<PathBuf>>,
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

impl Sampler {
    pub fn pause(&mut self) {
        self.trace = None;
        self.trace_error = None;
        self.counters = None;
        self.previous.clear();
        self.previous_time = None;
        self.system = None;
    }

    pub fn snapshot(&mut self, detailed: bool) -> std::io::Result<Snapshot> {
        if self.trace.is_none() && self.trace_error.is_none() {
            match Trace::start() {
                Ok(trace) => self.trace = Some(trace),
                Err(error) => self.trace_error = Some(error.raw_os_error().unwrap_or(-1)),
            }
        }
        let counters = self.counters.get_or_insert_with(performance::Counters::new);
        let started = Instant::now();
        let rate_interval = self
            .previous_time
            .replace(started)
            .map(|time| (started - time).as_secs_f64().max(0.001));
        let activity = self.trace.as_mut().and_then(Trace::take).zip(rate_interval);
        let mut apps: HashSet<u32> = HashSet::new();
        unsafe {
            EnumWindows(Some(window_process), (&raw mut apps) as LPARAM);
        }
        let raw_handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if raw_handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let handle = Handle(raw_handle);
        let cores = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }.max(1);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut processes = Vec::with_capacity(self.previous.len());
        let mut next = HashMap::with_capacity(self.previous.len());
        unsafe {
            if Process32FirstW(handle.0, &mut entry) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            loop {
                let pid = entry.th32ProcessID;
                let (raw, ram, path) = read_process(pid, &mut self.paths, &mut self.path_buffer);
                let delta = raw
                    .and_then(|sample| Some((sample, *self.previous.get(&pid)?)))
                    .filter(|(new, old)| old.start == new.start)
                    .map(|(new, old)| (new, old, (new.at - old.at).as_secs_f64().max(0.001)));
                if let Some(raw) = raw {
                    next.insert(pid, raw);
                }
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let activity = activity.as_ref().filter(|_| delta.is_some());
                processes.push(Process {
                    pid,
                    parent: entry.th32ParentProcessID,
                    start: raw.map(|sample| sample.start),
                    name: String::from_utf16_lossy(&entry.szExeFile[..len]),
                    foreground_app: apps.contains(&pid),
                    cpu: delta.and_then(|(new, old, seconds)| {
                        Some(
                            (new.cpu.checked_sub(old.cpu)? as f64
                                / (seconds * f64::from(cores) * 100_000.0))
                                .clamp(0.0, 100.0),
                        )
                    }),
                    ram,
                    disk: activity.map(|(data, seconds)| {
                        data.disk.get(&pid).copied().unwrap_or(0) as f64 / seconds
                    }),
                    network: activity.map(|(data, seconds)| {
                        data.network.get(&pid).copied().unwrap_or(0) as f64 / seconds
                    }),
                    path,
                    gpu: None,
                });
                if Process32NextW(handle.0, &mut entry) == 0 {
                    break;
                }
            }
        }
        self.previous = next;
        self.paths.retain(|(pid, start), _| {
            self.previous
                .get(pid)
                .is_some_and(|row| row.start == *start)
        });
        let system = system_times();
        let cpu = system
            .zip(self.system)
            .and_then(|((now_busy, now_all), (old_busy, old_all))| {
                let all = now_all.checked_sub(old_all)?;
                (all > 0).then(|| {
                    (now_busy.saturating_sub(old_busy) as f64 * 100.0 / all as f64)
                        .clamp(0.0, 100.0)
                })
            });
        self.system = system;
        let mut memory = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        let ram_percent =
            (unsafe { GlobalMemoryStatusEx(&mut memory) } != 0).then_some(memory.dwMemoryLoad);
        let memory = performance::memory();
        let graphs = counters.readings(cpu, &memory, detailed);
        if let Some(gpu) = &counters.gpu_process {
            for row in &mut processes {
                row.gpu = Some(gpu.get(&row.pid).copied().unwrap_or(0.0));
            }
        }
        Ok(Snapshot {
            processes,
            cpu,
            ram_percent,
            elapsed_ms: started.elapsed().as_secs_f64() * 1_000.0,
            memory,
            graphs,
            trace_error: self.trace_error,
        })
    }
}

fn file_time(value: FILETIME) -> u64 {
    (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
}

fn times(handle: HANDLE) -> Option<(u64, u64)> {
    let (mut created, mut exit, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    if unsafe { GetProcessTimes(handle, &mut created, &mut exit, &mut kernel, &mut user) } == 0 {
        return None;
    }
    Some((file_time(created), file_time(kernel) + file_time(user)))
}

fn system_times() -> Option<(u64, u64)> {
    let (mut idle, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let all = file_time(kernel) + file_time(user);
    Some((all.saturating_sub(file_time(idle)), all))
}

fn read_process(
    pid: u32,
    paths: &mut HashMap<(u32, u64), Option<PathBuf>>,
    path: &mut Vec<u16>,
) -> (Option<Raw>, Option<u64>, Option<PathBuf>) {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return (None, None, None);
    }
    let handle = Handle(handle);
    let mut memory = PROCESS_MEMORY_COUNTERS_EX2 {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        ..Default::default()
    };
    let ram = (unsafe {
        K32GetProcessMemoryInfo(
            handle.0,
            (&raw mut memory).cast(),
            size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        )
    } != 0)
        .then_some(memory.PrivateWorkingSetSize as u64);
    let raw = times(handle.0).map(|(start, cpu)| Raw {
        start,
        cpu,
        at: Instant::now(),
    });
    let path = raw.and_then(|raw| {
        paths
            .entry((pid, raw.start))
            .or_insert_with(|| {
                path.resize(32768, 0);
                let mut len = path.len() as u32;
                (unsafe { QueryFullProcessImageNameW(handle.0, 0, path.as_mut_ptr(), &mut len) }
                    != 0)
                    .then(|| PathBuf::from(std::ffi::OsString::from_wide(&path[..len as usize])))
            })
            .clone()
    });
    (raw, ram, path)
}

pub fn terminate(pid: u32, started: u64) -> std::io::Result<()> {
    let handle = process_handle(pid, started, PROCESS_TERMINATE)?;
    if unsafe { TerminateProcess(handle.0, 1) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn process_handle(pid: u32, started: u64, access: u32) -> std::io::Result<Handle> {
    if pid <= 4 || pid == std::process::id() {
        return Err(std::io::Error::other(
            "Этот процесс нельзя завершить из списка",
        ));
    }
    let handle = unsafe { OpenProcess(access | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let handle = Handle(handle);
    if times(handle.0).is_none_or(|(actual, _)| actual != started) {
        return Err(std::io::Error::other(
            "Процесс уже завершился или PID сменил владельца",
        ));
    }
    Ok(handle)
}

pub fn toggle_eco(pid: u32, started: u64) -> std::io::Result<()> {
    let handle = process_handle(pid, started, PROCESS_SET_INFORMATION)?;
    let mut state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ..Default::default()
    };
    let size = size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32;
    unsafe {
        if GetProcessInformation(
            handle.0,
            ProcessPowerThrottling,
            (&raw mut state).cast(),
            size,
        ) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let flag = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
        state.ControlMask = flag;
        state.StateMask = if state.StateMask & flag == 0 { flag } else { 0 };
        if SetProcessInformation(
            handle.0,
            ProcessPowerThrottling,
            (&raw const state).cast(),
            size,
        ) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

pub fn dump(pid: u32, started: u64, path: &Path) -> std::io::Result<()> {
    use std::ptr::null;
    use windows_sys::Win32::System::Diagnostics::Debug::{MiniDumpNormal, MiniDumpWriteDump};
    static WRITING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _guard = WRITING.lock();
    let handle = process_handle(pid, started, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ)?;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    if unsafe {
        MiniDumpWriteDump(
            handle.0,
            pid,
            file.as_raw_handle(),
            MiniDumpNormal,
            null(),
            null(),
            null(),
        )
    } == 0
    {
        let problem = std::io::Error::last_os_error();
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(problem);
    }
    Ok(())
}

unsafe extern "system" fn window_process(hwnd: HWND, data: LPARAM) -> i32 {
    unsafe {
        if IsWindowVisible(hwnd) != 0
            && GetWindow(hwnd, GW_OWNER).is_null()
            && (GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW) == 0
            && GetWindowTextLengthW(hwnd) > 0
        {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != 0 {
                (*(data as *mut HashSet<u32>)).insert(pid);
            }
        }
    }
    1
}
