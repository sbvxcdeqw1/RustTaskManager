use std::collections::{BTreeMap, HashSet};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows_sys::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_SMALLICON, SHGFI_SYSICONINDEX, SHGetFileInfoW,
};
use windows_sys::core::w;

#[derive(Clone, Default)]
pub struct Icons {
    pub images: usize,
    indices: BTreeMap<PathBuf, Option<i32>>,
    names: BTreeMap<PathBuf, String>,
}

impl Icons {
    pub fn load<'a>(cache: &mut Arc<Self>, paths: impl IntoIterator<Item = &'a PathBuf>) {
        let mut seen = HashSet::new();
        let queue: Vec<_> = paths
            .into_iter()
            .filter(|path| !cache.indices.contains_key(*path) && seen.insert(*path))
            .take(28)
            .cloned()
            .collect();
        if queue.is_empty() {
            return;
        }
        let icons = Arc::make_mut(cache);
        for path in queue {
            let filename: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            let mut info = SHFILEINFOW::default();
            let images = unsafe {
                SHGetFileInfoW(
                    filename.as_ptr(),
                    0,
                    &mut info,
                    std::mem::size_of::<SHFILEINFOW>() as u32,
                    SHGFI_SMALLICON | SHGFI_SYSICONINDEX,
                )
            };
            if images != 0 {
                icons.images = images;
            }
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
                && let Some(name) = file_name(&filename)
            {
                icons.names.insert(path.clone(), name);
            }
            icons
                .indices
                .insert(path, (images != 0).then_some(info.iIcon));
        }
    }

    pub fn index(&self, path: Option<&Path>) -> i32 {
        path.and_then(|path| self.indices.get(path).copied().flatten())
            .unwrap_or(-2)
    }

    pub fn label(&self, path: Option<&Path>) -> Option<&str> {
        path.and_then(|path| self.names.get(path))
            .map(String::as_str)
    }
}

fn file_name(filename: &[u16]) -> Option<String> {
    let mut handle = 0;
    unsafe {
        let len = GetFileVersionInfoSizeW(filename.as_ptr(), &mut handle);
        if len == 0 || len > 1024 * 1024 {
            return None;
        }
        let mut data = vec![0u32; (len as usize).div_ceil(4)];
        if GetFileVersionInfoW(filename.as_ptr(), 0, len, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let mut pointer = std::ptr::null_mut();
        let mut units = 0;
        let mut translations = vec![(0x0409u16, 0x04b0u16), (0x0419, 0x04b0)];
        if VerQueryValueW(
            data.as_ptr().cast(),
            w!("\\VarFileInfo\\Translation"),
            &mut pointer,
            &mut units,
        ) != 0
            && !pointer.is_null()
            && (4..=1024).contains(&units)
        {
            let words = std::slice::from_raw_parts(pointer.cast::<u16>(), units as usize / 2);
            translations.splice(
                0..0,
                words
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&[locale, page]| (locale, page)),
            );
        }
        for (locale, page) in translations {
            let key: Vec<u16> =
                format!("\\StringFileInfo\\{locale:04x}{page:04x}\\FileDescription")
                    .encode_utf16()
                    .chain([0])
                    .collect();
            if VerQueryValueW(data.as_ptr().cast(), key.as_ptr(), &mut pointer, &mut units) != 0
                && !pointer.is_null()
                && (2..=100).contains(&units)
            {
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(
                    pointer.cast::<u16>(),
                    units as usize,
                ));
                let label = name.trim_end_matches('\0').trim();
                if label.chars().any(|c| c.is_alphanumeric()) {
                    return Some(label.to_owned());
                }
            }
        }
    }
    None
}
