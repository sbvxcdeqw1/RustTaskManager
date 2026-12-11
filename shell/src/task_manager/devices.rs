use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_BUFFER_OVERFLOW, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::NetworkManagement::IpHelper::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::*;

#[derive(Default)]
pub struct Devices {
    disks: BTreeMap<u32, Disk>,
    adapters: BTreeMap<String, Adapter>,
    updated: Option<Instant>,
}

#[derive(Default)]
pub struct Disk {
    pub model: String,
    pub kind: String,
    pub size: Option<u64>,
}

#[derive(Default)]
pub struct Adapter {
    pub model: String,
    pub alias: String,
    pub kind: &'static str,
    pub suffix: String,
    pub ipv4: Vec<String>,
    pub ipv6: Vec<String>,
    pub link: u64,
}

impl Devices {
    pub fn disk(&mut self, instance: &str) -> Option<&Disk> {
        let index = instance.split_whitespace().next()?.parse().ok()?;
        Some(self.disks.entry(index).or_insert_with(|| disk(index)))
    }

    pub fn refresh_adapters(&mut self) {
        if self
            .updated
            .is_none_or(|last| last.elapsed() >= Duration::from_secs(10))
        {
            if let Some(adapters) = adapters() {
                self.adapters = adapters;
            }
            self.updated = Some(Instant::now());
        }
    }

    pub fn adapter(&self, instance: &str) -> Option<&Adapter> {
        let (name, occurrence) = instance
            .rsplit_once('#')
            .filter(|(_, suffix)| suffix.parse::<u32>().is_ok())
            .unwrap_or((instance, ""));
        let key = adapter_key(name);
        self.adapters
            .get(&format!("{key}#{occurrence}"))
            .or_else(|| {
                if occurrence.is_empty() {
                    self.adapters.get(&key)
                } else {
                    None
                }
            })
    }
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn ioctl(
    handle: &Handle,
    code: u32,
    query: Option<&STORAGE_PROPERTY_QUERY>,
    output: &mut [usize],
) -> Option<usize> {
    let (input, length) = query.map_or((null(), 0), |query| {
        (
            std::ptr::from_ref(query).cast(),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
        )
    });
    let mut written = 0;
    (unsafe {
        DeviceIoControl(
            handle.0,
            code,
            input,
            length,
            output.as_mut_ptr().cast(),
            size_of_val(output) as u32,
            &mut written,
            null_mut(),
        )
    } != 0)
        .then_some(written as usize)
}

#[allow(non_upper_case_globals)] // The Windows SDK uses BusType* names.
fn disk(index: u32) -> Disk {
    let path: Vec<u16> = format!(r"\\.\PhysicalDrive{index}")
        .encode_utf16()
        .chain([0])
        .collect();
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Disk::default();
    }
    let handle = Handle(handle);
    let mut buffer = [0usize; 256];
    let size = ioctl(&handle, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, None, &mut buffer)
        .filter(|&bytes| bytes >= size_of::<DISK_GEOMETRY_EX>())
        .and_then(|_| {
            u64::try_from(unsafe { (*buffer.as_ptr().cast::<DISK_GEOMETRY_EX>()).DiskSize }).ok()
        });
    let mut query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let Some(written) = ioctl(
        &handle,
        IOCTL_STORAGE_QUERY_PROPERTY,
        Some(&query),
        &mut buffer,
    )
    .filter(|&bytes| bytes >= size_of::<STORAGE_DEVICE_DESCRIPTOR>()) else {
        return Disk {
            size,
            ..Default::default()
        };
    };
    let info = unsafe { &*buffer.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>() };
    let bus = match info.BusType {
        BusTypeNvme => "NVMe",
        BusTypeSata | BusTypeAta => "SATA",
        BusTypeUsb => "USB",
        BusTypeSas => "SAS",
        BusTypeScsi => "SCSI",
        BusTypeRAID => "RAID",
        BusTypeSd => "SD",
        BusTypeVirtual | BusTypeFileBackedVirtual => "Виртуальный",
        _ => "",
    };
    let data = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), written) };
    let string = |offset: u32| {
        data.get(offset as usize..)
            .filter(|_| offset != 0)
            .and_then(|bytes| bytes.split(|&byte| byte == 0).next())
            .map_or_else(String::new, |bytes| {
                String::from_utf8_lossy(bytes).trim().into()
            })
    };
    let product = string(info.ProductIdOffset);
    let vendor = string(info.VendorIdOffset);
    let model = if vendor.is_empty()
        || product
            .to_ascii_lowercase()
            .starts_with(&vendor.to_ascii_lowercase())
    {
        product
    } else {
        format!("{vendor} {product}").trim().into()
    };
    query.PropertyId = StorageDeviceSeekPenaltyProperty;
    let media = if ioctl(
        &handle,
        IOCTL_STORAGE_QUERY_PROPERTY,
        Some(&query),
        &mut buffer,
    )
    .is_some_and(|bytes| bytes >= size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>())
    {
        if unsafe { (*buffer.as_ptr().cast::<DEVICE_SEEK_PENALTY_DESCRIPTOR>()).IncursSeekPenalty }
        {
            "HDD"
        } else {
            "SSD"
        }
    } else {
        ""
    };
    let kind = match (media, bus) {
        ("", bus) => bus.to_owned(),
        (media, "") => media.to_owned(),
        (media, bus) => format!("{media} ({bus})"),
    };
    Disk { model, kind, size }
}

