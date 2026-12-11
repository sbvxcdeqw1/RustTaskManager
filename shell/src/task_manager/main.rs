#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod charts;
#[cfg(windows)]
mod chrome;
#[cfg(windows)]
mod devices;
#[cfg(windows)]
mod hardware;
#[cfg(windows)]
mod icons;
#[cfg(windows)]
mod instance;
#[cfg(windows)]
mod integration;
#[cfg(windows)]
mod intel_temperature;
#[cfg(windows)]
mod layout;
#[cfg(windows)]
mod menu;
#[cfg(windows)]
mod performance;
#[cfg(windows)]
mod row_text;
#[cfg(windows)]
mod sample;
#[cfg(windows)]
mod scroll;
#[cfg(windows)]
mod services;
#[cfg(windows)]
mod startup;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod tracing;
#[cfg(windows)]
mod tree;
#[cfg(windows)]
mod view;

#[cfg(windows)]
fn main() {
    use std::ptr::null;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Controls::{BufferedPaintInit, BufferedPaintUnInit};

    let com = unsafe {
        CoInitializeEx(
            null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    } >= 0;
    if let Some(success) = integration::handle_command() {
        if com {
            unsafe { CoUninitialize() };
        }
        std::process::exit(i32::from(!success));
    }
    let painting = unsafe { BufferedPaintInit() } >= 0;
    let result = view::run();
    unsafe {
        if painting {
            BufferedPaintUnInit();
        }
        if com {
            CoUninitialize();
        }
    }
    if let Err(error) = result {
        view::error(&error.to_string());
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("RustTaskManager requires Windows.");
}
