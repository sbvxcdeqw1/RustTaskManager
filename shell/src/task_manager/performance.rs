use std::collections::{BTreeMap, VecDeque};
use std::ptr::{null, null_mut};

use super::devices::Devices;
use super::hardware::{self, Cpu, Gpu, Temperatures};
use windows_sys::Win32::System::Performance::*;
use windows_sys::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};

#[derive(Default)]
pub struct Memory {
    pub total: u64,
    pub available: u64,
    pub committed: u64,
    pub limit: u64,
    pub cache: u64,
    pub paged: u64,
    pub nonpaged: u64,
}

pub struct Reading {
    pub id: String,
    pub title: String,
    pub value: f64,
    pub ceiling: Option<f64>,
    pub detail: String,
    pub sidebar: String,
    pub sidebar_note: Option<String>,
    pub color: u32,
    pub info: Vec<String>,
    pub tracks: Vec<Track>,
    pub temperature: Option<f64>,
    pub available: bool,
}

pub struct Track {
    pub title: &'static str,
    pub value: Option<f64>,
    pub ceiling: f64,
    pub memory: bool,
}

pub struct Series {
    pub reading: Reading,
    pub points: VecDeque<f64>,
    pub auxiliary: Vec<VecDeque<Option<f64>>>,
}

#[derive(Default)]
pub struct Graphs {
    pub series: Vec<Series>,
}

impl Graphs {
    pub fn update(&mut self, current: Vec<Reading>) {
        let mut previous: BTreeMap<_, _> = self
            .series
            .drain(..)
            .map(|series| (series.reading.id, (series.points, series.auxiliary)))
            .collect();
        self.series = current
            .into_iter()
            .map(|reading| {
                let (mut points, mut auxiliary) = previous.remove(&reading.id).unwrap_or_default();
                if points.len() >= 60 {
                    points.pop_front();
                }
                if reading.available {
                    points.push_back(reading.value);
                }
                auxiliary.resize_with(reading.tracks.len(), VecDeque::new);
                for (points, track) in auxiliary.iter_mut().zip(&reading.tracks) {
                    if points.len() >= 60 {
                        points.pop_front();
                    }
                    points.push_back(track.value);
                }
                Series {
                    reading,
                    points,
                    auxiliary,
                }
            })
            .collect();
    }
}

pub struct Counters {
    query: PDH_HQUERY,
    detail_query: PDH_HQUERY,
    disk: PDH_HCOUNTER,
    disk_read: PDH_HCOUNTER,
    disk_write: PDH_HCOUNTER,
    disk_latency: PDH_HCOUNTER,
    processor_performance: PDH_HCOUNTER,
    devices: Devices,
    rx: PDH_HCOUNTER,
    tx: PDH_HCOUNTER,
    gpu: PDH_HCOUNTER,
    gpu_dedicated: PDH_HCOUNTER,
    gpu_shared: PDH_HCOUNTER,
    frequency: PDH_HCOUNTER,
    buffer: Vec<usize>,
    pub gpu_process: Option<BTreeMap<u32, f64>>,
    cpu_info: Option<Cpu>,
    adapters: Vec<Gpu>,
    temperatures: Temperatures,
}

impl Drop for Counters {
    fn drop(&mut self) {
        for query in [self.query, self.detail_query] {
            if !query.is_null() {
                unsafe {
                    PdhCloseQuery(query);
                }
            }
        }
    }
}

