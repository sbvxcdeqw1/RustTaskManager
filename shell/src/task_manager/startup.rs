use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, FILETIME,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::UI::Shell::{
    CommandLineToArgvW, FOLDERID_CommonStartup, FOLDERID_Startup, SHGetKnownFolderPath,
};
use windows_sys::core::{GUID, w};

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub source: &'static str,
    pub enabled: Option<bool>,
    pub path: Option<PathBuf>,
    origin: Origin,
}

#[derive(Clone, Copy)]
enum Origin {
    Run {
        machine: bool,
        access: u32,
        branch: &'static str,
    },
    Folder {
        machine: bool,
    },
    Backup,
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

impl Key {
    fn open(root: HKEY, path: &str, access: u32) -> Option<Self> {
        let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut key = null_mut();
        (unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, access, &mut key) } == 0)
            .then_some(Self(key))
    }
}

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVAL: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";
const BACKUP: &str = r"Software\RustExplorer\DisabledStartup";

pub fn entries() -> Vec<Entry> {
    let mut list = Vec::new();
    for (root, source, access, branch) in [
        (HKEY_CURRENT_USER, "Текущий пользователь", 0, "Run"),
        (
            HKEY_LOCAL_MACHINE,
            "Все пользователи",
            KEY_WOW64_64KEY,
            "Run",
        ),
        (
            HKEY_LOCAL_MACHINE,
            "Все пользователи · 32 бит",
            KEY_WOW64_32KEY,
            "Run32",
        ),
    ] {
        let approved = Key::open(root, &format!("{APPROVAL}\\{branch}"), KEY_QUERY_VALUE);
        if let Some(run) = Key::open(root, RUN, KEY_QUERY_VALUE | access) {
            for (name, command) in values(&run) {
                let enabled = status(approved.as_ref(), &name).or(Some(true));
                list.push(Entry {
                    origin: Origin::Run {
                        machine: root == HKEY_LOCAL_MACHINE,
                        access,
                        branch,
                    },
                    name,
                    source,
                    enabled,
                    path: executable(&command),
                });
            }
        }
    }
    for (root, id, source) in [
        (HKEY_CURRENT_USER, &FOLDERID_Startup, "Папка автозагрузки"),
        (
            HKEY_LOCAL_MACHINE,
            &FOLDERID_CommonStartup,
            "Общая папка автозагрузки",
        ),
    ] {
        let approved = Key::open(root, &format!("{APPROVAL}\\StartupFolder"), KEY_QUERY_VALUE);
        if let Some(path) = known(id)
            && let Ok(files) = std::fs::read_dir(path)
        {
            for file in files
                .flatten()
                .filter(|file| file.file_type().is_ok_and(|kind| kind.is_file()))
            {
                let name = file.file_name().to_string_lossy().into_owned();
                if name.eq_ignore_ascii_case("desktop.ini") {
                    continue;
                }
                let enabled = status(approved.as_ref(), &name).or(Some(true));
                list.push(Entry {
                    origin: Origin::Folder {
                        machine: root == HKEY_LOCAL_MACHINE,
                    },
                    name,
                    source,
                    enabled,
                    path: Some(file.path()),
                });
            }
        }
    }
    if let Some(disabled) = Key::open(HKEY_CURRENT_USER, BACKUP, KEY_QUERY_VALUE) {
        for (name, command) in values(&disabled) {
            if list.iter().any(|entry| {
                entry.source == "Текущий пользователь" && entry.name.eq_ignore_ascii_case(&name)
            }) {
                continue;
            }
            list.push(Entry {
                name,
                source: "Текущий пользователь",
                enabled: Some(false),
                path: executable(&command),
                origin: Origin::Backup,
            });
        }
    }
    list.sort_by_cached_key(|row| row.name.to_lowercase());
    list
}

