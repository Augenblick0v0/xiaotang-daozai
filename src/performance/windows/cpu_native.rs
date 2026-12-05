use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{fence, AtomicU32, Ordering};
use windows::core::{w, PCWSTR};
use windows::Win32::{
    Foundation::CloseHandle,
    System::{
        Memory::{MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ},
        SystemInformation::GetTickCount64,
    },
    UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_HIDE},
};

#[repr(C)]
struct Sample {
    sequence: u32,
    version: u32,
    tick: u64,
    celsius: f32,
    watts: f32,
}

impl Sample {
    fn values(&self, now: u64) -> (Option<f32>, Option<f32>) {
        if self.version != 1
            || self.tick == 0
            || now.checked_sub(self.tick).is_none_or(|age| age > 4_000)
        {
            return (None, None);
        }
        let temperature = (self.celsius > 0. && self.celsius <= 150.).then_some(self.celsius);
        (temperature, super::cpu_temperature::valid_watts(self.watts))
    }
}

pub(super) fn read() -> (Option<f32>, Option<f32>, bool) {
    if option_env!("DAOZAI_TEST_BUILD").is_none() {
        return (None, None, false);
    }
    let name: Vec<_> = format!(r"Local\Daozai.CpuSensor.{}", std::process::id())
        .encode_utf16()
        .chain([0])
        .collect();
    unsafe {
        let Ok(mapping) = OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())) else {
            return (None, None, false);
        };
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, size_of::<Sample>());
        let _ = CloseHandle(mapping);
        let sample = view.Value.cast::<Sample>();
        if sample.is_null() {
            return (None, None, false);
        }
        // 采集器先写奇数序号，再写数据，最后发布偶数序号。
        let sequence = &*sample.cast::<AtomicU32>();
        let before = sequence.load(Ordering::Acquire);
        let values = sample.read_volatile();
        fence(Ordering::AcqRel);
        let after = sequence.load(Ordering::Acquire);
        let _ = UnmapViewOfFile(view);
        if before == after && before == values.sequence && before & 1 == 0 {
            let now = GetTickCount64();
            let (temperature, watts) = values.values(now);
            let active = values.version == 1 && values.tick != 0
                && now.checked_sub(values.tick).is_some_and(|age| age <= 4_000);
            (temperature, watts, active)
        } else {
            (None, None, false)
        }
    }
}

pub(crate) fn start_cpu_probe() -> bool {
    if option_env!("DAOZAI_TEST_BUILD").is_none() {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let path = exe.with_file_name("cpu-temperature-probe").join("CpuTemperatureProbe.exe");
    if !path.is_file() {
        return false;
    }
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let args: Vec<_> = format!("--serve {}", std::process::id())
        .encode_utf16()
        .chain([0])
        .collect();
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(path.as_ptr()),
            PCWSTR(args.as_ptr()),
            PCWSTR::null(),
            SW_HIDE,
        )
    };
    result.0 as isize > 32
}

#[derive(Default)]
pub(super) struct GpuDemand(Option<windows::Win32::Foundation::HANDLE>);

impl GpuDemand {
    pub(super) fn set(&mut self, needed: bool) {
        use windows::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent};
        if option_env!("DAOZAI_TEST_BUILD").is_none() { return; }
        if needed && self.0.is_none() {
            let name: Vec<_> = format!(r"Local\Daozai.GpuDemand.{}", std::process::id())
                .encode_utf16().chain([0]).collect();
            self.0 = unsafe { CreateEventW(None, true, false, PCWSTR(name.as_ptr())).ok() };
        }
        if let Some(h) = self.0 {
            let _ = unsafe { if needed { SetEvent(h) } else { ResetEvent(h) } };
        }
    }
}
impl Drop for GpuDemand {
    fn drop(&mut self) {
        self.set(false);
        if let Some(h) = self.0.take() { let _ = unsafe { CloseHandle(h) }; }
    }
}

#[repr(C)]
struct GpuSample {
    sequence: u32,
    version: u32,
    tick: u64,
    amd_kind: u32,
    amd_watts: f32,
    amd_device: u32,
    intel_kind: u32,
    intel_watts: f32,
    intel_device: u32,
}

impl GpuSample {
    fn reading(&self, vendor: u32, device: u32, now: u64) -> Option<(f32, super::super::GpuPowerKind)> {
        use super::super::GpuPowerKind::*;
        if self.version != 1 || self.tick == 0 || now.checked_sub(self.tick)? > 5_000 { return None; }
        let (kind, watts, sampled_device) = match vendor {
            0x1002 => (self.amd_kind, self.amd_watts, self.amd_device),
            0x8086 => (self.intel_kind, self.intel_watts, self.intel_device),
            _ => return None,
        };
        if device == 0 || device != sampled_device { return None; }
        let kind = match kind { 1 => Board, 2 => Package, 3 => Core, _ => return None };
        Some((super::cpu_temperature::valid_watts(watts)?, kind))
    }
}

pub(super) fn read_gpu(vendor: u32, device: u32) -> Option<(f32, super::super::GpuPowerKind)> {
    option_env!("DAOZAI_TEST_BUILD")?;
    let name: Vec<_> = format!(r"Local\Daozai.GpuSensor.{}", std::process::id())
        .encode_utf16().chain([0]).collect();
    unsafe {
        let h = OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())).ok()?;
        let view = MapViewOfFile(h, FILE_MAP_READ, 0, 0, size_of::<GpuSample>());
        let _ = CloseHandle(h);
        let sample = view.Value.cast::<GpuSample>();
        if sample.is_null() { return None; }
        let sequence = &*sample.cast::<AtomicU32>();
        let before = sequence.load(Ordering::Acquire);
        let values = sample.read_volatile();
        fence(Ordering::AcqRel);
        let after = sequence.load(Ordering::Acquire);
        let _ = UnmapViewOfFile(view);
        if before != after || before != values.sequence || before & 1 != 0 { return None; }
        values.reading(vendor, device, GetTickCount64())
    }
}

#[cfg(test)]
mod tests {
    use super::{GpuSample, Sample};

    #[test]
    fn resident_gpu_power_requires_recent_matching_device_and_known_scope() {
        use crate::performance::GpuPowerKind::{Board, Package};
        let frame = GpuSample { sequence: 2, version: 1, tick: 100,
            amd_kind: 2, amd_watts: 17.5, amd_device: 0x7403,
            intel_kind: 1, intel_watts: 5.5, intel_device: 0x1234 };
        assert_eq!(frame.reading(0x1002, 0x7403, 200), Some((17.5, Package)));
        assert_eq!(frame.reading(0x8086, 0x1234, 200), Some((5.5, Board)));
        assert_eq!(frame.reading(0x8086, 0x7403, 200), None);
        assert_eq!(frame.reading(0x1002, 0x7403, 5101), None);
        assert_eq!(frame.reading(0x1002, 0x7403, 99), None);
    }

    #[test]
    fn cpu_native_samples_require_a_recent_supported_payload() {
        assert_eq!(size_of::<Sample>(), 24);
        let mut sample = Sample {
            sequence: 2,
            version: 1,
            tick: 10_000,
            celsius: 63.5,
            watts: 24.,
        };
        assert_eq!(sample.values(10_020), (Some(63.5), Some(24.)));
        assert_eq!(sample.values(14_001), (None, None));
        assert_eq!(sample.values(9_999), (None, None));
        sample.celsius = f32::NAN;
        assert_eq!(sample.values(10_020), (None, Some(24.)));
        sample.version = 2;
        assert_eq!(sample.values(10_020), (None, None));
    }
}
