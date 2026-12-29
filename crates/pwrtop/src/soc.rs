//! Processor (SoC) power: `gpu_metrics` for everyone, exact RAPL counters for root.

use std::fs::{self, File};
use std::io::Read;
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const CORES: usize = 12;
/// Slot of each physical core in the 16-entry `gpu_metrics` arrays (Zen 5 first, then Zen 5c).
const SLOT: [usize; CORES] = [0, 2, 4, 6, 8, 9, 10, 11, 12, 13, 14, 15];

#[derive(Clone, Default, Debug)]
pub struct Soc {
    pub package: f64,
    pub cores: f64,
    pub gpu: f64,
    pub npu: f64,
    /// Memory controller, fabric, display engine, I/O: package minus everything above.
    pub other: f64,
    pub per_core: [f64; CORES],
    /// Firmware power of each core at one instant, unscaled. Only a mean over many samples is
    /// meaningful.
    pub core_snapshot: [f64; CORES],
    pub core_busy: [u16; CORES],
    pub core_mhz: [u16; CORES],
    pub temp: f64,
    pub gpu_busy: u16,
    pub gpu_mhz: u16,
    pub mem_mhz: u16,
    pub fabric_mhz: u16,
    pub dram_read: u16,
    pub dram_write: u16,
    pub exact_package: bool,
    pub exact_cores: bool,
}

/// Refuses processors whose core layout is not the one in `SLOT`: they can use the same
/// `gpu_metrics` version, so the numbers would be wrong without any sign of it.
pub fn check_chip() -> Result<(), String> {
    let read = |p: &str| fs::read_to_string(p).unwrap_or_default();
    known_chip(&read("/proc/cpuinfo"), &read("/sys/devices/system/cpu/present"))
}

fn known_chip(cpuinfo: &str, present: &str) -> Result<(), String> {
    let field = |name: &str| {
        cpuinfo.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim() == name).map_or("", |(_, v)| v.trim())
    };
    let id = (field("vendor_id"), field("cpu family"), field("model"));
    // "present" also counts CPUs that are switched off, so it tells the 12-core chips from smaller ones.
    if id == ("AuthenticAMD", "26", "36") && present.trim() == "0-23" {
        return Ok(());
    }
    let name = Some(field("model name")).filter(|n| !n.is_empty()).unwrap_or("unknown");
    Err(format!(
        "unsupported processor: {name}\n\
         This version knows only the 12-core AMD \"Strix Point\" chips, such as the Ryzen AI 9 HX 370.\n\
         On other processors its numbers would be wrong."
    ))
}

/// Decodes `struct gpu_metrics_v3_0`. Any other version is rejected.
fn decode(b: &[u8]) -> Option<Soc> {
    if b.len() < 264 || b[..4] != [0x08, 0x01, 3, 0] {
        return None;
    }
    // Unsupported fields are all ones.
    let h = |o: usize| match u16::from_le_bytes([b[o], b[o + 1]]) {
        u16::MAX => 0,
        v => v,
    };
    let watts = |o: usize| match u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) {
        u32::MAX => 0.0,
        v => v as f64 / 1000.0,
    };
    let per = |base: usize| SLOT.map(|s| h(base + 2 * s));
    let mut s = Soc {
        package: watts(0x70),
        npu: h(0x74) as f64 / 1000.0,
        gpu: watts(0x7c),
        cores: watts(0x84),
        per_core: per(0x88).map(|mw| mw as f64 / 1000.0),
        core_busy: per(0x3e),
        core_mhz: per(0xbe),
        temp: h(0x06) as f64 / 100.0,
        gpu_busy: h(0x2a),
        dram_read: h(0x5e),
        dram_write: h(0x60),
        gpu_mhz: h(0xae),
        fabric_mhz: h(0xb6),
        mem_mhz: h(0xba),
        ..Default::default()
    };
    s.core_snapshot = s.per_core;
    // The per-core values are not filtered like the total, so only their ratio is used.
    let sum: f64 = s.per_core.iter().sum();
    if sum > 0.0 {
        s.per_core = s.per_core.map(|w| w * s.cores / sum);
    }
    Some(s)
}

struct Rapl {
    file: PathBuf,
    range: u64,
    last: u64,
}

struct CoreCounters {
    files: Vec<File>,
    joules: f64,
    last: Vec<u64>,
}

pub struct SocReader {
    metrics: PathBuf,
    rapl: Option<Rapl>,
    counters: Option<CoreCounters>,
    at: Instant,
}

fn number(path: impl AsRef<Path>) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn open_rapl() -> Option<Rapl> {
    let dir = Path::new("/sys/class/powercap/intel-rapl:0");
    let file = dir.join("energy_uj");
    Some(Rapl { range: number(dir.join("max_energy_range_uj"))?, last: number(&file)?, file })
}