impl Counters {
    pub fn new() -> Self {
        let adapters = hardware::gpus();
        let mut source = Self {
            query: null_mut(),
            detail_query: null_mut(),
            disk: null_mut(),
            disk_read: null_mut(),
            disk_write: null_mut(),
            disk_latency: null_mut(),
            processor_performance: null_mut(),
            devices: Devices::default(),
            rx: null_mut(),
            tx: null_mut(),
            gpu: null_mut(),
            gpu_dedicated: null_mut(),
            gpu_shared: null_mut(),
            frequency: null_mut(),
            buffer: Vec::new(),
            gpu_process: None,
            temperatures: Temperatures::new(&adapters),
            adapters,
            cpu_info: Some(Cpu::read()),
        };
        unsafe {
            if PdhOpenQueryW(null(), 0, &mut source.query) == 0 {
                PdhOpenQueryW(null(), 0, &mut source.detail_query);
                for (path, counter) in [
                    ("\\PhysicalDisk(*)\\% Idle Time", &mut source.disk),
                    ("\\Network Interface(*)\\Bytes Received/sec", &mut source.rx),
                    ("\\Network Interface(*)\\Bytes Sent/sec", &mut source.tx),
                    ("\\GPU Engine(*)\\Utilization Percentage", &mut source.gpu),
                ] {
                    let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
                    PdhAddEnglishCounterW(source.query, path.as_ptr(), 0, counter);
                }
                if !source.detail_query.is_null() {
                    for (path, counter) in [
                        (
                            "\\PhysicalDisk(*)\\Disk Read Bytes/sec",
                            &mut source.disk_read,
                        ),
                        (
                            "\\PhysicalDisk(*)\\Disk Write Bytes/sec",
                            &mut source.disk_write,
                        ),
                        (
                            "\\PhysicalDisk(*)\\Avg. Disk sec/Transfer",
                            &mut source.disk_latency,
                        ),
                        (
                            "\\Processor Information(_Total)\\% Processor Performance",
                            &mut source.processor_performance,
                        ),
                        (
                            "\\GPU Adapter Memory(*)\\Dedicated Usage",
                            &mut source.gpu_dedicated,
                        ),
                        (
                            "\\GPU Adapter Memory(*)\\Shared Usage",
                            &mut source.gpu_shared,
                        ),
                        (
                            "\\Processor Information(_Total)\\Processor Frequency",
                            &mut source.frequency,
                        ),
                    ] {
                        let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
                        PdhAddEnglishCounterW(source.detail_query, path.as_ptr(), 0, counter);
                    }
                }
            }
        }
        source
    }

