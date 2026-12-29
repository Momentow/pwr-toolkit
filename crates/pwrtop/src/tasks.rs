//! Splits CPU and GPU power over processes and over apps (cgroups). These are estimates.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use crate::soc::{CORES, Soc};

const CGROUP: &str = "/sys/fs/cgroup";
/// CPUs 0-3 and 12-15 are Zen 5, the rest Zen 5c.
const FAST: usize = 4;
/// Each process is searched for new GPU handles once in this many samples.
const FD_SCAN_EVERY: u64 = 10;
/// Below this GPU load, part of the GPU power is idle power and is not blamed on anyone.
const GPU_FLOOR: f64 = 0.02;
/// Averaging time in seconds for the firmware's momentary core power. In a 60 s test on a
/// Ryzen AI 9 HX 370, single values put the price ratio of the core types anywhere from 0.2 to 13;
/// this average kept it between 1.4 and 4.5, around the true 2.6.
const PRICE_SECONDS: f64 = 10.0;

#[derive(Clone, Default, Debug)]
pub struct Row {
    /// None for apps and for the unattributed remainder.
    pub pid: Option<u32>,
    pub name: String,
    pub cpu_percent: f64,
    pub cpu_w: f64,
    pub gpu_w: f64,
    /// Power that belongs to no visible process or app.
    pub remainder: bool,
}

impl Row {
    pub fn watts(&self) -> f64 {
        self.cpu_w + self.gpu_w
    }
}

struct Proc {
    start: u64,
    ticks: u64,
    name: String,
    app: String,
    gpu_fds: Vec<String>,
}

/// What one busy core of each type (Zen 5, Zen 5c) costs.
#[derive(Default)]
struct Prices {
    watts: [f64; 2],
    busy: [f64; 2],
}

impl Prices {
    /// `busy` is the number of busy cores per type. Returns watts per busy core; together they
    /// never exceed the power of all cores.
    fn update(&mut self, soc: &Soc, busy: [f64; 2], dt: f64) -> [f64; 2] {
        let (cores, weight) = if soc.exact_cores {
            (&soc.per_core, 1.0)
        } else {
            (&soc.core_snapshot, 1.0 - (-dt / PRICE_SECONDS).exp())
        };
        let watts = [cores[..FAST].iter().sum::<f64>(), cores[FAST..].iter().sum()];
        let busy = busy.map(|b| b.max(1e-6));
        for kind in 0..2 {
            self.watts[kind] += (watts[kind] - self.watts[kind]) * weight;
            self.busy[kind] += (busy[kind] - self.busy[kind]) * weight;
        }
        let price = [self.watts[0] / self.busy[0], self.watts[1] / self.busy[1]];
        // The mean gives the ratio of the prices, the live total their level.
        let expected = price[0] * busy[0] + price[1] * busy[1];
        if expected > 0.0 { price.map(|p| p * soc.cores / expected) } else { [0.0; 2] }
    }
}

pub struct Tasks {
    prices: Prices,
    procs: HashMap<u32, Proc>,
    groups: HashMap<String, u64>,
    gpu: HashMap<u64, u64>,
    hz: f64,
    round: u64,
}

struct Stat<'a> {
    name: &'a str,
    kernel: bool,
    ticks: u64,
    start: u64,
    cpu: usize,
}

fn parse_stat(text: &str) -> Option<Stat<'_>> {
    let (open, close) = (text.find('(')?, text.rfind(')')?);
    let f: Vec<&str> = text[close + 1..].split_ascii_whitespace().collect();
    let n = |i: usize| f.get(i)?.parse::<u64>().ok();
    Some(Stat {
        name: &text[open + 1..close],
        kernel: n(6)? & 0x0020_0000 != 0, // PF_KTHREAD
        ticks: n(11)? + n(12)?,
        start: n(19)?,
        cpu: n(36)? as usize,
    })
}