pub fn add(path: &Path) -> std::io::Result<()> {
    use std::io::Error;

    let stem = path
        .file_stem()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| Error::other("У выбранной программы нет имени."))?;
    if !path.is_absolute()
        || !path.is_file()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(Error::other("Выберите существующий файл .exe."));
    }
    let quote = u16::from(b'"');
    let command: Vec<u16> = std::iter::once(quote)
        .chain(path.as_os_str().encode_wide())
        .chain([quote, 0])
        .collect();
    if command.len() > 261 {
        return Err(Error::other(
            "Путь к программе слишком длинный для автозагрузки Windows.",
        ));
    }

    let run = create(HKEY_CURRENT_USER, RUN)?;
    let backup = Key::open(HKEY_CURRENT_USER, BACKUP, KEY_QUERY_VALUE);
    let approval = Key::open(
        HKEY_CURRENT_USER,
        &format!("{APPROVAL}\\Run"),
        KEY_QUERY_VALUE,
    );
    let selected = path.to_string_lossy().to_lowercase();
    let registered = values(&run)
        .into_iter()
        .chain(backup.iter().flat_map(values));
    for (_, value) in registered {
        if executable(&value).is_some_and(|path| path.to_string_lossy().to_lowercase() == selected)
        {
            return Err(Error::other("Эта программа уже есть в автозагрузке."));
        }
    }

    let stem = stem.to_string_lossy();
    for suffix in 1..=u32::MAX {
        let name = if suffix == 1 {
            stem.clone()
        } else {
            format!("{stem} ({suffix})").into()
        };
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut occupied = false;
        for key in std::iter::once(&run)
            .chain(approval.iter())
            .chain(backup.iter())
        {
            match unsafe {
                RegQueryValueExW(
                    key.0,
                    name.as_ptr(),
                    null(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            } {
                ERROR_FILE_NOT_FOUND => {}
                0 => {
                    occupied = true;
                    break;
                }
                code => return Err(Error::from_raw_os_error(code as i32)),
            }
        }
        if occupied {
            continue;
        }
        let code = unsafe {
            RegSetValueExW(
                run.0,
                name.as_ptr(),
                0,
                REG_SZ,
                command.as_ptr().cast(),
                (command.len() * size_of::<u16>()) as u32,
            )
        };
        return if code == 0 {
            Ok(())
        } else {
            Err(Error::from_raw_os_error(code as i32))
        };
    }
    Err(Error::other(
        "Не удалось подобрать свободное имя для записи автозагрузки.",
    ))
}

pub fn set_enabled(entry: &Entry, enabled: bool) -> std::io::Result<()> {
    use std::io::Error;

    let name: Vec<u16> = entry.name.encode_utf16().chain([0]).collect();
    let (machine, branch) = match entry.origin {
        Origin::Run {
            machine,
            access,
            branch,
        } => {
            let root = if machine {
                HKEY_LOCAL_MACHINE
            } else {
                HKEY_CURRENT_USER
            };
            if Key::open(root, RUN, KEY_QUERY_VALUE | access)
                .and_then(|key| raw_value(&key, &name))
                .is_none()
            {
                return Err(Error::other(
                    "Запись автозагрузки изменилась или недоступна.",
                ));
            }
            (machine, branch)
        }
        Origin::Folder { machine } => {
            if !entry.path.as_ref().is_some_and(|path| path.is_file()) {
                return Err(Error::other("Файл автозагрузки больше недоступен."));
            }
            (machine, "StartupFolder")
        }
        Origin::Backup => return restore_backup(&name),
    };
    let root = if machine {
        HKEY_LOCAL_MACHINE
    } else {
        HKEY_CURRENT_USER
    };
    let key = create(root, &format!("{APPROVAL}\\{branch}"))?;
    let mut bytes = [0u8; 12];
    let mut length = bytes.len() as u32;
    let mut kind = 0;
    let code = unsafe {
        RegQueryValueExW(
            key.0,
            name.as_ptr(),
            null(),
            &mut kind,
            bytes.as_mut_ptr(),
            &mut length,
        )
    };
    match code {
        ERROR_FILE_NOT_FOUND => bytes[0] = 2,
        0 if kind == REG_BINARY && length == 12 && matches!(bytes[0], 2 | 3 | 6 | 7) => {}
        0 | ERROR_MORE_DATA => {
            return Err(Error::other(
                "Windows хранит состояние записи в неизвестном формате.",
            ));
        }
        code => return Err(Error::from_raw_os_error(code as i32)),
    }
    bytes[0] = (bytes[0] & !1) | u8::from(!enabled);
    bytes[4..].fill(0);
    if !enabled {
        let mut time = FILETIME::default();
        unsafe { GetSystemTimeAsFileTime(&mut time) };
        bytes[4..8].copy_from_slice(&time.dwLowDateTime.to_le_bytes());
        bytes[8..].copy_from_slice(&time.dwHighDateTime.to_le_bytes());
    }
    let code = unsafe {
        RegSetValueExW(
            key.0,
            name.as_ptr(),
            0,
            REG_BINARY,
            bytes.as_ptr(),
            bytes.len() as u32,
        )
    };
    if code != 0 {
        return Err(Error::from_raw_os_error(code as i32));
    }
    Ok(())
}

fn restore_backup(key: &[u16]) -> std::io::Result<()> {
    let source = create(HKEY_CURRENT_USER, BACKUP)?;
    let destination = create(HKEY_CURRENT_USER, RUN)?;
    let value = raw_value(&source, key)
        .ok_or_else(|| std::io::Error::other("Запись изменилась или уже удалена"))?;
    let status = unsafe {
        RegQueryValueExW(
            destination.0,
            key.as_ptr(),
            null(),
            null_mut(),
            null_mut(),
            null_mut(),
        )
    };
    if status != windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND {
        return Err(std::io::Error::other(
            "Место назначения занято или недоступно",
        ));
    }
    let code = unsafe {
        RegSetValueExW(
            destination.0,
            key.as_ptr(),
            0,
            value.0,
            value.1.as_ptr(),
            value.1.len() as u32,
        )
    };
    if code != 0 {
        return Err(std::io::Error::from_raw_os_error(code as i32));
    }
    if raw_value(&source, key).as_ref() != Some(&value) {
        unsafe {
            RegDeleteValueW(destination.0, key.as_ptr());
        }
        return Err(std::io::Error::other("Запись изменилась во время операции"));
    }
    let code = unsafe { RegDeleteValueW(source.0, key.as_ptr()) };
    if code != 0 {
        unsafe {
            RegDeleteValueW(destination.0, key.as_ptr());
        }
        return Err(std::io::Error::from_raw_os_error(code as i32));
    }
    Ok(())
}

fn create(root: HKEY, path: &str) -> std::io::Result<Key> {
    let mut handle = null_mut();
    let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let code = unsafe {
        RegCreateKeyExW(
            root,
            path.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            null(),
            &mut handle,
            null_mut(),
        )
    };
    if code == 0 {
        Ok(Key(handle))
    } else {
        Err(std::io::Error::from_raw_os_error(code as i32))
    }
}

fn raw_value(key: &Key, label: &[u16]) -> Option<(u32, Vec<u8>)> {
    let (mut length, mut kind) = (0, 0);
    unsafe {
        if RegQueryValueExW(
            key.0,
            label.as_ptr(),
            null(),
            &mut kind,
            null_mut(),
            &mut length,
        ) != 0
            || length > 1024 * 1024
            || !matches!(kind, REG_SZ | REG_EXPAND_SZ)
        {
            return None;
        }
        let mut bytes = vec![0u8; length as usize];
        if RegQueryValueExW(
            key.0,
            label.as_ptr(),
            null(),
            &mut kind,
            bytes.as_mut_ptr(),
            &mut length,
        ) != 0
        {
            return None;
        }
        bytes.truncate(length as usize);
        Some((kind, bytes))
    }
}

fn status(key: Option<&Key>, name: &str) -> Option<bool> {
    let key = key?;
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut bytes = [0u8; 64];
    let mut len = bytes.len() as u32;
    let mut kind = 0;
    if unsafe {
        RegQueryValueExW(
            key.0,
            name.as_ptr(),
            null(),
            &mut kind,
            bytes.as_mut_ptr(),
            &mut len,
        )
    } != 0
        || kind != REG_BINARY
        || len < 4
    {
        return None;
    }
    match bytes[0] {
        2 | 6 => Some(true),
        3 | 7 => Some(false),
        _ => None,
    }
}

fn values(key: &Key) -> Vec<(String, String)> {
    let mut result = Vec::new();
    let mut name = vec![0u16; 16384];
    let mut data = vec![0u16; 32768];
    for index in 0.. {
        let (mut name_size, mut data_size) = (name.len() as u32, (data.len() * 2) as u32);
        let mut kind = 0;
        let status = unsafe {
            RegEnumValueW(
                key.0,
                index,
                name.as_mut_ptr(),
                &mut name_size,
                null(),
                &mut kind,
                data.as_mut_ptr().cast(),
                &mut data_size,
            )
        };
        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        if status == ERROR_MORE_DATA {
            continue;
        }
        if status != 0 {
            break;
        }
        if kind == REG_SZ || kind == REG_EXPAND_SZ {
            let name = String::from_utf16_lossy(&name[..name_size as usize]);
            let command = String::from_utf16_lossy(&data[..data_size as usize / 2]);
            result.push((name, command.trim_end_matches('\0').to_owned()));
        }
    }
    result
}

fn executable(command: &str) -> Option<PathBuf> {
    let wide: Vec<u16> = command.encode_utf16().chain([0]).collect();
    let mut args = 0;
    unsafe {
        let argv = CommandLineToArgvW(wide.as_ptr(), &mut args);
        if argv.is_null() || args < 1 {
            return None;
        }
        let first = *argv;
        let mut len = 0;
        while *first.add(len) != 0 {
            len += 1;
        }
        let path = PathBuf::from(String::from_utf16_lossy(std::slice::from_raw_parts(
            first, len,
        )));
        windows_sys::Win32::Foundation::LocalFree(argv.cast());
        path.is_absolute().then_some(path)
    }
}

pub(super) fn known(id: &GUID) -> Option<PathBuf> {
    let mut path = null_mut();
    if unsafe { SHGetKnownFolderPath(id, 0, null_mut(), &mut path) } < 0 || path.is_null() {
        return None;
    }
    unsafe {
        let mut len = 0;
        while *path.add(len) != 0 {
            len += 1;
        }
        let value = PathBuf::from(String::from_utf16_lossy(std::slice::from_raw_parts(
            path, len,
        )));
        CoTaskMemFree(path.cast());
        Some(value)
    }
}

pub fn open_settings() {
    unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            null_mut(),
            w!("open"),
            w!("ms-settings:startupapps"),
            null(),
            null(),
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        );
    }
}
