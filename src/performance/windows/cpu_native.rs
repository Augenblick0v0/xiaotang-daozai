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

pub(super) fn read() -> (Option<f32>, Option<f32>) {
    if option_env!("DAOZAI_TEST_BUILD").is_none() {
        return (None, None);
    }
    let name: Vec<_> = format!(r"Local\Daozai.CpuSensor.{}", std::process::id())
        .encode_utf16()
        .chain([0])
        .collect();
    unsafe {
        let Ok(mapping) = OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())) else {
            return (None, None);
        };
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, size_of::<Sample>());
        let _ = CloseHandle(mapping);
        let sample = view.Value.cast::<Sample>();
        if sample.is_null() {
            return (None, None);
        }
        // 采集器先写奇数序号，再写数据，最后发布偶数序号。
        let sequence = &*sample.cast::<AtomicU32>();
        let before = sequence.load(Ordering::Acquire);
        let values = sample.read_volatile();
        fence(Ordering::AcqRel);
        let after = sequence.load(Ordering::Acquire);
        let _ = UnmapViewOfFile(view);
        if before == after && before == values.sequence && before & 1 == 0 {
            values.values(GetTickCount64())
        } else {
            (None, None)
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

#[cfg(test)]
mod tests {
    use super::Sample;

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