/// CPU time used by each cgroup itself, without its children. Time of children that vanished
/// since the last sample stays with the parent, so crash-looping services are not lost.
fn exclusive(prev: &HashMap<String, u64>, now: &HashMap<String, u64>) -> HashMap<String, u64> {
    let used = |path: &str, v: u64| match prev.get(path) {
        Some(&p) if v >= p => v - p,
        _ => v, // new or recreated: the counter started at zero
    };
    let mut own: HashMap<String, u64> = now.iter().map(|(p, &v)| (p.clone(), used(p, v))).collect();
    for (path, &v) in now {
        if let Some((parent, _)) = path.rsplit_once('/')
            && let Some(o) = own.get_mut(parent)
        {
            *o = o.saturating_sub(used(path, v));
        }
    }
    own
}

fn read_groups(dir: &Path, key: String, out: &mut HashMap<String, u64>) {
    if let Ok(text) = fs::read_to_string(dir.join("cpu.stat"))
        && let Some(v) = text.lines().next().and_then(|l| l.strip_prefix("usage_usec ")?.parse().ok())
    {
        out.insert(key.clone(), v);
    }
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            read_groups(&e.path(), format!("{key}/{}", e.file_name().to_string_lossy()), out);
        }
    }
}

/// `app-org.mozilla.firefox@c88….service` becomes `org.mozilla.firefox`.
fn app_name(path: &str) -> String {
    let last = path.rsplit('/').next().unwrap_or("");
    if last.is_empty() {
        return "kernel".into();
    }
    let Some((base, kind)) = last.rsplit_once('.').filter(|(_, k)| matches!(*k, "service" | "scope" | "slice")) else {
        return last.into();
    };
    if kind == "slice" {
        return format!("{last} (short-lived)");
    }
    let base = base.replace("\\x2d", "-");
    let base = base.strip_prefix("app-").unwrap_or(&base);
    let base = base.strip_prefix("flatpak-").unwrap_or(base);
    let base = base.split('@').next().unwrap_or(base);
    match base.rsplit_once('-') {
        Some((head, id)) if id.len() >= 8 && id.bytes().all(|b| b.is_ascii_hexdigit()) => head.into(),
        _ => base.into(),
    }
}

