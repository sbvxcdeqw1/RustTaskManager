use std::io;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND,
    SetLastError,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::StationsAndDesktops::{
    GetProcessWindowStation, GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
};
use windows_sys::Win32::System::Threading::{CreateMutexExW, GetCurrentThreadId};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{PCWSTR, w};

pub const CLASS: PCWSTR = w!("RustExplorer.ProcessMonitor");
pub const ACTIVATE: u32 = WM_APP + 4;
pub const REPLACE: PCWSTR = w!("--elevated-window");

pub struct Instance(HANDLE);

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn object_name(handle: HANDLE) -> io::Result<String> {
    let mut buffer = [0u16; 256];
    let mut bytes = 0;
    if unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_NAME,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut bytes,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let length = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    Ok(String::from_utf16_lossy(&buffer[..length]))
}

pub fn acquire(replacement: bool) -> io::Result<Option<Instance>> {
    let station = object_name(unsafe { GetProcessWindowStation() })?;
    let desktop = object_name(unsafe { GetThreadDesktop(GetCurrentThreadId()) })?;
    let name: Vec<u16> = format!(r"Local\RustTaskManager.{station}.{desktop}")
        .encode_utf16()
        .chain([0])
        .collect();
    let deadline = Instant::now() + Duration::from_secs(if replacement { 8 } else { 4 });
    loop {
        unsafe {
            // Secondary processes only need to detect the mutex, including across elevation.
            SetLastError(0);
            let handle = CreateMutexExW(null(), name.as_ptr(), 0, SYNCHRONIZE);
            let status = GetLastError();
            if !handle.is_null() {
                if status != ERROR_ALREADY_EXISTS {
                    return Ok(Some(Instance(handle)));
                }
                CloseHandle(handle);
            } else if status != ERROR_ACCESS_DENIED {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
        }
        let expired = Instant::now() >= deadline;
        if (!replacement || expired) && notify_existing() {
            return Ok(None);
        }
        if expired {
            return Err(io::Error::other(
                "RustTaskManager уже запущен. Его окно пока недоступно.",
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

pub fn allow_activation(window: HWND) {
    unsafe {
        ChangeWindowMessageFilterEx(window, ACTIVATE, MSGFLT_ALLOW, null_mut());
    }
}

fn notify_existing() -> bool {
    unsafe {
        let window = FindWindowW(CLASS, null());
        let mut process = 0;
        if window.is_null() || GetWindowThreadProcessId(window, &mut process) == 0 {
            return false;
        }
        AllowSetForegroundWindow(process);
        if PostMessageW(window, ACTIVATE, 0, 0) != 0 {
            return true;
        }
        // A window from an older build or one still initializing may reject the message.
        let shown = ShowWindowAsync(window, show_command(window)) != 0;
        if shown {
            SetForegroundWindow(window);
        }
        shown
    }
}

fn show_command(window: HWND) -> i32 {
    unsafe {
        if IsIconic(window) == 0 {
            return SW_SHOW;
        }
        let mut placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        if GetWindowPlacement(window, &mut placement) != 0
            && placement.flags & WPF_RESTORETOMAXIMIZED != 0
        {
            SW_SHOWMAXIMIZED
        } else {
            SW_RESTORE
        }
    }
}

pub fn bring_forward(window: HWND) {
    unsafe {
        if IsIconic(window) != 0 || IsWindowVisible(window) == 0 {
            ShowWindow(window, show_command(window));
        }
        if SetForegroundWindow(window) == 0 && GetForegroundWindow() != window {
            FlashWindowEx(&FLASHWINFO {
                cbSize: size_of::<FLASHWINFO>() as u32,
                hwnd: window,
                dwFlags: FLASHW_TRAY,
                uCount: 2,
                dwTimeout: 0,
            });
        }
    }
}
