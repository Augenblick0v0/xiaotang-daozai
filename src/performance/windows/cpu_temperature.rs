use ::windows::core::{w, PCWSTR};
use ::windows::Win32::{
    Foundation::CloseHandle,
    System::Memory::{MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ},
};

// Core Temp SDK 的 CoreTempSharedDataEx 前缀。
// https://www.alcpu.com/CoreTemp/developers.html
#[repr(C)]
struct CoreTempReading {
    _load: [u32; 256],
    tj_max: [u32; 128],
    cores_per_cpu: u32,
    cpu_count: u32,
    temperatures: [f32; 256],
    _speed_and_voltage: [f32; 4],
    _cpu_name: [u8; 100],
    fahrenheit: u8,
    delta_to_tj_max: u8,
}

impl CoreTempReading {
    fn highest_celsius(&self) -> Option<f32> {
        let cores = self.cores_per_cpu as usize;
        let cpus = self.cpu_count as usize;
        let total = cores.checked_mul(cpus)?;
        if total == 0 || cpus > self.tj_max.len() || self.fahrenheit > 1 || self.delta_to_tj_max > 1 {
            return None;
        }
        self.temperatures.get(..total)?.iter().enumerate().filter_map(|(i, &reported)| {
            let mut temperature = if self.delta_to_tj_max != 0 {
                let limit = self.tj_max[i / cores];
                if limit == 0 || reported < 0. { return None; }
                limit as f32 - reported
            } else {
                if reported == 0. { return None; }
                reported
            };
            if self.fahrenheit != 0 {
                temperature = (temperature - 32.) * 5. / 9.;
            }
            (-60. ..=150.).contains(&temperature).then_some(temperature)
        }).reduce(f32::max)
    }
}

// Prefer the current session, then Core Temp's optional global mapping.
const MAPPING_NAMES: [PCWSTR; 4] = [
    w!("Local\\CoreTempMappingObjectEx"),
    w!("Local\\CoreTempMappingObject"),
    w!("Global\\CoreTempMappingObjectEx"),
    w!("Global\\CoreTempMappingObject"),
];

pub(super) fn read() -> Option<f32> {
    read_first_temperature(&MAPPING_NAMES, read_mapping)
}

fn read_first_temperature(
    names: &[PCWSTR],
    read: impl FnMut(PCWSTR) -> Option<f32>,
) -> Option<f32> {
    names.iter().copied().find_map(read)
}

fn read_mapping(name: PCWSTR) -> Option<f32> {
    // 每次采样只持有当次映射，采样完即释放。
    unsafe {
        let mapping = OpenFileMappingW(FILE_MAP_READ.0, false, name).ok()?;
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, size_of::<CoreTempReading>());
        let _ = CloseHandle(mapping);
        if view.Value.is_null() {
            return None;
        }
        // 映射页以系统页大小对齐，结构体字段允许任意位模式。
        let reading = view.Value.cast::<CoreTempReading>().read_volatile();
        let _ = UnmapViewOfFile(view);
        reading.highest_celsius()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::windows::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, PAGE_READWRITE},
    };

    #[test]
    fn performance_cpu_temperature_prefers_session_then_global_and_stops_on_valid_data() {
        let names = MAPPING_NAMES.map(|name| unsafe { name.to_string().unwrap() });
        assert_eq!(
            names,
            [
                "Local\\CoreTempMappingObjectEx",
                "Local\\CoreTempMappingObject",
                "Global\\CoreTempMappingObjectEx",
                "Global\\CoreTempMappingObject",
            ]
        );
        for available in 0..=MAPPING_NAMES.len() {
            let mut calls = 0;
            let temperature = read_first_temperature(&MAPPING_NAMES, |name| {
                assert_eq!(unsafe { name.to_string().unwrap() }, names[calls]);
                let available_now = calls == available;
                calls += 1;
                available_now.then_some(58.)
            });
            assert_eq!(temperature, (available < MAPPING_NAMES.len()).then_some(58.));
            assert_eq!(calls, (available + 1).min(MAPPING_NAMES.len()));
        }
    }

    #[test]
    fn performance_cpu_temperature_reads_mapping_and_ignores_invalid_data() {
        assert_eq!(size_of::<CoreTempReading>(), 2688);
        assert_eq!(std::mem::offset_of!(CoreTempReading, temperatures), 1544);
        assert_eq!(std::mem::offset_of!(CoreTempReading, fahrenheit), 2684);
        let name = w!("Local\\Daozai.Performance.CpuTemperature.Test");
        unsafe {
            let mapping = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, 2688, name).unwrap();
            let view = MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, 2688);
            assert!(!view.Value.is_null());
            let buffer = view.Value.cast::<CoreTempReading>();
            let mut data: CoreTempReading = std::mem::zeroed();
            data.cores_per_cpu = 2;
            data.cpu_count = 2;
            data.temperatures[..5].copy_from_slice(&[42., 64., 58., f32::NAN, 99.]);
            buffer.write_volatile(data);
            assert_eq!(read_mapping(name), Some(64.));
            let mut data = buffer.read_volatile();
            data.fahrenheit = 1;
            data.delta_to_tj_max = 1;
            data.tj_max[..2].copy_from_slice(&[212, 221]);
            data.temperatures[..4].copy_from_slice(&[54., 72., 36., 54.]);
            buffer.write_volatile(data);
            assert_eq!(read_mapping(name), Some(85.));
            let mut data = buffer.read_volatile();
            data.cpu_count = 129;
            buffer.write_volatile(data);
            assert_eq!(read_mapping(name), None);
            UnmapViewOfFile(view).unwrap();
            CloseHandle(mapping).unwrap();
        }
        assert_eq!(read_mapping(name), None);
    }
}