fn gpu_fds(pid: u32) -> Vec<String> {
    fs::read_dir(format!("/proc/{pid}/fd"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| fs::read_link(e.path()).is_ok_and(|l| l.starts_with("/dev/dri")))
        .map(|e| format!("/proc/{pid}/fdinfo/{}", e.file_name().to_string_lossy()))
        .collect()
}

/// (client id, busy nanoseconds) of an amdgpu handle.
fn parse_fdinfo(text: &str) -> Option<(u64, u64)> {
    let (mut id, mut ns, mut ours) = (None, 0, false);
    for (key, value) in text.lines().filter_map(|l| l.split_once(':')) {
        let first = value.split_ascii_whitespace().next().unwrap_or("");
        match key {
            "drm-driver" => ours = first == "amdgpu",
            "drm-client-id" => id = first.parse().ok(),
            "drm-engine-gfx" | "drm-engine-compute" => ns += first.parse::<u64>().unwrap_or(0),
            _ => {}
        }
    }
    id.filter(|_| ours).map(|id| (id, ns))
}

impl Tasks {
    pub fn new() -> Self {
        // SAFETY: sysconf has no preconditions.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
        Tasks {
            prices: Prices::default(),
            procs: HashMap::new(),
            groups: HashMap::new(),
            gpu: HashMap::new(),
            hz,
            round: 0,
        }
    }

    /// Returns (processes, apps). The first call only sets the baseline and returns nothing.
    pub fn sample(&mut self, soc: &Soc, dt: f64) -> (Vec<Row>, Vec<Row>) {
        let baseline = self.round == 0;
        self.round += 1;

        // CPU seconds per process, and per core type to price them.
        let mut used: Vec<(u32, f64, bool)> = Vec::new();
        let mut busy = [0.0f64; 2];
        let mut alive = HashSet::new();
        for e in fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
            let Ok(raw) = fs::read(format!("/proc/{pid}/stat")) else { continue };
            let text = String::from_utf8_lossy(&raw);
            let Some(st) = parse_stat(&text) else { continue };
            alive.insert(pid);
            let before = self.procs.get(&pid).filter(|p| p.start == st.start).map(|p| p.ticks);
            let fresh = before.is_none();
            let ticks = st.ticks.saturating_sub(before.unwrap_or(0));
            if fresh {
                let group = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default();
                let app = app_name(group.trim().trim_start_matches("0::").trim_end_matches('/'));
                self.procs
                    .insert(pid, Proc { start: st.start, ticks: 0, name: String::new(), app, gpu_fds: Vec::new() });
            }
            let p = self.procs.get_mut(&pid).expect("inserted above");
            p.ticks = st.ticks;
            if p.name != st.name {
                p.name = st.name.into();
            }
            if !st.kernel && (fresh || (pid as u64 + self.round).is_multiple_of(FD_SCAN_EVERY)) {
                p.gpu_fds = gpu_fds(pid);
            }
            if ticks > 0 {
                let seconds = ticks as f64 / self.hz;
                let slow = st.cpu % CORES >= FAST;
                busy[slow as usize] += seconds;
                used.push((pid, seconds, slow));
            }
        }
        self.procs.retain(|pid, _| alive.contains(pid));

        // GPU time per process. Handles shared by several processes count once.
        let mut gpu_now = HashMap::new();
        let mut gpu_used: Vec<(u32, f64)> = Vec::new();
        for (&pid, p) in &self.procs {
            for fd in &p.gpu_fds {
                let Some((id, ns)) = fs::read_to_string(fd).ok().and_then(|t| parse_fdinfo(&t)) else { continue };
                if gpu_now.insert(id, ns).is_none() {
                    let before = self.gpu.get(&id).copied().unwrap_or(ns);
                    let seconds = ns.saturating_sub(before) as f64 / 1e9;
                    if seconds > 0.0 {
                        gpu_used.push((pid, seconds));
                    }
                }
            }
        }
        self.gpu = gpu_now;

        let mut groups = HashMap::new();
        read_groups(Path::new(CGROUP), String::new(), &mut groups);
        let own = exclusive(&self.groups, &groups);
        self.groups = groups;
        if baseline {
            return (Vec::new(), Vec::new());
        }

        // Busy time is the larger of what processes report and what the cores report, so that time
        // of vanished processes and interrupts stays in the remainder.
        let busy = std::array::from_fn(|kind| {
            let range = if kind == 0 { 0..FAST } else { FAST..CORES };
            let cores: f64 = soc.core_busy[range].iter().map(|&b| b as f64 / 100.0).sum();
            cores.max(busy[kind] / dt)
        });
        let price = self.prices.update(soc, busy, dt);

        let gpu_total: f64 = gpu_used.iter().map(|g| g.1).sum::<f64>().max(GPU_FLOOR * dt);
        let mut by_pid: HashMap<u32, Row> = HashMap::new();
        let mut apps: HashMap<String, Row> = HashMap::new();
        for (pid, seconds, slow) in used {
            let r = by_pid.entry(pid).or_default();
            r.cpu_percent = seconds / dt * 100.0;
            r.cpu_w = seconds * price[slow as usize] / dt;
        }
        for (pid, seconds) in gpu_used {
            let watts = soc.gpu * seconds / gpu_total;
            by_pid.entry(pid).or_default().gpu_w += watts;
            apps.entry(self.procs[&pid].app.clone()).or_default().gpu_w += watts;
        }
        let mut procs: Vec<Row> = by_pid
            .into_iter()
            .map(|(pid, r)| Row { pid: Some(pid), name: self.procs[&pid].name.clone(), ..r })
            .collect();
        procs.push(remainder("(ended, interrupts, idle)", soc, &procs));

        let total: u64 = own.values().sum();
        let core_busy: f64 = soc.core_busy.iter().map(|&b| b as f64 / 100.0 * dt * 1e6).sum();
        for (path, usec) in own.into_iter().filter(|(_, u)| *u > 0) {
            let r = apps.entry(app_name(&path)).or_default();
            r.cpu_percent += usec as f64 / 1e4 / dt;
            r.cpu_w += soc.cores * usec as f64 / (total as f64).max(core_busy);
        }
        let mut apps: Vec<Row> = apps.into_iter().map(|(name, r)| Row { name, ..r }).collect();
        apps.push(remainder("(interrupts, idle)", soc, &apps));
        (procs, apps)
    }
}

