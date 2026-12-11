use super::intel_temperature::IntelTemperature;
use std::mem::size_of;
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Variant::{
    VARIANT, VariantClear, VariantToDouble, VariantToStringAlloc,
};
use windows::Win32::System::Wmi::{
    IWbemLocator, IWbemServices, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY,
    WBEM_GENERIC_FLAG_TYPE, WbemLocator,
};
use windows::core::BSTR;
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};
use windows_sys::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, LOGICAL_PROCESSOR_RELATIONSHIP, RelationProcessorCore,
    RelationProcessorPackage,
};
use windows_sys::Win32::System::Threading::{ALL_PROCESSOR_GROUPS, GetActiveProcessorCount};
use windows_sys::core::w;

const PROCESSOR_KEY: *const u16 = w!(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0");

pub struct Cpu {
    pub name: String,
    pub cores: u32,
    pub logical: u32,
    pub packages: u32,
    pub base_mhz: Option<u32>,
}

impl Cpu {
    pub fn read() -> Self {
        let mut name = [0u16; 128];
        let mut bytes = size_of::<[u16; 128]>() as u32;
        let mut clock = 0u32;
        let mut clock_len = 4;
        unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                PROCESSOR_KEY,
                w!("ProcessorNameString"),
                RRF_RT_REG_SZ,
                null_mut(),
                name.as_mut_ptr().cast(),
                &mut bytes,
            );
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                PROCESSOR_KEY,
                w!("~MHz"),
                RRF_RT_REG_DWORD,
                null_mut(),
                (&raw mut clock).cast(),
                &mut clock_len,
            );
        }
        let length = name
            .iter()
            .position(|&part| part == 0)
            .unwrap_or(name.len());
        Self {
            name: String::from_utf16_lossy(&name[..length])
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            cores: count_groups(RelationProcessorCore),
            logical: unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) },
            packages: count_groups(RelationProcessorPackage),
            base_mhz: (clock != 0).then_some(clock),
        }
    }
}

fn count_groups(relation: LOGICAL_PROCESSOR_RELATIONSHIP) -> u32 {
    let mut needed = 0u32;
    unsafe {
        GetLogicalProcessorInformationEx(relation, null_mut(), &mut needed);
    }
    if needed == 0 || needed > 4 * 1024 * 1024 {
        return 0;
    }
    let mut data = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
    if unsafe { GetLogicalProcessorInformationEx(relation, data.as_mut_ptr().cast(), &mut needed) }
        == 0
    {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), needed as usize) };
    let mut offset = 0;
    let mut count = 0;
    while let Some(header) = bytes.get(offset..offset + 8) {
        let length = u32::from_ne_bytes(header[4..8].try_into().unwrap_or_default()) as usize;
        if length < 8 || length > bytes.len() - offset {
            break;
        }
        count += 1;
        offset += length;
    }
    count
}

pub struct Gpu {
    pub id: u64,
    pub name: String,
    pub vendor: u32,
    pub dedicated: u64,
    pub shared: u64,
}

pub fn gpus() -> Vec<Gpu> {
    let mut devices: Vec<Gpu> = Vec::new();
    unsafe {
        let Ok(factory): windows::core::Result<IDXGIFactory1> = CreateDXGIFactory1() else {
            return devices;
        };
        for index in 0..64 {
            let Ok(adapter) = factory.EnumAdapters1(index) else {
                break;
            };
            let Ok(info) = adapter.GetDesc1() else {
                continue;
            };
            if info.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || info.VendorId == 0x1414 {
                continue;
            }
            let id = (u64::from(info.AdapterLuid.HighPart as u32) << 32)
                | u64::from(info.AdapterLuid.LowPart);
            if devices.iter().any(|entry| entry.id == id) {
                continue;
            }
            let length = info
                .Description
                .iter()
                .position(|&part| part == 0)
                .unwrap_or(info.Description.len());
            devices.push(Gpu {
                id,
                name: String::from_utf16_lossy(&info.Description[..length]),
                vendor: info.VendorId,
                dedicated: info.DedicatedVideoMemory as u64,
                shared: info.SharedSystemMemory as u64,
            });
        }
    }
    devices
}