fn adapters() -> Option<BTreeMap<String, Adapter>> {
    let mut bytes = 15 * 1024;
    let mut buffer = Vec::<usize>::new();
    loop {
        buffer.resize((bytes as usize).div_ceil(size_of::<usize>()), 0);
        let result = unsafe {
            GetAdaptersAddresses(
                0,
                GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER,
                null(),
                buffer.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if result == 0 {
            break;
        }
        if result != ERROR_BUFFER_OVERFLOW || bytes > 1024 * 1024 {
            return None;
        }
    }
    let mut result = BTreeMap::new();
    let mut pointer = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    let mut counts = BTreeMap::new();
    while let Some(row) = unsafe { pointer.as_ref() } {
        pointer = row.Next;
        let mut adapter = Adapter {
            model: wide(row.Description),
            alias: wide(row.FriendlyName),
            suffix: wide(row.DnsSuffix),
            kind: match row.IfType {
                6 => "Ethernet",
                23 => "PPP",
                24 => "Loopback",
                71 => "Wi-Fi",
                131 => "Туннель",
                _ => "Сетевой интерфейс",
            },
            link: row.TransmitLinkSpeed.max(row.ReceiveLinkSpeed),
            ..Default::default()
        };
        let mut address = row.FirstUnicastAddress;
        while let Some(entry) = unsafe { address.as_ref() } {
            address = entry.Next;
            let socket = entry.Address;
            if socket.lpSockaddr.is_null() || socket.iSockaddrLength < 2 {
                continue;
            }
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    socket.lpSockaddr.cast::<u8>(),
                    socket.iSockaddrLength as usize,
                )
            };
            match u16::from_ne_bytes([bytes[0], bytes[1]]) {
                2 if bytes.len() >= 16 => adapter
                    .ipv4
                    .push(Ipv4Addr::new(bytes[4], bytes[5], bytes[6], bytes[7]).to_string()),
                23 if bytes.len() >= 28 => {
                    let mut raw = [0; 16];
                    raw.copy_from_slice(&bytes[8..24]);
                    let mut scope = [0; 4];
                    scope.copy_from_slice(&bytes[24..28]);
                    let ip = Ipv6Addr::from(raw);
                    let scope = u32::from_ne_bytes(scope);
                    adapter.ipv6.push(if scope == 0 {
                        ip.to_string()
                    } else {
                        format!("{ip}%{scope}")
                    });
                }
                _ => {}
            }
        }
        let key = adapter_key(&adapter.model);
        let count = counts.entry(key.clone()).or_insert(0);
        let key = if *count > 0 {
            format!("{key}#{count}")
        } else {
            key
        };
        *count += 1;
        result.insert(key, adapter);
    }
    Some(result)
}

fn adapter_key(name: &str) -> String {
    name.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn wide(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    unsafe {
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    }
}