fn remainder(name: &str, soc: &Soc, rows: &[Row]) -> Row {
    Row {
        name: name.into(),
        cpu_w: (soc.cores - rows.iter().map(|r| r.cpu_w).sum::<f64>()).max(0.0),
        gpu_w: (soc.gpu - rows.iter().map(|r| r.gpu_w).sum::<f64>()).max(0.0),
        remainder: true,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(v: &[(&str, u64)]) -> HashMap<String, u64> {
        v.iter().map(|(k, n)| (k.to_string(), *n)).collect()
    }

    fn soc(cores: f64, fast: f64, slow: f64) -> Soc {
        let mut s = Soc { cores, ..Default::default() };
        (s.core_snapshot[0], s.core_snapshot[FAST]) = (fast, slow);
        s
    }

    #[test]
    fn momentary_core_power_is_averaged() {
        let mut p = Prices::default();
        let mut price = [0.0; 2];
        // Each snapshot sees only one core type at work, although both are equally busy.
        for i in 0..100 {
            price = p.update(&if i % 2 == 0 { soc(1.0, 3.0, 0.0) } else { soc(1.0, 0.0, 1.0) }, [0.5, 0.5], 1.0);
            assert!((price[0] * 0.5 + price[1] * 0.5 - 1.0).abs() < 1e-9); // adds up to the live total
        }
        assert!((2.0..4.5).contains(&(price[0] / price[1])), "{price:?}");
        // A type that just became idle must not make its last tasks expensive.
        let after = p.update(&soc(1.0, 0.0, 1.0), [0.001, 1.0], 1.0);
        assert!(after[0] * 0.001 < 0.01, "{after:?}");
        assert_eq!(Prices::default().update(&soc(1.0, 0.0, 0.0), [0.5, 0.5], 1.0), [0.0; 2]);
    }

    #[test]
    fn exact_core_power_is_used_as_it_is() {
        let mut p = Prices::default();
        p.update(&soc(9.0, 9.0, 0.0), [1.0, 1.0], 1.0);
        let mut s = Soc { cores: 3.0, exact_cores: true, ..Default::default() };
        (s.per_core[0], s.per_core[FAST]) = (2.0, 1.0);
        let price = p.update(&s, [0.5, 0.25], 1.0);
        assert!((price[0] - 4.0).abs() < 1e-9 && (price[1] - 4.0).abs() < 1e-9);
    }

    #[test]
    fn vanished_and_recreated_groups_are_counted() {
        let prev = map(&[("", 1000), ("/sys", 500), ("/sys/loop", 90), ("/sys/gone", 40)]);
        // loop restarted (90 -> 30), gone used 25 more and disappeared, loop used 10 before dying.
        let now = map(&[("", 1100), ("/sys", 565), ("/sys/loop", 30)]);
        let own = exclusive(&prev, &now);
        assert_eq!(own["/sys/loop"], 30);
        assert_eq!(own["/sys"], 35);
        assert_eq!(own[""], 35);
        assert_eq!(own.values().sum::<u64>(), 100);
    }

    #[test]
    fn names() {
        assert_eq!(app_name(""), "kernel");
        assert_eq!(
            app_name("/a/app-org.mozilla.firefox@c880084c2162487085a6f58a03021397.service"),
            "org.mozilla.firefox"
        );
        assert_eq!(app_name("/a/app-flatpak-org.kde.kwi-1194803770.scope"), "org.kde.kwi");
        assert_eq!(app_name("/a/app-geoclue\\x2ddemo\\x2dagent@autostart.service"), "geoclue-demo-agent");
        assert_eq!(app_name("/system.slice"), "system.slice (short-lived)");
    }

    #[test]
    fn stat_with_odd_name() {
        let rest: Vec<String> = (0..40).map(|i| i.to_string()).collect();
        let text = format!("42 (a) b (c)) S {}", rest[1..].join(" "));
        let s = parse_stat(&text).unwrap();
        assert_eq!((s.name, s.ticks, s.start, s.cpu), ("a) b (c)", 23, 19, 36));
    }

    #[test]
    fn fdinfo_only_amdgpu() {
        let t = "drm-driver:\tamdgpu\ndrm-client-id:\t47\ndrm-engine-gfx:\t500 ns\ndrm-engine-compute:\t7 ns\n";
        assert_eq!(parse_fdinfo(t), Some((47, 507)));
        assert_eq!(parse_fdinfo(&t.replace("amdgpu", "amdxdna")), None);
    }
}