/// One energy counter per physical core. The powercap "core" file covers core 0 only.
fn open_core_counters() -> Option<CoreCounters> {
    let dir = Path::new("/sys/bus/event_source/devices/power_core");
    let kind = number(dir.join("type"))?;
    let event = fs::read_to_string(dir.join("events/energy-core")).ok()?;
    let config = u64::from_str_radix(event.trim().strip_prefix("event=0x")?, 16).ok()?;
    let joules = fs::read_to_string(dir.join("events/energy-core.scale")).ok()?.trim().parse().ok()?;
    const FD_CLOEXEC: u64 = 8; // PERF_FLAG_FD_CLOEXEC
    let mut files = Vec::new();
    for cpu in 0..CORES {
        // struct perf_event_attr, first published size (64 bytes): type, size, config, zeros.
        let attr: [u64; 8] = [kind | 64 << 32, config, 0, 0, 0, 0, 0, 0];
        // SAFETY: attr is a valid 64-byte perf_event_attr that outlives the call.
        let fd =
            unsafe { libc::syscall(libc::SYS_perf_event_open, attr.as_ptr(), -1i64, cpu as i64, -1i64, FD_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        // SAFETY: fd was just returned by the kernel and has no other owner.
        files.push(unsafe { File::from_raw_fd(fd as i32) });
    }
    let last = files.iter_mut().map(read_counter).collect::<Option<_>>()?;
    Some(CoreCounters { files, joules, last })
}

fn read_counter(f: &mut File) -> Option<u64> {
    let mut b = [0; 8];
    f.read_exact(&mut b).ok()?;
    Some(u64::from_ne_bytes(b))
}

impl SocReader {
    pub fn new(gpu: &Path) -> Self {
        SocReader {
            metrics: gpu.join("gpu_metrics"),
            rapl: open_rapl(),
            counters: open_core_counters(),
            at: Instant::now(),
        }
    }

    pub fn read(&mut self) -> Result<Soc, String> {
        let raw = fs::read(&self.metrics).map_err(|e| format!("{}: {e}", self.metrics.display()))?;
        let mut s = decode(&raw).ok_or("unsupported gpu_metrics version (expected 3.0)")?;
        let now = Instant::now();
        let dt = (now - self.at).as_secs_f64().max(1e-3);
        self.at = now;

        if let Some(r) = &mut self.rapl
            && let Some(v) = number(&r.file)
        {
            let used = if v >= r.last { v - r.last } else { v + r.range - r.last };
            r.last = v;
            s.package = used as f64 / 1e6 / dt;
            s.exact_package = true;
        }
        if let Some(c) = &mut self.counters {
            for (i, f) in c.files.iter_mut().enumerate() {
                if let Some(v) = read_counter(f) {
                    s.per_core[i] = v.wrapping_sub(c.last[i]) as f64 * c.joules / dt;
                    c.last[i] = v;
                }
            }
            s.cores = s.per_core.iter().sum();
            s.exact_cores = true;
        }
        s.other = (s.package - s.cores - s.gpu - s.npu).max(0.0);
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_the_known_core_layout() {
        let info = |vendor, model, name| {
            format!(
                "processor\t: 0\nvendor_id\t: {vendor}\ncpu family\t: 26\nmodel\t\t: {model}\nmodel name\t: {name}\n"
            )
        };
        let known = info("AuthenticAMD", 36, "Ryzen AI 9 HX 370");
        assert!(known_chip(&known, "0-23\n").is_ok());
        assert!(known_chip(&known, "0-19\n").is_err()); // same family and model, 10 cores
        assert!(known_chip(&info("AuthenticAMD", 112, "Other chip"), "0-23\n").unwrap_err().contains("Other chip"));
        assert!(known_chip("", "").unwrap_err().contains("unknown"));
    }

    #[test]
    fn decodes_v3_and_scales_cores_to_total() {
        let mut b = vec![0u8; 264];
        b[..4].copy_from_slice(&[0x08, 0x01, 3, 0]);
        b[0x70..0x74].copy_from_slice(&5000u32.to_le_bytes());
        b[0x84..0x88].copy_from_slice(&1500u32.to_le_bytes());
        b[0x88 + 4..0x88 + 6].copy_from_slice(&2000u16.to_le_bytes()); // slot 2 = core 1
        b[0x88 + 16..0x88 + 18].copy_from_slice(&1000u16.to_le_bytes()); // slot 8 = core 4
        b[0x74..0x76].copy_from_slice(&[0xff, 0xff]); // unsupported
        let s = decode(&b).unwrap();
        assert_eq!((s.package, s.npu), (5.0, 0.0));
        assert!((s.per_core[1] - 1.0).abs() < 1e-9 && (s.per_core[4] - 0.5).abs() < 1e-9);
        b[2] = 2;
        assert!(decode(&b).is_none());
    }
}
