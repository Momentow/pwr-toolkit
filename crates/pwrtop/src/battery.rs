//! Whole-laptop power. The gauge refreshes about every 10 s and reports a mean over that window,
//! so the part outside the SoC is derived once per refresh and added to the live SoC power.

use std::fs;
use std::time::{Duration, Instant};

const UEVENT: &str = "/sys/class/power_supply/BAT0/uevent";

#[derive(Clone, Default, Debug)]
pub struct Battery {
    pub status: String,
    pub watts: f64,
    pub energy_wh: f64,
    pub full_wh: f64,
}

impl Battery {
    pub fn discharging(&self) -> bool {
        self.status == "Discharging"
    }
}

fn parse(text: &str) -> Battery {
    let mut b = Battery::default();
    for (key, value) in text.lines().filter_map(|l| l.strip_prefix("POWER_SUPPLY_")?.split_once('=')) {
        let micro = || value.parse::<f64>().unwrap_or(0.0) / 1e6;
        match key {
            "STATUS" => b.status = value.into(),
            "POWER_NOW" => b.watts = micro(),
            "ENERGY_NOW" => b.energy_wh = micro(),
            "ENERGY_FULL" => b.full_wh = micro(),
            _ => {}
        }
    }
    b
}

/// Splits gauge readings into SoC and rest. Pure, so it can be tested.
#[derive(Default)]
struct Split {
    joules: f64,
    seconds: f64,
    ticks: u32,
    rest: Option<f64>,
}

impl Split {
    fn add(&mut self, soc_watts: f64, dt: f64) {
        self.joules += soc_watts * dt;
        self.seconds += dt;
    }

    fn tick(&mut self, gauge_watts: f64) {
        if self.seconds > 0.0 {
            let rest = (gauge_watts - self.joules / self.seconds).max(0.0);
            // The first windows are incomplete, so their value is replaced, not averaged in.
            self.rest = Some(match self.rest {
                Some(old) if self.ticks > 2 => (old + rest) / 2.0,
                _ => rest,
            });
        }
        self.ticks += 1;
        (self.joules, self.seconds) = (0.0, 0.0);
    }
}

pub struct Gauge {
    pub battery: Battery,
    split: Split,
    tick_at: Instant,
    read_at: Option<Instant>,
    /// Reads since the last refresh was seen.
    polls: u32,
    /// The next refresh still covers time from before the charger was plugged in or out.
    mixed: bool,
}

impl Gauge {
    pub fn new() -> Self {
        Gauge {
            battery: Battery::default(),
            split: Split::default(),
            tick_at: Instant::now(),
            read_at: None,
            polls: 0,
            mixed: false,
        }
    }

    /// Watts outside the SoC, or None when not running on battery or not known yet.
    pub fn rest(&self) -> Option<f64> {
        self.split.rest.filter(|_| self.battery.discharging())
    }

    /// True once `rest` comes from a complete gauge window.
    pub fn settled(&self) -> bool {
        self.split.ticks > 2
    }

    pub fn update(&mut self, soc_watts: f64, dt: f64) {
        self.split.add(soc_watts, dt);
        let waited = self.tick_at.elapsed();
        // Reading costs an embedded-controller call: once the refresh time is known, skip reads
        // until the next one is near.
        let searching = self.split.ticks < 2;
        let due = self
            .read_at
            .is_none_or(|t| t.elapsed() > Duration::from_millis(900) && (searching || waited > Duration::from_secs(9)));
        if !due {
            return;
        }
        self.read_at = Some(Instant::now());
        self.polls += 1;
        let Ok(text) = fs::read_to_string(UEVENT) else { return };
        self.observe(parse(&text), waited);
    }

    fn observe(&mut self, new: Battery, waited: Duration) {
        let first = self.battery.status.is_empty();
        if !first && new.status != self.battery.status {
            // The charger was plugged in or out. The gauge still holds a value from before, such as
            // the charging power, and its next one is a mean that includes such time.
            *self = Gauge { battery: new, read_at: self.read_at, mixed: true, ..Gauge::new() };
            return;
        }
        let searching = self.split.ticks < 2;
        // An unchanged value can also be a real refresh, so do not wait for a change forever.
        if first || new.watts != self.battery.watts || waited > Duration::from_millis(11_500) {
            // Already changed at the first look: we are late, so look earlier next time.
            let late = !first && !searching && self.polls == 1;
            self.tick_at = Instant::now() - Duration::from_secs(late as u64);
            self.polls = 0;
            if self.mixed {
                self.mixed = false;
                self.split = Split::default();
            } else {
                self.split.tick(new.watts);
            }
        }
        self.battery = new;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rest_is_gauge_minus_mean_soc_over_the_window() {
        let mut s = Split::default();
        s.add(4.0, 1.0);
        s.tick(10.0);
        assert_eq!(s.rest, Some(6.0));
        s.add(2.0, 5.0);
        s.add(6.0, 5.0);
        s.tick(11.0);
        assert_eq!(s.rest, Some(7.0));
        s.add(20.0, 10.0);
        s.tick(11.0);
        assert_eq!(s.rest, Some(0.0)); // never negative
    }

    #[test]
    fn charging_power_is_not_taken_for_use_after_unplugging() {
        let at = |status: &str, watts| Battery { status: status.into(), watts, ..Default::default() };
        let second = Duration::from_secs(1);
        let mut g = Gauge::new();
        g.split.add(4.0, 1.0);
        g.observe(at("Charging", 38.2), second);
        assert_eq!(g.rest(), None);
        // Values recorded while unplugging: one refresh still shows the charging power.
        for watts in [38.2, 39.2, 39.2] {
            g.observe(at("Discharging", watts), second);
            assert_eq!(g.rest(), None, "{watts}");
            g.split.add(4.0, 1.0);
        }
        g.observe(at("Discharging", 9.2), second);
        assert!((g.rest().unwrap() - 5.2).abs() < 1e-9);
        g.observe(at("Charging", 9.5), second);
        assert_eq!(g.rest(), None);
    }

    #[test]
    fn parses_uevent() {
        let b = parse(
            "POWER_SUPPLY_STATUS=Discharging\nPOWER_SUPPLY_POWER_NOW=8501000\nPOWER_SUPPLY_ENERGY_FULL_DESIGN=1\n",
        );
        assert!(b.discharging() && b.watts == 8.501 && b.full_wh == 0.0);
    }
}