pub fn luid(value: &str) -> Option<u64> {
    let tail = value.split_once("luid_")?.1;
    let mut tokens = tail.split('_');
    let high = u32::from_str_radix(tokens.next()?.strip_prefix("0x")?, 16).ok()?;
    let low = u32::from_str_radix(tokens.next()?.strip_prefix("0x")?, 16).ok()?;
    Some((u64::from(high) << 32) | u64::from(low))
}

type Int = unsafe extern "C" fn() -> i32;
type Count = unsafe extern "C" fn(*mut u32) -> i32;
type Device = *mut core::ffi::c_void;
type ByIndex = unsafe extern "C" fn(u32, *mut Device) -> i32;
type Temperature = unsafe extern "C" fn(Device, u32, *mut u32) -> i32;

struct Nvml {
    module: HMODULE,
    stop: Option<Int>,
    device: Device,
    temperature: Option<Temperature>,
    reading: Option<f64>,
    last: Option<Instant>,
}

impl Nvml {
    fn open() -> Option<Self> {
        unsafe {
            let module = LoadLibraryExW(w!("nvml.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if module.is_null() {
                return None;
            }
            let mut handle = Self {
                module,
                stop: None,
                device: null_mut(),
                temperature: None,
                reading: None,
                last: None,
            };
            let init: Int =
                std::mem::transmute(GetProcAddress(module, c"nvmlInit_v2".as_ptr().cast())?);
            let stop: Int =
                std::mem::transmute(GetProcAddress(module, c"nvmlShutdown".as_ptr().cast())?);
            let count: Count = std::mem::transmute(GetProcAddress(
                module,
                c"nvmlDeviceGetCount_v2".as_ptr().cast(),
            )?);
            let index: ByIndex = std::mem::transmute(GetProcAddress(
                module,
                c"nvmlDeviceGetHandleByIndex_v2".as_ptr().cast(),
            )?);
            let temperature: Temperature = std::mem::transmute(GetProcAddress(
                module,
                c"nvmlDeviceGetTemperature".as_ptr().cast(),
            )?);
            if init() != 0 {
                return None;
            }
            handle.stop = Some(stop);
            let mut devices = 0;
            if count(&mut devices) != 0 || devices != 1 || index(0, &mut handle.device) != 0 {
                return None;
            }
            handle.temperature = Some(temperature);
            Some(handle)
        }
    }

    fn temperature(&mut self) -> Option<f64> {
        if self
            .last
            .is_none_or(|instant| instant.elapsed() >= Duration::from_secs(2))
        {
            self.last = Some(Instant::now());
            let mut degrees = 0u32;
            self.reading = self.temperature.and_then(|get| {
                (unsafe { get(self.device, 0, &mut degrees) } == 0 && degrees > 0 && degrees <= 150)
                    .then_some(f64::from(degrees))
            });
        }
        self.reading
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe {
            if let Some(stop) = self.stop {
                stop();
            }
            FreeLibrary(self.module);
        }
    }
}

#[derive(Default)]
pub struct Temperatures {
    cpu_provider: Option<IWbemServices>,
    cpu_checked: Option<Instant>,
    cpu_reading: Option<(f64, &'static str)>,
    cpu_direct: Option<IntelTemperature>,
    driver_checked: Option<Instant>,
    nvidia: Option<Nvml>,
    nvidia_adapter: Option<u64>,
}

impl Temperatures {
    pub fn new(adapters: &[Gpu]) -> Self {
        let targets: Vec<_> = adapters.iter().filter(|gpu| gpu.vendor == 0x10de).collect();
        if let [adapter] = targets.as_slice()
            && let Some(nvml) = Nvml::open()
        {
            return Self {
                nvidia_adapter: Some(adapter.id),
                nvidia: Some(nvml),
                ..Default::default()
            };
        }
        Self::default()
    }

    pub fn gpu(&mut self, id: u64) -> Option<f64> {
        if self.nvidia_adapter == Some(id) {
            self.nvidia.as_mut().and_then(Nvml::temperature)
        } else {
            None
        }
    }

