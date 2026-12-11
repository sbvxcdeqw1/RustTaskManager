use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
    ERROR_UNSUPPORTED_TYPE, HWND,
};
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramFiles, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MessageBoxW, SW_SHOWNORMAL};
use windows_sys::core::{PCWSTR, w};

use super::{startup, view};

const KEY: PCWSTR =
    w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe");
const DEBUGGER: PCWSTR = w!("Debugger");
const ENABLE: &str = "--enable-task-manager";
const RESTORE: &str = "--restore-task-manager";

#[derive(PartialEq, Eq)]
enum Replacement {
    Windows,
    ThisApp,
    Other,
}

fn destination() -> io::Result<(PathBuf, PathBuf)> {
    let program_files = startup::known(&FOLDERID_ProgramFiles)
        .ok_or_else(|| io::Error::other("Windows не удалось найти папку Program Files."))?;
    let executable = program_files
        .join("RustTaskManager")
        .join("RustTaskManager.exe");
    Ok((program_files, executable))
}

fn installed_path() -> io::Result<PathBuf> {
    let (program_files, executable) = destination()?;
    let protected = program_files
        .canonicalize()?
        .join("RustTaskManager")
        .join("RustTaskManager.exe");
    if std::env::current_exe()?.canonicalize()? == protected
        && executable.canonicalize()? == protected
    {
        return Ok(executable);
    }
    Err(io::Error::other(
        "Установите RustTaskManager в Program Files через установщик.",
    ))
}

fn debugger_command(executable: &std::path::Path) -> Vec<u16> {
    let quote = u16::from(b'"');
    std::iter::once(quote)
        .chain(executable.as_os_str().encode_wide())
        .chain([quote, 0])
        .collect()
}

fn replacement(executable: &std::path::Path) -> io::Result<Replacement> {
    let mut value = vec![0u16; 32_768];
    let mut size = (value.len() * size_of::<u16>()) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            KEY,
            DEBUGGER,
            RRF_RT_REG_SZ | RRF_NOEXPAND | RRF_SUBKEY_WOW6464KEY,
            null_mut(),
            value.as_mut_ptr().cast(),
            &mut size,
        )
    };
    match status {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(Replacement::Windows),
        ERROR_UNSUPPORTED_TYPE => Ok(Replacement::Other),
        ERROR_SUCCESS => {
            value.truncate(size as usize / size_of::<u16>());
            if value.iter().all(|&character| character == 0) {
                Ok(Replacement::Windows)
            } else if value == debugger_command(executable) {
                Ok(Replacement::ThisApp)
            } else {
                Ok(Replacement::Other)
            }
        }
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

fn set_replacement(enable: bool) -> io::Result<()> {
    let (_, executable) = destination()?;
    match (enable, replacement(&executable)?) {
        (true, Replacement::Windows) => {
            installed_path()?;
            let command = debugger_command(&executable);
            let mut key = null_mut();
            let status = unsafe {
                RegCreateKeyExW(
                    HKEY_LOCAL_MACHINE,
                    KEY,
                    0,
                    null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_WOW64_64KEY | KEY_SET_VALUE,
                    null(),
                    &mut key,
                    null_mut(),
                )
            };
            if status != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            let status = unsafe {
                let result = RegSetValueExW(
                    key,
                    DEBUGGER,
                    0,
                    REG_SZ,
                    command.as_ptr().cast(),
                    (command.len() * size_of::<u16>()) as u32,
                );
                RegCloseKey(key);
                result
            };
            if status != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
        }
        (false, Replacement::ThisApp) => {
            let mut key = null_mut();
            let status = unsafe {
                RegOpenKeyExW(
                    HKEY_LOCAL_MACHINE,
                    KEY,
                    0,
                    KEY_WOW64_64KEY | KEY_SET_VALUE,
                    &mut key,
                )
            };
            if status == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            if status != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            let status = unsafe {
                let result = RegDeleteValueW(key, DEBUGGER);
                RegCloseKey(key);
                result
            };
            if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
        }
        (true, Replacement::Other) => {
            return Err(io::Error::other(
                "Запуск Диспетчера задач уже перенаправлен другим приложением.",
            ));
        }
        _ => {}
    }
    Ok(())
}

pub fn enabled() -> io::Result<bool> {
    let (_, executable) = destination()?;
    match replacement(&executable)? {
        Replacement::ThisApp => Ok(true),
        Replacement::Windows => Ok(false),
        Replacement::Other => Err(io::Error::other(
            "Запуск Диспетчера задач уже перенаправлен другим приложением.",
        )),
    }
}

pub fn change(owner: HWND, enable: bool) -> io::Result<()> {
    let file = installed_path().map_err(|_| {
        io::Error::other("Установите RustTaskManager через RustTaskManager-setup.exe.")
    })?;
    let file: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    let data = &mut SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        hwnd: owner,
        lpVerb: w!("runas"),
        lpFile: file.as_ptr(),
        lpParameters: if enable {
            w!("--enable-task-manager --show-result")
        } else {
            w!("--restore-task-manager --show-result")
        },
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(data) } == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_CANCELLED as i32) {
            return Err(error);
        }
    }
    Ok(())
}

pub fn handle_command() -> Option<bool> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next()?;
    let enable = match first.to_str()? {
        ENABLE => true,
        RESTORE => false,
        _ => return None,
    };
    let show_result = args
        .next()
        .is_some_and(|argument| argument == "--show-result");
    let result = set_replacement(enable);
    if show_result {
        match &result {
            Ok(()) => unsafe {
                MessageBoxW(
                    null_mut(),
                    if enable {
                        w!("Теперь Ctrl+Shift+Esc открывает RustTaskManager.")
                    } else {
                        w!("Восстановлен запуск Диспетчера задач Windows.")
                    },
                    w!("RustTaskManager"),
                    MB_ICONINFORMATION,
                );
            },
            Err(error) => view::error(&error.to_string()),
        }
    }
    Some(result.is_ok())
}
