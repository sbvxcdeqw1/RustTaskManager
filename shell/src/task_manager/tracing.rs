use parking_lot::Mutex;
use std::collections::HashMap;
use std::mem::size_of;
use std::ptr::null;
use std::sync::Arc;
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA,
    ERROR_NO_SYSTEM_RESOURCES, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Diagnostics::{Etw::*, ToolHelp::*};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::core::GUID;

#[derive(Default)]
struct Pending {
    disk: HashMap<u32, u64>,
    network: HashMap<u32, u64>,
}

pub struct Delta {
    pub disk: HashMap<u32, u64>,
    pub network: HashMap<u32, u64>,
}

#[repr(C)]
struct Properties {
    settings: EVENT_TRACE_PROPERTIES,
    name: [u16; 128],
}

#[repr(C)]
struct LoggerInfo {
    settings: EVENT_TRACE_PROPERTIES,
    name: [u16; 1024],
    file: [u16; 1024],
}

const LOGGER_PREFIX: &str = "RustTaskManager.";

fn stop_logger(control: CONTROLTRACE_HANDLE, name: *const u16) -> bool {
    let mut result = Properties {
        settings: Default::default(),
        name: [0; 128],
    };
    result.settings.Wnode.BufferSize = size_of::<Properties>() as u32;
    result.settings.LoggerNameOffset = std::mem::offset_of!(Properties, name) as u32;
    unsafe {
        ControlTraceW(
            control,
            name,
            &mut result.settings,
            EVENT_TRACE_CONTROL_STOP,
        ) == 0
    }
}

fn reclaim_orphaned_loggers() -> bool {
    let mut logs: Vec<_> = (0..64)
        .map(|_| {
            let mut log = LoggerInfo {
                settings: Default::default(),
                name: [0; 1024],
                file: [0; 1024],
            };
            log.settings.Wnode.BufferSize = size_of::<LoggerInfo>() as u32;
            log.settings.LoggerNameOffset = std::mem::offset_of!(LoggerInfo, name) as u32;
            log.settings.LogFileNameOffset = std::mem::offset_of!(LoggerInfo, file) as u32;
            log
        })
        .collect();
    let mut pointers: Vec<_> = logs.iter_mut().map(|log| &raw mut log.settings).collect();
    let mut count = 0;
    let status =
        unsafe { QueryAllTracesW(pointers.as_mut_ptr(), pointers.len() as u32, &mut count) };
    if status != 0 && status != ERROR_MORE_DATA {
        return false;
    }
    let mut reclaimed = false;
    for log in logs.iter().take(count as usize) {
        let name = String::from_utf16_lossy(
            &log.name[..log
                .name
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(log.name.len())],
        );
        let Some(pid) = name
            .strip_prefix(LOGGER_PREFIX)
            .and_then(|value| value.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == 0
            || name != format!("{LOGGER_PREFIX}{pid}")
            || log.settings.LogFileMode & EVENT_TRACE_SYSTEM_LOGGER_MODE == 0
        {
            continue;
        }
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if !process.is_null() {
            unsafe {
                CloseHandle(process);
            }
            continue;
        }
        if std::io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            reclaimed |= stop_logger(CONTROLTRACE_HANDLE { Value: 0 }, log.name.as_ptr());
        }
    }
    reclaimed
}

pub struct Trace {
    control: CONTROLTRACE_HANDLE,
    consumer: PROCESSTRACE_HANDLE,
    _properties: Box<Properties>,
    pending: Arc<Mutex<Pending>>,
    reader: Option<JoinHandle<()>>,
    threads: HashMap<u32, u32>,
    lost: u64,
}

impl Trace {
    pub fn start() -> std::io::Result<Self> {
        let label = format!("{LOGGER_PREFIX}{}", std::process::id());
        let mut properties = Box::new(Properties {
            settings: Default::default(),
            name: [0; 128],
        });
        for (slot, unit) in properties.name.iter_mut().zip(label.encode_utf16()) {
            *slot = unit;
        }
        properties.settings.Wnode.BufferSize = size_of::<Properties>() as u32;
        properties.settings.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        // A named system logger needs its own GUID. The system GUID is reserved for NT Kernel Logger.
        properties.settings.Wnode.Guid = unsafe { windows::Win32::System::Com::CoCreateGuid() }
            .map(|guid| GUID {
                data1: guid.data1,
                data2: guid.data2,
                data3: guid.data3,
                data4: guid.data4,
            })
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        properties.settings.Wnode.ClientContext = 1;
        properties.settings.LoggerNameOffset = std::mem::offset_of!(Properties, name) as u32;
        properties.settings.LogFileMode =
            EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE;
        properties.settings.FlushTimer = 1;
        properties.settings.EnableFlags = EVENT_TRACE_FLAG_DISK_IO | EVENT_TRACE_FLAG_NETWORK_TCPIP;
        let mut control = CONTROLTRACE_HANDLE { Value: 0 };
        let settings = properties.settings;
        let mut start = || unsafe {
            properties.settings = settings;
            StartTraceW(
                &mut control,
                properties.name.as_ptr(),
                &mut properties.settings,
            )
        };
        let mut status = start();
        if matches!(status, ERROR_NO_SYSTEM_RESOURCES | ERROR_ALREADY_EXISTS)
            && reclaim_orphaned_loggers()
        {
            status = start();
        }
        if status != 0 {
            return Err(std::io::Error::from_raw_os_error(status as i32));
        }

        let pending = Arc::new(Mutex::new(Pending::default()));
        let mut options = EVENT_TRACE_LOGFILEW {
            LoggerName: properties.name.as_mut_ptr(),
            Anonymous1: EVENT_TRACE_LOGFILEW_0 {
                ProcessTraceMode: PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD,
            },
            Anonymous2: EVENT_TRACE_LOGFILEW_1 {
                EventRecordCallback: Some(event),
            },
            Context: Arc::as_ptr(&pending).cast_mut().cast(),
            ..Default::default()
        };
        let consumer = unsafe { OpenTraceW(&mut options) };
        let mut trace = Self {
            control,
            consumer,
            _properties: properties,
            pending,
            reader: None,
            threads: threads(),
            lost: 0,
        };
        if consumer.Value == u64::MAX {
            return Err(std::io::Error::last_os_error());
        }
        trace.reader = Some(
            std::thread::Builder::new()
                .name("task-manager-etw".into())
                .spawn(move || unsafe {
                    use windows_sys::Win32::System::Threading::{
                        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                    };
                    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                    ProcessTrace(&consumer, 1, null(), null());
                })?,
        );
        Ok(trace)
    }