    fn read(&mut self, counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
        if counter.is_null() {
            return Vec::new();
        }
        let mut bytes = 0u32;
        let mut count = 0u32;
        unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut bytes,
                &mut count,
                null_mut(),
            );
            if bytes == 0 || bytes > 16 * 1024 * 1024 {
                return Vec::new();
            }
            self.buffer
                .resize((bytes as usize).div_ceil(std::mem::size_of::<usize>()), 0);
            let items = self
                .buffer
                .as_mut_ptr()
                .cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, items)
                != 0
            {
                return Vec::new();
            }
            std::slice::from_raw_parts(items, count as usize)
                .iter()
                .filter_map(|item| {
                    let value = item.FmtValue.Anonymous.doubleValue;
                    if item.szName.is_null() || item.FmtValue.CStatus > 1 || !value.is_finite() {
                        return None;
                    }
                    let mut len = 0;
                    while *item.szName.add(len) != 0 {
                        len += 1;
                    }
                    let name =
                        String::from_utf16_lossy(std::slice::from_raw_parts(item.szName, len));
                    Some((name, value.max(0.0)))
                })
                .collect()
        }
    }

    pub fn readings(&mut self, cpu: Option<f64>, memory: &Memory, detailed: bool) -> Vec<Reading> {
        let mut data = Vec::new();
        self.gpu_process = None;
        let counters_ready =
            !self.query.is_null() && unsafe { PdhCollectQueryData(self.query) } == 0;
        let detail_ready = detailed
            && !self.detail_query.is_null()
            && unsafe { PdhCollectQueryData(self.detail_query) } == 0;
        let current_mhz = detail_ready
            .then(|| {
                self.cpu_info
                    .as_ref()
                    .and_then(|cpu| cpu.base_mhz)
                    .zip(scalar(self.processor_performance))
                    .map(|(base, percent)| f64::from(base) * percent / 100.0)
                    .or_else(|| scalar(self.frequency))
            })
            .flatten();
        if let Some(value) = cpu {
            let temperature = detailed.then(|| self.temperatures.cpu()).flatten();
            let mut info = Vec::new();
            if let Some(cpu) = &self.cpu_info {
                if cpu.cores > 0 {
                    info.push(format!(
                        "Ядра: {}  ·  Логические процессоры: {}  ·  Сокеты: {}",
                        cpu.cores, cpu.logical, cpu.packages
                    ));
                }
                if let Some(base) = cpu.base_mhz {
                    info.push(format!(
                        "Базовая частота: {:.2} ГГц",
                        f64::from(base) / 1000.0
                    ));
                }
                if let Some(current) = current_mhz {
                    info.push(format!("Частота по Windows: {:.2} ГГц", current / 1000.0));
                }
            }
            info.push(temperature.map_or(
                "Температура ЦП: датчик недоступен".to_owned(),
                |(value, source)| format!("Температура ЦП: {value:.0} °C · {source}"),
            ));
            data.push(Reading {
                id: "cpu".into(),
                title: "ЦП".into(),
                value,
                ceiling: Some(100.0),
                detail: self.cpu_info.as_ref().map_or_else(
                    || format!("{value:.1}% загрузки"),
                    |cpu| format!("{}  ·  {value:.1}%", cpu.name),
                ),
                sidebar: current_mhz.map_or_else(
                    || format!("{value:.0}%"),
                    |mhz| format!("{value:.0}% · {:.2} ГГц", mhz / 1000.0),
                ),
                sidebar_note: None,
                color: 0x00d7_c084,
                info,
                tracks: Vec::new(),
                temperature: temperature.map(|(degrees, _)| degrees),
                available: true,
            });
        }
        if memory.total > 0 {
            let used = memory.total.saturating_sub(memory.available);
            let percent = used as f64 * 100.0 / memory.total as f64;
            let (unit, shift) = match memory.total {
                total if total >= 1 << 40 => ("ТиБ", 40),
                total if total >= 1 << 30 => ("ГиБ", 30),
                _ => ("МиБ", 20),
            };
            let divisor = (1_u64 << shift) as f64;
            data.push(Reading {
                id: "memory".into(),
                title: "Память".into(),
                value: percent,
                ceiling: Some(100.0),
                detail: format!("{} из {} занято", bytes(used), bytes(memory.total)),
                sidebar: format!(
                    "{:.1} / {:.1} {unit} · {percent:.0}%",
                    used as f64 / divisor,
                    memory.total as f64 / divisor,
                )
                .replace('.', ","),
                sidebar_note: None,
                color: 0x00ee_b4d9,
                info: Vec::new(),
                tracks: Vec::new(),
                temperature: None,
                available: true,
            });
        }
        if !counters_ready {
            return data;
        }
        let [read, write, response] = [self.disk_read, self.disk_write, self.disk_latency];
        let mut read_detail = |counter| {
            if detail_ready {
                self.read(counter)
            } else {
                Vec::new()
            }
        };
        let reads: BTreeMap<_, _> = read_detail(read).into_iter().collect();
        let writes: BTreeMap<_, _> = read_detail(write).into_iter().collect();
        let latency: BTreeMap<_, _> = read_detail(response).into_iter().collect();
        if detailed {
            self.devices.refresh_adapters();
        }
        for (name, idle) in self
            .read(self.disk)
            .into_iter()
            .filter(|(name, _)| name != "_Total")
        {
            let busy = (100.0 - idle).clamp(0.0, 100.0);
            let mut info = Vec::new();
            let read = reads.get(&name).copied();
            let write = writes.get(&name).copied();
            let rate = |value: Option<f64>| value.map_or_else(|| "—".into(), disk_rate);
            info.push(format!(
                "Чтение  {}   ·   Запись  {}",
                rate(read),
                rate(write)
            ));
            if let Some(seconds) = latency.get(&name) {
                info.push(format!(
                    "Среднее время ответа  ·  {:.2} мс",
                    seconds * 1000.0
                ));
            }
            let mut model = String::new();
            let mut kind = String::new();
            if let Some(disk) = detailed.then(|| self.devices.disk(&name)).flatten() {
                model.clone_from(&disk.model);
                kind.clone_from(&disk.kind);
                let mut specs = Vec::new();
                if !kind.is_empty() {
                    specs.push(kind.clone());
                }
                if let Some(size) = disk.size {
                    specs.push(format!("Ёмкость {}", bytes(size)));
                }
                if !specs.is_empty() {
                    info.push(specs.join("  ·  "));
                }
            }
            let title = name.split_once(' ').map_or_else(
                || format!("Диск {name}"),
                |(index, volumes)| format!("Диск {index} ({volumes})"),
            );
            data.push(Reading {
                id: format!("disk:{name}"),
                title,
                value: busy,
                ceiling: Some(100.0),
                detail: if model.is_empty() {
                    format!("{busy:.1}% активного времени")
                } else {
                    format!("{model}  ·  {busy:.1}% активно")
                },
                sidebar: if kind.is_empty() {
                    format!("{busy:.0}%")
                } else {
                    format!("{kind}  ·  {busy:.0}%")
                },
                sidebar_note: None,
                color: 0x007a_c894,
                info,
                tracks: throughput("Чтение", "Запись", read, write),
                temperature: None,
                available: true,
            });
        }
        let mut adapters: BTreeMap<String, (f64, f64)> = BTreeMap::new();
        for (name, value) in self.read(self.rx) {
            adapters.entry(name).or_default().0 = value;
        }
        for (name, value) in self.read(self.tx) {
            adapters.entry(name).or_default().1 = value;
        }
        for (name, (rx, tx)) in adapters {
            let mut info = vec![format!(
                "Отправка  {}   ·   Приём  {}",
                network_rate(tx),
                network_rate(rx)
            )];
            let adapter = self.devices.adapter(&name);
            let title = adapter
                .filter(|row| !row.alias.is_empty())
                .map_or_else(|| name.clone(), |row| row.alias.clone());
            if let Some(row) = adapter {
                let mut connection = format!("Подключение  ·  {}", row.kind);
                if row.link > 0 && row.link != u64::MAX {
                    connection.push_str(&format!("  ·  {}", network_rate(row.link as f64 / 8.0)));
                }
                info.push(connection);
                for (title, items) in [
                    ("DNS-суффикс", row.suffix.clone()),
                    ("IPv4", row.ipv4.join(", ")),
                    ("IPv6", row.ipv6.join(", ")),
                ] {
                    if !items.is_empty() {
                        info.push(format!("{title}  ·  {items}"));
                    }
                }
            }
            data.push(Reading {
                id: format!("net:{name}"),
                title,
                value: rx + tx,
                ceiling: None,
                detail: adapter.map_or(name, |row| row.model.clone()),
                sidebar: format!("↑ {}", network_rate(tx)).replace('.', ","),
                sidebar_note: Some(format!("↓ {}", network_rate(rx)).replace('.', ",")),
                color: 0x00cd_95ec,
                info,
                tracks: throughput("Приём", "Отправка", Some(rx), Some(tx)),
                temperature: None,
                available: true,
            });
        }
        let mut engines: BTreeMap<(u64, String), f64> = BTreeMap::new();
        let mut by_process: BTreeMap<u32, f64> = BTreeMap::new();
        for (name, value) in self.read(self.gpu) {
            if let Some(id) = hardware::luid(&name)
                && self.adapters.iter().any(|adapter| adapter.id == id)
                && let Some((process, engine)) = name.split_once("_luid_")
            {
                *engines.entry((id, engine.to_owned())).or_default() += value;
                if let Some(pid) = process
                    .strip_prefix("pid_")
                    .and_then(|pid| pid.parse().ok())
                {
                    let usage = by_process.entry(pid).or_default();
                    *usage = usage.max(value.clamp(0.0, 100.0));
                }
            }
        }
        if !by_process.is_empty() {
            self.gpu_process = Some(by_process);
        }
        let dedicated = if detail_ready {
            by_luid(self.read(self.gpu_dedicated))
        } else {
            BTreeMap::new()
        };
        let shared = if detail_ready {
            by_luid(self.read(self.gpu_shared))
        } else {
            BTreeMap::new()
        };
        for (index, adapter) in self.adapters.iter().enumerate() {
            let mut value: Option<f64> = None;
            let mut tracks: Vec<Track> = ["3D", "Copy", "Video Encode", "Video Decode"]
                .into_iter()
                .map(|title| Track {
                    title,
                    value: None,
                    ceiling: 100.0,
                    memory: false,
                })
                .collect();
            for ((_, engine), usage) in engines.iter().filter(|((luid, _), _)| *luid == adapter.id)
            {
                let usage = usage.clamp(0.0, 100.0);
                value = Some(value.unwrap_or_default().max(usage));
                let engine = engine
                    .split_once("_engtype_")
                    .map(|(_, kind)| kind)
                    .unwrap_or_default();
                let track = match engine {
                    "3D" => Some(0),
                    "Copy" => Some(1),
                    "VideoEncode" => Some(2),
                    "VideoDecode" => Some(3),
                    _ => None,
                };
                if let Some(track) = track {
                    tracks[track].value = Some(tracks[track].value.unwrap_or_default().max(usage));
                }
            }
            let dedicated_used = dedicated.get(&adapter.id).copied();
            let shared_used = shared.get(&adapter.id).copied();
            tracks.push(Track {
                title: "Выделенная память GPU",
                value: dedicated_used,
                ceiling: adapter.dedicated.max(1) as f64,
                memory: true,
            });
            tracks.push(Track {
                title: "Общая память GPU",
                value: shared_used,
                ceiling: adapter.shared.max(1) as f64,
                memory: true,
            });
            let temperature = detailed
                .then(|| self.temperatures.gpu(adapter.id))
                .flatten();
            let used = |sample: Option<f64>, capacity: u64| {
                format!(
                    "{} / {}",
                    sample.map_or("—".into(), |value| bytes(value as u64)),
                    bytes(capacity)
                )
            };
            data.push(Reading {
                id: format!("gpu:{:016x}", adapter.id),
                title: format!("GPU {index}"),
                value: value.unwrap_or_default(),
                ceiling: Some(100.0),
                detail: adapter.name.clone(),
                sidebar: value.map_or("—".into(), |value| format!("{value:.0}%")),
                sidebar_note: None,
                color: 0x00e3_a581,
                info: vec![
                    format!(
                        "Выделенная память: {}",
                        used(dedicated_used, adapter.dedicated)
                    ),
                    format!("Общая память: {}", used(shared_used, adapter.shared)),
                    temperature.map_or(
                        "Температура GPU: датчик недоступен".into(),
                        |temperature| format!("Температура GPU: {temperature:.0} °C"),
                    ),
                ],
                tracks,
                temperature,
                available: value.is_some(),
            });
        }
        data
    }
}

