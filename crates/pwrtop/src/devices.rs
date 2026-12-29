//! State of devices outside the SoC. Only a known SSD gets watts (an upper bound from its
//! own data sheet values); nothing else has a sensor, and the display says so.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::soc::Soc;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Level {
    Active,
    On,
    Asleep,
}

#[derive(Clone, Debug)]
pub struct Device {
    pub name: &'static str,
    pub state: String,
    pub level: Level,
    pub watts: String,
}

fn dev(name: &'static str, state: String, level: Level) -> Device {
    let watts = if level == Level::Asleep { "asleep" } else { "no sensor" }.into();
    Device { name, state, level, watts }
}

fn text(p: impl AsRef<Path>) -> Option<String> {
    Some(fs::read_to_string(p).ok()?.trim().to_string())
}

fn number(p: impl AsRef<Path>) -> Option<f64> {
    text(p)?.parse().ok()
}

fn dirs(p: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect();
    v.sort();
    v
}

fn runtime_active(p: &Path) -> bool {
    text(p.join("power/runtime_status")).is_none_or(|s| s != "suspended")
}

pub fn rate(bytes: f64) -> String {
    match bytes {
        b if b >= 1e9 => format!("{:.1} GB/s", b / 1e9),
        b if b >= 1e6 => format!("{:.1} MB/s", b / 1e6),
        b => format!("{:.0} kB/s", b / 1e3),
    }
}

pub struct Devices {
    debugfs: PathBuf,
    dpms: Option<PathBuf>,
    slow: Vec<Device>,
    slow_at: Option<Instant>,
    disk: Option<[u64; 3]>,
    disk_model: String,
    net: Option<[u64; 2]>,
}

/// Upper bound in watts, from `nvme id-ctrl`: 0.02 asleep, 0.22 idle, 4.6 maximum.
/// None for every other model, because the limits differ.
fn ssd_bound(model: &str, ios: bool, busy: f64) -> Option<f64> {
    (model == "WD_BLACK SN7100 2TB").then(|| if ios { 0.22 + busy.min(1.0) * (4.6 - 0.22) } else { 0.02 })
}

