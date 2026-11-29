use super::cpu_temperature::valid_watts;
use ::windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use std::{
    io::Read,
    os::windows::{ffi::OsStringExt, process::CommandExt},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

pub(super) struct NvidiaPower {
    address: [u32; 3],
    executable: PathBuf,
    in_flight: Option<(Instant, Child)>,
    retry_at: Option<Instant>,
    recent: Option<(Instant, f32)>,
}

impl NvidiaPower {
    pub(super) fn new(address: [u32; 3]) -> Option<Self> {
        if !valid_pci_address(address) { return None; }
        // Use only the Windows system directory, not CWD, PATH, or environment overrides.
        let mut buf = [0u16; 512];
        let length = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
        if length == 0 || length >= buf.len() { return None; }
        let executable = PathBuf::from(std::ffi::OsString::from_wide(&buf[..length])).join("nvidia-smi.exe");
        if !executable.is_file() { return None; }
        Some(Self { address, executable, in_flight: None, retry_at: None, recent: None })
    }

    pub(super) fn poll(&mut self, now: Instant, wanted: bool) -> Option<f32> {
        if !wanted {
            self.cancel();
            self.recent = None;
            return None;
        }
        if let Some((started, child)) = &mut self.in_flight {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if status.success() {
                        let mut data = String::new();
                        if let Some(stdout) = child.stdout.take() {
                            if stdout.take(512).read_to_string(&mut data).is_ok() && data.len() < 512 {
                                self.recent = parse_power(&data, self.address).map(|w| (now, w));
                            } else {
                                self.recent = None;
                            }
                        }
                    } else {
                        self.recent = None;
                        self.retry_at = Some(now + Duration::from_secs(30));
                    }
                    self.in_flight = None;
                }
                Ok(None) if now.saturating_duration_since(*started) <= Duration::from_secs(2) => {}
                _ => {
                    self.cancel();
                    self.recent = None;
                    self.retry_at = Some(now + Duration::from_secs(30));
                }
            }
        }
        if self.in_flight.is_none() && self.retry_at.is_none_or(|at| now >= at) {
            let [bus, device, function] = self.address;
            // Windows' adapter address has no PCI segment. Never query all cards:
            // this intentionally supports only segment zero here.
            let pci = format!("00000000:{bus:02X}:{device:02X}.{function}");
            let child = Command::new(&self.executable)
                .args(["-i", &pci, "--query-gpu=pci.bus_id,power.draw", "--format=csv,noheader,nounits"])
                .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null())
                .creation_flags(0x08000000).spawn();
            let delay = if child.is_ok() { 3 } else { 30 };
            self.in_flight = child.ok().map(|child| (now, child));
            self.retry_at = Some(now + Duration::from_secs(delay));
        }
        self.recent.filter(|(at, _)| now.saturating_duration_since(*at) <= Duration::from_secs(4))
            .map(|(_, watts)| watts)
    }

    fn cancel(&mut self) {
        if let Some((_, mut child)) = self.in_flight.take() {
            let _ = child.kill();
            // On Windows the process handle can be closed without a blocking wait.
        }
    }
}

impl Drop for NvidiaPower {
    fn drop(&mut self) { self.cancel(); }
}

fn valid_pci_address([bus, device, function]: [u32; 3]) -> bool {
    bus <= 0xff && device <= 0x1f && function <= 7 && [bus, device, function] != [0, 0, 0]
}

fn parse_power(csv: &str, address: [u32; 3]) -> Option<f32> {
    let mut rows = csv.lines().filter(|s| !s.trim().is_empty());
    let (pci, power) = rows.next()?.split_once(',')?;
    if rows.next().is_some() { return None; }
    let (domain, tail) = pci.trim().split_once(':')?;
    let (bus, tail) = tail.split_once(':')?;
    let (device, function) = tail.split_once('.')?;
    let hex = |s| u32::from_str_radix(s, 16).ok();
    if hex(domain)? != 0 || [hex(bus)?, hex(device)?, hex(function)?] != address { return None; }
    valid_watts(power.trim().parse().ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nvidia_power_requires_a_matching_single_pci_row_and_valid_watts() {
        let card = [1, 0, 0];
        assert_eq!(parse_power("00000000:01:00.0, 37.50\n", card), Some(37.5));
        assert_eq!(parse_power("00000001:01:00.0, 37.50\n", card), None);
        assert_eq!(parse_power("00000000:02:00.0, 37.50\n", card), None);
        assert_eq!(parse_power("00000000:01:00.0, [N/A]\n", card), None);
        assert_eq!(parse_power("0000:01:00.0, 15\n0000:02:00.0, 20\n", card), None);
        assert_eq!(parse_power("0000:01:00.0, NaN\n", card), None);
        assert!(!valid_pci_address([0, 0, 0]));
    }
}