fn scalar(counter: PDH_HCOUNTER) -> Option<f64> {
    const PDH_FMT_NOCAP100: u32 = 0x8000;
    let mut reading = PDH_FMT_COUNTERVALUE::default();
    if counter.is_null()
        || unsafe {
            PdhGetFormattedCounterValue(
                counter,
                PDH_FMT_DOUBLE | PDH_FMT_NOCAP100,
                null_mut(),
                &mut reading,
            )
        } != 0
        || reading.CStatus > 1
    {
        return None;
    }
    let value = unsafe { reading.Anonymous.doubleValue };
    (value.is_finite() && value > 0.0).then_some(value)
}

fn throughput(
    first: &'static str,
    second: &'static str,
    a: Option<f64>,
    b: Option<f64>,
) -> Vec<Track> {
    [(first, a), (second, b)]
        .into_iter()
        .map(|(title, value)| Track {
            title,
            value,
            ceiling: 0.0,
            memory: false,
        })
        .collect()
}

pub fn disk_rate(bytes_per_second: f64) -> String {
    let megabytes = bytes_per_second / 1_000_000.0;
    if megabytes == 0.0 {
        "0 МБ/с".into()
    } else if megabytes < 0.01 {
        let digits = format!("{megabytes:.6}");
        let compact = digits.trim_end_matches('0').trim_end_matches('.');
        format!("{} МБ/с", compact.replace('.', ","))
    } else {
        format!("{megabytes:.2} МБ/с").replace('.', ",")
    }
}