impl Devices {
    pub fn new(gpu: &Path) -> Self {
        let address = fs::canonicalize(gpu).ok().and_then(|p| Some(p.file_name()?.to_owned())).unwrap_or_default();
        let dpms = fs::read_dir(gpu.join("drm"))
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|card| fs::read_dir(card.path()).into_iter().flatten().flatten())
            .find(|c| c.file_name().to_string_lossy().contains("-eDP-"))
            .map(|c| c.path().join("dpms"));
        Devices {
            dpms,
            debugfs: Path::new("/sys/kernel/debug/dri").join(address),
            slow: Vec::new(),
            slow_at: None,
            disk: None,
            disk_model: text("/sys/block/nvme0n1/device/model").unwrap_or_default(),
            net: None,
        }
    }

    pub fn sample(&mut self, soc: &Soc, dt: f64) -> Vec<Device> {
        if self.slow_at.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
            self.slow = self.read_slow();
            self.slow_at = Some(Instant::now());
        }
        let mut out = self.slow.clone();
        let memory = format!(
            "{} MHz, {} read, {} write",
            soc.mem_mhz,
            rate(soc.dram_read as f64 * 1e6),
            rate(soc.dram_write as f64 * 1e6)
        );
        let at = out.len().min(2);
        out.insert(at, Device { watts: "in SoC other".into(), ..dev("Memory", memory, Level::On) });
        if let Some(d) = self.ssd(dt) {
            out.insert(at + 1, d);
        }
        if let Some(d) = self.wifi(dt) {
            out.insert(at + 2, d);
        }
        out
    }

    fn ssd(&mut self, dt: f64) -> Option<Device> {
        let all = fs::read_to_string("/proc/diskstats").ok()?;
        let f: Vec<&str> = all
            .lines()
            .map(|l| l.split_ascii_whitespace().collect::<Vec<_>>())
            .find(|f| f.get(2) == Some(&"nvme0n1"))?;
        let n = |i: usize| f.get(i)?.parse::<u64>().ok();
        let now = [n(5)?, n(9)?, n(12)?]; // sectors read, sectors written, busy ms
        let old = self.disk.replace(now)?;
        let d: [f64; 3] = std::array::from_fn(|i| now[i].saturating_sub(old[i]) as f64 / dt);
        let ios = d[0] + d[1] > 0.0;
        Some(Device {
            name: "SSD",
            state: format!("{} read, {} write", rate(d[0] * 512.0), rate(d[1] * 512.0)),
            level: if ios { Level::Active } else { Level::Asleep },
            watts: ssd_bound(&self.disk_model, ios, d[2] / 1000.0).map_or("no sensor".into(), |w| format!("≤{w:.2} W")),
        })
    }

    fn wifi(&mut self, dt: f64) -> Option<Device> {
        let dir = dirs("/sys/class/net").into_iter().find(|d| d.join("wireless").exists())?;
        if text(dir.join("operstate")).as_deref() != Some("up") {
            self.net = None;
            return Some(dev("Wi-Fi", "not connected".into(), Level::On));
        }
        let now = [number(dir.join("statistics/rx_bytes"))? as u64, number(dir.join("statistics/tx_bytes"))? as u64];
        let old = self.net.replace(now)?;
        let [rx, tx] = std::array::from_fn(|i| now[i].saturating_sub(old[i]) as f64 / dt);
        let level = if rx + tx > 10e3 { Level::Active } else { Level::On };
        Some(dev("Wi-Fi", format!("{} down, {} up", rate(rx), rate(tx)), level))
    }

    fn read_slow(&self) -> Vec<Device> {
        let mut v = Vec::new();
        if let Some(d) = dirs("/sys/class/backlight").first() {
            let share = number(d.join("brightness")).unwrap_or(0.0) / number(d.join("max_brightness")).unwrap_or(1.0);
            let off = self.dpms.as_ref().and_then(text).is_some_and(|s| s != "On");
            let mut state = if off { "off".into() } else { format!("{:.0}% brightness", share * 100.0) };
            if let Some(hz) = text(self.debugfs.join("state")).as_deref().and_then(refresh_rate).filter(|_| !off) {
                state += &format!(", {hz} Hz");
            }
            v.push(dev("Screen", state, if off { Level::Asleep } else { Level::Active }));
        }
        let kbd = Path::new("/sys/class/leds/asus::kbd_backlight");
        if let (Some(now), Some(max)) = (number(kbd.join("brightness")), number(kbd.join("max_brightness"))) {
            v.push(dev(
                "Keyboard light",
                format!("level {now} of {max}"),
                if now > 0.0 { Level::On } else { Level::Asleep },
            ));
        }

        let codecs = dirs("/sys/bus/hdaudio/devices");
        let playing = codecs.iter().any(|d| runtime_active(d));
        v.push(dev(
            "Audio",
            if playing { "awake" } else { "suspended" }.into(),
            if playing { Level::On } else { Level::Asleep },
        ));

        // Bluetooth is switched by rfkill; "soft" and "hard" are 1 when blocked.
        let blocked = dirs("/sys/class/rfkill")
            .iter()
            .filter(|d| text(d.join("type")).as_deref() == Some("bluetooth"))
            .any(|d| ["soft", "hard"].iter().any(|f| text(d.join(f)).as_deref() == Some("1")));
        v.push(dev(
            "Bluetooth",
            if blocked { "off" } else { "on" }.into(),
            if blocked { Level::Asleep } else { Level::On },
        ));

        for d in dirs("/sys/bus/usb/devices") {
            let Some(product) = text(d.join("product")).filter(|p| !p.contains("Host Controller")) else { continue };
            let name = if product.to_lowercase().contains("webcam") { "Webcam" } else { "USB device" };
            let awake = runtime_active(&d);
            let state = format!("{product}, {}", if awake { "awake" } else { "suspended" });
            v.push(dev(name, state, if awake { Level::On } else { Level::Asleep }));
        }
        for d in dirs("/sys/bus/pci/devices") {
            let name = match text(d.join("class")).as_deref() {
                Some("0x0c0340") => "USB4 controller",
                Some("0x080501") => "SD card reader",
                _ => continue,
            };
            let awake = runtime_active(&d);
            v.push(dev(
                name,
                if awake { "awake" } else { "suspended" }.into(),
                if awake { Level::On } else { Level::Asleep },
            ));
        }
        if let Some(d) = dirs("/sys/class/hwmon").into_iter().find(|d| text(d.join("name")).as_deref() == Some("asus"))
        {
            let rpm = number(d.join("fan1_input")).unwrap_or(0.0).max(number(d.join("fan2_input")).unwrap_or(0.0));
            v.push(dev("Fans", format!("{rpm} rpm"), if rpm > 0.0 { Level::Active } else { Level::Asleep }));
        }
        v
    }
}

/// Finds `mode: "2880x1800": 120 …` in the DRM debugfs state (root only).
fn refresh_rate(state: &str) -> Option<u32> {
    state
        .lines()
        .filter_map(|l| l.trim().strip_prefix("mode: \"")?.split_once("\": ")?.1.split(' ').next()?.parse().ok())
        .find(|&hz| hz > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_refresh_rate_of_active_output() {
        let s = "crtc[1]\n\tmode: \"\": 0 0 0\ncrtc[2]\n\tmode: \"2880x1800\": 120 709150 2880\n";
        assert_eq!(refresh_rate(s), Some(120));
    }

    #[test]
    fn ssd_bounds() {
        let known = "WD_BLACK SN7100 2TB";
        assert_eq!(ssd_bound(known, false, 0.0), Some(0.02));
        assert!((ssd_bound(known, true, 3.0).unwrap() - 4.6).abs() < 1e-9);
        assert_eq!(ssd_bound("Samsung SSD 990 PRO 2TB", true, 3.0), None);
        assert_eq!(ssd_bound("", false, 0.0), None);
    }
}