    pub fn cpu(&mut self) -> Option<(f64, &'static str)> {
        if self.cpu_direct.is_none()
            && self
                .driver_checked
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(30))
        {
            self.driver_checked = Some(Instant::now());
            self.cpu_direct = IntelTemperature::open();
        }
        if let Some(reader) = self.cpu_direct.as_ref() {
            if let Some(degrees) = reader.read() {
                return Some((degrees, "датчик Intel"));
            }
            self.cpu_direct = None;
            self.driver_checked = Some(Instant::now());
        }
        let wait = if self.cpu_provider.is_some() { 5 } else { 60 };
        if self
            .cpu_checked
            .is_some_and(|last| last.elapsed() < Duration::from_secs(wait))
        {
            return self.cpu_reading;
        }
        self.cpu_checked = Some(Instant::now());
        if self.cpu_provider.is_none() {
            self.cpu_provider = cpu_provider();
        }
        self.cpu_reading = self
            .cpu_provider
            .as_ref()
            .and_then(cpu_temperature)
            .map(|degrees| (degrees, "WMI"));
        if self.cpu_reading.is_none() {
            self.cpu_provider = None;
        }
        self.cpu_reading
    }
}

fn cpu_provider() -> Option<IWbemServices> {
    unsafe {
        let locator: IWbemLocator =
            CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
        let empty = BSTR::new();
        ["root\\LibreHardwareMonitor", "root\\OpenHardwareMonitor"]
            .into_iter()
            .find_map(|namespace| {
                locator
                    .ConnectServer(
                        &BSTR::from(namespace),
                        &empty,
                        &empty,
                        &empty,
                        128,
                        &empty,
                        None,
                    )
                    .ok()
            })
    }
}

fn cpu_temperature(service: &IWbemServices) -> Option<f64> {
    unsafe {
        let flags =
            WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0);
        let rows = service
            .ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from(
                    "SELECT Name, Identifier, Value FROM Sensor WHERE SensorType = 'Temperature'",
                ),
                flags,
                None,
            )
            .ok()?;
        for _ in 0..128 {
            let mut objects = [None];
            let mut count = 0;
            if rows.Next(75, &mut objects, &mut count).is_err() || count == 0 {
                break;
            }
            let Some(sensor) = objects[0].take() else {
                break;
            };
            let mut name = VARIANT::default();
            let mut id = VARIANT::default();
            let mut value = VARIANT::default();
            let found = sensor
                .Get(windows::core::w!("Name"), 0, &mut name, None, None)
                .is_ok()
                && sensor
                    .Get(windows::core::w!("Identifier"), 0, &mut id, None, None)
                    .is_ok()
                && sensor
                    .Get(windows::core::w!("Value"), 0, &mut value, None, None)
                    .is_ok();
            let reading = found
                .then(|| {
                    let name = variant_text(&name)?.to_ascii_lowercase();
                    let id = variant_text(&id)?.to_ascii_lowercase();
                    if !(id.contains("/intelcpu/") || id.contains("/amdcpu/")) {
                        return None;
                    }
                    if !matches!(
                        name.as_str(),
                        "cpu package" | "core (tctl/tdie)" | "cpu (tctl/tdie)"
                    ) {
                        return None;
                    }
                    VariantToDouble(&value)
                        .ok()
                        .filter(|value| (1.0..=150.0).contains(value))
                })
                .flatten();
            let _ = VariantClear(&mut name);
            let _ = VariantClear(&mut id);
            let _ = VariantClear(&mut value);
            if reading.is_some() {
                return reading;
            }
        }
        None
    }
}

fn variant_text(value: &VARIANT) -> Option<String> {
    unsafe {
        let text = VariantToStringAlloc(value).ok()?;
        let result = text.to_string().ok();
        CoTaskMemFree(Some(text.0.cast()));
        result
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_adapter_not_engine_or_physical_instance() {
        let a = super::luid("pid_42_luid_0x00000000_0x0000fe80_phys_0_eng_1_engtype_3D");
        let b = super::luid("luid_0x00000000_0x0000FE80_phys_1");
        assert_eq!(a, Some(0xfe80));
        assert_eq!(a, b);
        assert_eq!(super::luid("pid_42"), None);
    }
}