fn network_rate(bytes: f64) -> String {
    let bits = bytes * 8.0;
    match bits {
        value if value >= 1e9 => format!("{:.1} Гбит/с", value / 1e9),
        value if value >= 1e6 => format!("{:.1} Мбит/с", value / 1e6),
        value => format!("{:.1} кбит/с", value / 1e3),
    }
}

fn by_luid(values: Vec<(String, f64)>) -> BTreeMap<u64, f64> {
    let mut result = BTreeMap::new();
    for (name, value) in values {
        if let Some(luid) = hardware::luid(&name) {
            *result.entry(luid).or_insert(0.0) += value;
        }
    }
    result
}

pub fn memory() -> Memory {
    let mut info = PERFORMANCE_INFORMATION::default();
    if unsafe {
        GetPerformanceInfo(
            &mut info,
            std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32,
        )
    } == 0
    {
        return Memory::default();
    }
    let scale = |pages: usize| (pages as u64).saturating_mul(info.PageSize as u64);
    Memory {
        total: scale(info.PhysicalTotal),
        available: scale(info.PhysicalAvailable),
        committed: scale(info.CommitTotal),
        limit: scale(info.CommitLimit),
        cache: scale(info.SystemCache),
        paged: scale(info.KernelPaged),
        nonpaged: scale(info.KernelNonpaged),
    }
}

pub fn bytes(value: u64) -> String {
    match value {
        n if n >= 1 << 30 => format!("{:.1} ГиБ", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} МиБ", n as f64 / (1u64 << 20) as f64),
        n => format!("{:.1} КиБ", n as f64 / 1024.0),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn disk_rate_keeps_megabytes_for_small_and_large_samples() {
        assert_eq!(super::disk_rate(0.0), "0 МБ/с");
        assert_eq!(super::disk_rate(800.0), "0,0008 МБ/с");
        assert_eq!(super::disk_rate(42_000.0), "0,04 МБ/с");
        assert_eq!(super::disk_rate(17_500_000.0), "17,50 МБ/с");
    }
}
