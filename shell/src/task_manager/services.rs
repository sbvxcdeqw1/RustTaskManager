use std::collections::BTreeMap;
use std::io;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::ERROR_MORE_DATA;
use windows_sys::Win32::System::Services::*;

#[derive(Clone)]
pub struct Service {
    pub name: String,
    pub description: String,
    pub pid: u32,
    pub state: u32,
    pub group: Option<String>,
}

impl Service {
    pub fn status(&self) -> &'static str {
        match self.state {
            SERVICE_RUNNING => "Выполняется",
            SERVICE_STOPPED => "Остановлена",
            SERVICE_START_PENDING => "Запускается",
            SERVICE_STOP_PENDING => "Останавливается",
            SERVICE_PAUSED => "Приостановлена",
            SERVICE_PAUSE_PENDING => "Приостанавливается",
            SERVICE_CONTINUE_PENDING => "Возобновляется",
            _ => "—",
        }
    }

    pub fn allows(&self, action: Action) -> bool {
        match action {
            Action::Start => self.state == SERVICE_STOPPED,
            Action::Stop | Action::Restart => {
                matches!(self.state, SERVICE_RUNNING | SERVICE_PAUSED)
            }
        }
    }
}

#[derive(Clone, Copy)]
pub enum Action {
    Start,
    Stop,
    Restart,
}

struct Handle(SC_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseServiceHandle(self.0);
        }
    }
}

impl Handle {
    fn manager(access: u32) -> io::Result<Self> {
        Self::checked(unsafe { OpenSCManagerW(null(), null(), access) })
    }

    fn service(&self, name: &str, access: u32) -> io::Result<Self> {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        Self::checked(unsafe { OpenServiceW(self.0, name.as_ptr(), access) })
    }

    fn checked(value: SC_HANDLE) -> io::Result<Self> {
        if value.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(value))
        }
    }
}

#[derive(Default)]
pub struct Inventory {
    groups: BTreeMap<String, Option<String>>,
    last: Option<Instant>,
}

impl Inventory {
    pub fn snapshot(&mut self, force: bool) -> Option<io::Result<Vec<Service>>> {
        if !force
            && self
                .last
                .is_some_and(|last| last.elapsed() < Duration::from_secs(2))
        {
            return None;
        }
        self.last = Some(Instant::now());
        Some(self.read())
    }

    fn read(&mut self) -> io::Result<Vec<Service>> {
        let manager = Handle::manager(SC_MANAGER_ENUMERATE_SERVICE | SC_MANAGER_CONNECT)?;
        let mut buffer = vec![0usize; 96 * 1024 / size_of::<usize>()];
        let mut result = Vec::new();
        let mut resume = 0;
        loop {
            let (mut needed, mut count) = (0, 0);
            let success = unsafe {
                EnumServicesStatusExW(
                    manager.0,
                    SC_ENUM_PROCESS_INFO,
                    SERVICE_WIN32,
                    SERVICE_STATE_ALL,
                    buffer.as_mut_ptr().cast(),
                    (buffer.len() * size_of::<usize>()) as u32,
                    &mut needed,
                    &mut count,
                    &mut resume,
                    null(),
                )
            };
            if success == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_MORE_DATA as i32) {
                    return Err(error);
                }
                if count == 0 {
                    if needed as usize <= buffer.len() * size_of::<usize>() || needed > 256 * 1024 {
                        return Err(error);
                    }
                    buffer.resize((needed as usize).div_ceil(size_of::<usize>()), 0);
                    continue;
                }
            }
            let entries = unsafe {
                std::slice::from_raw_parts(
                    buffer.as_ptr().cast::<ENUM_SERVICE_STATUS_PROCESSW>(),
                    count as usize,
                )
            };
            for entry in entries {
                let name = string(entry.lpServiceName);
                let description = string(entry.lpDisplayName);
                let group = self
                    .groups
                    .entry(name.clone())
                    .or_insert_with(|| service_group(&manager, &name))
                    .clone();
                result.push(Service {
                    name,
                    description,
                    pid: entry.ServiceStatusProcess.dwProcessId,
                    state: entry.ServiceStatusProcess.dwCurrentState,
                    group,
                });
            }
            if resume == 0 {
                break;
            }
        }
        // Normally no service has disappeared since the previous sample.
        if self.groups.len() > result.len() {
            let live: std::collections::HashSet<_> =
                result.iter().map(|s| s.name.as_str()).collect();
            self.groups.retain(|name, _| live.contains(name.as_str()));
        }
        Ok(result)
    }
}

fn service_group(manager: &Handle, name: &str) -> Option<String> {
    let service = manager.service(name, SERVICE_QUERY_CONFIG).ok()?;
    let mut needed = 0;
    unsafe {
        QueryServiceConfigW(service.0, null_mut(), 0, &mut needed);
    }
    if needed == 0 || needed > 64 * 1024 {
        return None;
    }
    let mut storage = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
    let config = storage.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
    if unsafe { QueryServiceConfigW(service.0, config, needed, &mut needed) } == 0 {
        return None;
    }
    let config = unsafe { &*config };
    let command = string(config.lpBinaryPathName);
    if command.to_ascii_lowercase().contains("svchost.exe") {
        let mut arguments = command.split_whitespace();
        if let Some(group) = arguments
            .find(|arg| arg.eq_ignore_ascii_case("-k"))
            .and_then(|_| arguments.next())
        {
            return Some(group.to_owned());
        }
    }
    let group = string(config.lpLoadOrderGroup);
    (!group.is_empty()).then_some(group)
}

fn string(pointer: *const u16) -> String {
    if pointer.is_null() {
        return String::new();
    }
    unsafe {
        let mut count = 0;
        while *pointer.add(count) != 0 {
            count += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(pointer, count))
    }
}

pub fn apply(name: &str, action: Action) -> io::Result<()> {
    let manager = Handle::manager(SC_MANAGER_CONNECT)?;
    let rights = match action {
        Action::Start => SERVICE_START,
        Action::Stop => SERVICE_STOP,
        Action::Restart => SERVICE_START | SERVICE_STOP,
    };
    let service = manager.service(name, rights | SERVICE_QUERY_STATUS)?;
    if matches!(action, Action::Stop | Action::Restart) {
        let mut status = SERVICE_STATUS::default();
        if unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if matches!(action, Action::Restart) {
            let start = Instant::now();
            loop {
                let mut status = SERVICE_STATUS_PROCESS::default();
                let mut written = 0;
                if unsafe {
                    QueryServiceStatusEx(
                        service.0,
                        SC_STATUS_PROCESS_INFO,
                        (&raw mut status).cast(),
                        size_of::<SERVICE_STATUS_PROCESS>() as u32,
                        &mut written,
                    )
                } == 0
                {
                    return Err(io::Error::last_os_error());
                }
                if status.dwCurrentState == SERVICE_STOPPED {
                    break;
                }
                if start.elapsed() >= Duration::from_secs(20) {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "Служба не остановилась за 20 секунд",
                    ));
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    }
    if matches!(action, Action::Start | Action::Restart)
        && unsafe { StartServiceW(service.0, 0, null()) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
