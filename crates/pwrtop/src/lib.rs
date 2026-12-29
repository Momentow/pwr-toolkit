//! The live power viewer behind `pwrtop` and `pwr top`.
//!
//! This library exists for those two programs. Its API may change in any release.

mod battery;
mod devices;
mod soc;
mod tasks;
mod theme;
mod ui;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

const HELP: &str = "\
where does this laptop's power go?

  (no option)   live view
  --once        measure for 12 seconds, print one text report
  --version     print the version

Run it with sudo for exact CPU counters. Without sudo, CPU numbers are estimates,
and GPU use of some processes, such as the compositor, is not visible.

Keys: q quit   g processes/apps   \u{2190} \u{2192} sort   \u{2191} \u{2193} PgUp PgDn scroll   + - interval
Colors: the theme set in btop; change it in ~/.config/pwrtop/pwrtop.conf";

/// Everything measured in one interval.
pub struct Sample {
    pub dt: f64,
    pub soc: soc::Soc,
    pub battery: battery::Battery,
    /// Watts outside the SoC. None when not running on battery.
    pub rest: Option<f64>,
    pub settled: bool,
    pub procs: Vec<tasks::Row>,
    pub apps: Vec<tasks::Row>,
    pub devices: Vec<devices::Device>,
}

impl Sample {
    /// Live whole-laptop power, or SoC power alone when on the charger.
    pub fn total(&self) -> f64 {
        self.soc.package + self.rest.unwrap_or(0.0)
    }
}

pub struct Sampler {
    soc: soc::SocReader,
    gauge: battery::Gauge,
    tasks: tasks::Tasks,
    devices: devices::Devices,
    at: Instant,
}

impl Sampler {
    fn new() -> Result<Self, String> {
        soc::check_chip()?;
        let gpu = (0..8)
            .map(|i| PathBuf::from(format!("/sys/class/drm/card{i}/device")))
            .find(|p| p.join("gpu_metrics").exists())
            .ok_or("no amdgpu device with gpu_metrics found")?;
        let mut s = Sampler {
            soc: soc::SocReader::new(&gpu),
            gauge: battery::Gauge::new(),
            tasks: tasks::Tasks::new(),
            devices: devices::Devices::new(&gpu),
            at: Instant::now(),
        };
        // Baselines for all counters.
        let soc = s.soc.read()?;
        s.tasks.sample(&soc, 1.0);
        s.devices.sample(&soc, 1.0);
        Ok(s)
    }

    pub fn sample(&mut self) -> Result<Sample, String> {
        let now = Instant::now();
        let dt = (now - self.at).as_secs_f64().max(1e-3);
        self.at = now;
        let soc = self.soc.read()?;
        self.gauge.update(soc.package, dt);
        let (procs, apps) = self.tasks.sample(&soc, dt);
        let devices = self.devices.sample(&soc, dt);
        Ok(Sample {
            dt,
            battery: self.gauge.battery.clone(),
            rest: self.gauge.rest(),
            settled: self.gauge.settled(),
            soc,
            procs,
            apps,
            devices,
        })
    }
}

fn print_once(mut sampler: Sampler) -> Result<(), String> {
    // 1 s steps so that the battery refresh is caught; per-task numbers are averaged.
    const STEPS: usize = 12;
    let mut apps = std::collections::HashMap::<String, (f64, f64)>::new();
    let (mut soc, mut last) = ([0.0; 5], None);
    for _ in 0..STEPS {
        std::thread::sleep(Duration::from_secs(1));
        let s = sampler.sample()?;
        for (sum, v) in soc.iter_mut().zip([s.soc.package, s.soc.cores, s.soc.gpu, s.soc.npu, s.soc.other]) {
            *sum += v / STEPS as f64;
        }
        for r in &s.apps {
            let a = apps.entry(r.name.clone()).or_default();
            a.0 += r.cpu_w / STEPS as f64;
            a.1 += r.gpu_w / STEPS as f64;
        }
        last = Some(s);
    }
    let s = last.expect("at least one step");
    match s.rest {
        Some(rest) => {
            println!("Whole laptop    {:6.2} W   (battery gauge {:.2} W)", soc[0] + rest, s.battery.watts);
            println!("  Outside SoC   {rest:6.2} W   screen, SSD, Wi-Fi, lights, losses");
            if !s.settled {
                println!(
                    "  Provisional: whole laptop and outside SoC need about 20 s to settle; the live view shows when they have."
                );
            }
        }
        None => println!("Whole laptop    unknown: battery is \"{}\"", s.battery.status),
    }
    println!(
        "  SoC           {:6.2} W   ({})",
        soc[0],
        match (s.soc.exact_package, s.soc.exact_cores) {
            (true, true) => "exact counters",
            (true, false) => "exact package counter, core values estimated",
            _ => "firmware estimate",
        }
    );
    for (name, w) in ["CPU cores", "GPU", "NPU", "SoC other"].iter().zip(&soc[1..]) {
        println!("    {name:<11} {w:6.2} W");
    }
    println!("\n{:<44}{:>8}{:>8}", "App (estimate)", "CPU W", "GPU W");
    let mut apps: Vec<_> = apps.into_iter().collect();
    apps.sort_by(|a, b| (b.1.0 + b.1.1).total_cmp(&(a.1.0 + a.1.1)));
    for (name, (cpu, gpu)) in apps.iter().take(15) {
        println!("{name:<44}{cpu:>8.3}{gpu:>8.3}");
    }
    println!("\n{:<18}{:<44}Power", "Device", "State");
    for d in &s.devices {
        println!("{:<18}{:<44}{}", d.name, d.state, d.watts);
    }
    Ok(())
}

/// The whole command line of the viewer. `name` is the command the user typed.
pub fn cli(name: &str, args: &[String]) -> ExitCode {
    // End quietly when the output is piped into a program that stops reading, such as head.
    // SAFETY: restores the default action before any other thread exists.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        [] => Sampler::new().and_then(|sampler| ui::run(sampler, theme::load()?)),
        ["--once"] => Sampler::new().and_then(print_once),
        ["-h" | "--help" | "help"] => {
            println!("{name} - {HELP}");
            Ok(())
        }
        ["-V" | "--version"] => {
            println!("pwrtop {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => Err(format!("unknown arguments: {}\n\n{name} - {HELP}", args.join(" "))),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{name}: {e}");
            ExitCode::FAILURE
        }
    }
}
