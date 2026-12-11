use std::io::Read;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{CloseHandle, FreeLibrary, HANDLE, HMODULE};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath};

type Export = unsafe extern "system" fn() -> isize;
type Open = unsafe extern "system" fn(*mut HANDLE) -> i32;
type Load = unsafe extern "system" fn(HANDLE, *const u8, usize) -> i32;
type Execute = unsafe extern "system" fn(
    HANDLE,
    *const u8,
    *const u64,
    usize,
    *mut u64,
    usize,
    *mut usize,
) -> i32;

struct Library(HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.0);
        }
    }
}

pub struct IntelTemperature {
    handle: HANDLE,
    _library: Library,
    execute: Execute,
}

impl Drop for IntelTemperature {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

impl IntelTemperature {
    pub fn open() -> Option<Self> {
        if !supported() {
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        let module = exe.parent()?.join("modules").join("IntelMSR.bin");
        let mut blob = Vec::new();
        const MAX_MODULE_SIZE: u64 = 256 * 1024;
        std::fs::File::open(module)
            .ok()?
            .take(MAX_MODULE_SIZE + 1)
            .read_to_end(&mut blob)
            .ok()?;
        if blob.is_empty() || blob.len() as u64 > MAX_MODULE_SIZE {
            return None;
        }
        let path = program_files()?.join("PawnIO").join("PawnIOLib.dll");
        let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let module = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return None;
        }
        let library = Library(module);
        unsafe {
            let open = std::mem::transmute::<Export, Open>(GetProcAddress(
                module,
                c"pawnio_open".as_ptr().cast(),
            )?);
            let load = std::mem::transmute::<Export, Load>(GetProcAddress(
                module,
                c"pawnio_load".as_ptr().cast(),
            )?);
            let execute = std::mem::transmute::<Export, Execute>(GetProcAddress(
                module,
                c"pawnio_execute".as_ptr().cast(),
            )?);
            let mut handle = null_mut();
            if open(&mut handle) < 0 || handle.is_null() {
                return None;
            }
            let reader = Self {
                handle,
                _library: library,
                execute,
            };
            (load(handle, blob.as_ptr(), blob.len()) >= 0).then_some(reader)
        }
    }

    pub fn read(&self) -> Option<f64> {
        // Intel IA32_TEMPERATURE_TARGET and IA32_PACKAGE_THERM_STATUS.
        let target = self.read_register(0x1a2)?;
        let package = self.read_register(0x1b1)?;
        decode(target, package)
    }

    fn read_register(&self, register: u64) -> Option<u64> {
        let (mut value, mut written) = (0, 0);
        let status = unsafe {
            (self.execute)(
                self.handle,
                c"ioctl_read_msr".as_ptr().cast(),
                &register,
                1,
                &mut value,
                1,
                &mut written,
            )
        };
        (status >= 0 && written == 1).then_some(value)
    }
}

fn program_files() -> Option<PathBuf> {
    let mut buffer = null_mut();
    unsafe {
        if SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, null_mut(), &mut buffer) < 0
            || buffer.is_null()
        {
            return None;
        }
        let mut count = 0;
        while *buffer.add(count) != 0 {
            count += 1;
        }
        let path = std::ffi::OsString::from_wide(std::slice::from_raw_parts(buffer, count));
        CoTaskMemFree(buffer.cast());
        Some(path.into())
    }
}

fn supported() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::__cpuid;
        let vendor = __cpuid(0);
        if vendor.eax < 6
            || (vendor.ebx, vendor.edx, vendor.ecx) != (0x756e6547, 0x49656e69, 0x6c65746e)
        {
            return false;
        }
        __cpuid(1).edx & (1 << 5) != 0 && __cpuid(6).eax & (1 << 6) != 0
    }
    #[cfg(not(target_arch = "x86_64"))]
    false
}

fn decode(target: u64, package: u64) -> Option<f64> {
    if package & (1 << 31) == 0 {
        return None;
    }
    let tj_max = ((target >> 16) & 0xff) as i32;
    let delta = ((package >> 16) & 0x7f) as i32;
    let celsius = tj_max - delta;
    ((50..=125).contains(&tj_max) && (0..=125).contains(&celsius)).then_some(f64::from(celsius))
}

#[cfg(test)]
mod tests {
    #[test]
    fn decodes_package_temperature_and_rejects_invalid_samples() {
        let target = 100 << 16;
        let reading = 42 << 16;
        assert_eq!(super::decode(target, (1 << 31) | reading), Some(58.0));
        assert_eq!(super::decode(target, reading), None);
        assert_eq!(super::decode(0, (1 << 31) | reading), None);
    }
}
