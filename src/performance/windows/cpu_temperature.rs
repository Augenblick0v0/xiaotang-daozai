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

#[repr(C)]
struct CoreTempPowerReading {
    // The original 2688-byte prefix ends with the two extended flags in its padding.
    _prefix: [u32; 671],
    _fahrenheit: u8,
    _delta_to_tj_max: u8,
    _tdp_supported: u8,
    power_supported: u8,
    version: u32,
    _tdp: [u32; 128],
    watts: [f32; 128],
}

fn valid_package_watts(version: u32, supported: u8, cpus: u32, watts: &[f32]) -> Option<f32> {
    if version < 2 || supported != 1 || cpus == 0 { return None; }
    watts.get(..cpus as usize)?.iter().try_fold(0., |sum, &w| {
        valid_watts(w).map(|w| sum + w)
    })
}

pub(super) fn valid_watts(w: f32) -> Option<f32> {
    (w > 0. && w <= 2000.).then_some(w)
}

pub(super) fn read_power() -> Option<f32> {
    [MAPPING_NAMES[0], MAPPING_NAMES[2]].into_iter().find_map(read_power_mapping)
}

fn read_power_mapping(name: PCWSTR) -> Option<f32> {
    unsafe {
        let mapping = OpenFileMappingW(FILE_MAP_READ.0, false, name).ok()?;
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, size_of::<CoreTempPowerReading>());
        let _ = CloseHandle(mapping);
        if view.Value.is_null() { return None; }
        let data = view.Value.cast::<CoreTempPowerReading>();
        let cpus = std::ptr::addr_of!((*view.Value.cast::<CoreTempReading>()).cpu_count).read_volatile();
        let version = std::ptr::addr_of!((*data).version).read_volatile();
        let supported = std::ptr::addr_of!((*data).power_supported).read_volatile();
        let watts = std::ptr::addr_of!((*data).watts).read_volatile();
        let _ = UnmapViewOfFile(view);
        valid_package_watts(version, supported, cpus, &watts)
    }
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
    fn performance_cpu_power_validates_sdk_fields_and_socket_readings() {
        assert_eq!(std::mem::offset_of!(CoreTempPowerReading, power_supported), 2687);
        assert_eq!(std::mem::offset_of!(CoreTempPowerReading, version), 2688);
        assert_eq!(std::mem::offset_of!(CoreTempPowerReading, watts), 3204);
        assert_eq!(valid_package_watts(2, 1, 2, &[22.5, 61.0]), Some(83.5));
        assert_eq!(valid_package_watts(1, 1, 1, &[22.5]), None);
        assert_eq!(valid_package_watts(2, 0, 1, &[22.5]), None);
        assert_eq!(valid_package_watts(2, 1, 2, &[22.5, f32::NAN]), None);
        assert_eq!(valid_package_watts(2, 1, 3, &[22.5]), None);
    }

    #[test]
    fn performance_cpu_power_reads_an_extended_mapping_only_when_flagged() {
        let name = w!("Local\\Daozai.Performance.CpuPower.Test");
        let bytes = size_of::<CoreTempPowerReading>();
        unsafe {
            let mapping = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, bytes as u32, name).unwrap();
            let view = MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, bytes);
            assert!(!view.Value.is_null());
            let data = view.Value.cast::<CoreTempPowerReading>();
            std::ptr::addr_of_mut!((*view.Value.cast::<CoreTempReading>()).cpu_count).write_volatile(1);
            std::ptr::addr_of_mut!((*data).version).write_volatile(2);
            std::ptr::addr_of_mut!((*data).watts[0]).write_volatile(31.75);
            assert_eq!(read_power_mapping(name), None);
            std::ptr::addr_of_mut!((*data).power_supported).write_volatile(1);
            assert_eq!(read_power_mapping(name), Some(31.75));
            UnmapViewOfFile(view).unwrap();
            CloseHandle(mapping).unwrap();
        }
        assert_eq!(read_power_mapping(name), None);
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