    pub fn take(&mut self) -> Option<Delta> {
        if self.reader.as_ref().is_none_or(JoinHandle::is_finished) {
            return None;
        }
        let mut status = Properties {
            settings: Default::default(),
            name: [0; 128],
        };
        status.settings.Wnode.BufferSize = size_of::<Properties>() as u32;
        status.settings.LoggerNameOffset = std::mem::offset_of!(Properties, name) as u32;
        if unsafe {
            ControlTraceW(
                self.control,
                null(),
                &mut status.settings,
                EVENT_TRACE_CONTROL_QUERY,
            )
        } != 0
        {
            return None;
        }
        let lost =
            u64::from(status.settings.EventsLost) + u64::from(status.settings.RealTimeBuffersLost);
        let pending = std::mem::take(&mut *self.pending.lock());
        let current = threads();
        let previous = std::mem::replace(&mut self.threads, current);
        if std::mem::replace(&mut self.lost, lost) != lost {
            return None;
        }
        let mut disk = HashMap::new();
        for (thread, bytes) in pending.disk {
            let before = previous.get(&thread);
            let now = self.threads.get(&thread);
            if before.is_some() && now.is_some() && before != now {
                continue;
            }
            if let Some(pid) = now.or(before) {
                *disk.entry(*pid).or_insert(0u64) += bytes;
            }
        }
        Some(Delta {
            disk,
            network: pending.network,
        })
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        unsafe {
            stop_logger(self.control, null());
            if self.consumer.Value != u64::MAX {
                CloseTrace(self.consumer);
            }
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn threads() -> HashMap<u32, u32> {
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if handle == INVALID_HANDLE_VALUE {
        return HashMap::new();
    }
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut result = HashMap::new();
    unsafe {
        if Thread32First(handle, &mut entry) != 0 {
            loop {
                result.insert(entry.th32ThreadID, entry.th32OwnerProcessID);
                entry.dwSize = size_of::<THREADENTRY32>() as u32;
                if Thread32Next(handle, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(handle);
    }
    result
}

fn word(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        data.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn matches_guid(a: GUID, b: GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

unsafe extern "system" fn event(record: *mut EVENT_RECORD) {
    let record = unsafe { &*record };
    if record.UserData.is_null() || record.UserContext.is_null() {
        return;
    }
    let header = &record.EventHeader;
    let action = header.EventDescriptor.Opcode;
    let payload = unsafe {
        std::slice::from_raw_parts(
            record.UserData.cast::<u8>(),
            usize::from(record.UserDataLength),
        )
    };
    let (disk, owner, size) =
        if matches_guid(header.ProviderId, DiskIoGuid) && matches!(action, 10 | 11) {
            let pointer = if u32::from(header.Flags) & EVENT_HEADER_FLAG_32_BIT_HEADER != 0 {
                4
            } else {
                8
            };
            // DiskIo v3 identifies the issuing thread, which can differ from the completing process.
            (true, word(payload, 32 + 2 * pointer), word(payload, 8))
        } else if (matches_guid(header.ProviderId, TcpIpGuid)
            || matches_guid(header.ProviderId, UdpIpGuid))
            && matches!(action, 10 | 11 | 26 | 27)
        {
            // The payload PID identifies the actual socket owner.
            (false, word(payload, 0), word(payload, 4))
        } else {
            return;
        };
    let (Some(owner), Some(size)) = (owner.filter(|n| *n != 0 && *n != u32::MAX), size) else {
        return;
    };
    let pending = unsafe { &*record.UserContext.cast::<Mutex<Pending>>() };
    let mut pending = pending.lock();
    let counters = if disk {
        &mut pending.disk
    } else {
        &mut pending.network
    };
    *counters.entry(owner).or_default() += u64::from(size);
}
