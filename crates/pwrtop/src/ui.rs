//! The live view. Look and colors follow btop.

use std::collections::VecDeque;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};

use crate::devices::Level;
use crate::tasks::Row;
use crate::theme::{self, Gradient, Theme};
use crate::{Sample, Sampler};

static THEME: OnceLock<Theme> = OnceLock::new();

/// Set once, before the first frame.
fn theme() -> &'static Theme {
    THEME.get_or_init(|| theme::BUILT_IN)
}

const HISTORY: usize = 1000;
const INTERVALS: [u64; 6] = [500, 1000, 2000, 3000, 5000, 10000];

fn shade(g: &Gradient, at: f64) -> Color {
    let at = at.clamp(0.0, 1.0) * 2.0;
    let (a, b, t) = if at < 1.0 { (g[0], g[1], at) } else { (g[1], g[2], at - 1.0) };
    let (r, g, b) = theme::mix(a, b, t);
    Color::Rgb(r, g, b)
}

/// Filled braille graph, newest value at the right, two values per cell.
fn graph(buf: &mut Buffer, area: Rect, data: &VecDeque<f64>, max: f64, g: &Gradient) {
    const LEFT: [u32; 5] = [0, 0x40, 0x44, 0x46, 0x47];
    const RIGHT: [u32; 5] = [0, 0x80, 0xa0, 0xb0, 0xb8];
    let (w, h) = (area.width as usize, area.height as usize);
    let dots = |back: usize| {
        let v = data.len().checked_sub(back + 1).and_then(|i| data.get(i));
        v.map_or(0, |v| ((v / max * (h * 4) as f64).round() as usize).clamp(1, h * 4))
    };
    for x in 0..w {
        let (r, l) = (dots(2 * (w - 1 - x)), dots(2 * (w - 1 - x) + 1));
        for y in 0..h {
            let below = (h - 1 - y) * 4;
            let level = |d: usize| d.saturating_sub(below).min(4);
            let bits = LEFT[level(l)] | RIGHT[level(r)];
            if bits != 0 {
                let cell = &mut buf[(area.x + x as u16, area.y + y as u16)];
                cell.set_char(char::from_u32(0x2800 + bits).unwrap_or(' '));
                cell.set_fg(shade(g, (h - y) as f64 / h as f64));
            }
        }
    }
}

fn meter(width: usize, share: f64, g: &Gradient) -> Vec<Span<'static>> {
    let filled = (share.clamp(0.0, 1.0) * width as f64).round() as usize;
    (0..width)
        .map(|i| Span::styled("■", if i < filled { shade(g, (i + 1) as f64 / width as f64) } else { theme().off }))
        .collect()
}

fn tag(parts: Vec<Span<'static>>) -> Line<'static> {
    let mut v = vec![Span::styled("┐", theme().border)];
    v.extend(parts);
    v.push(Span::styled("┌", theme().border));
    Line::from(v)
}

fn title(s: impl Into<String>) -> Line<'static> {
    tag(vec![Span::styled(s.into(), theme().title).bold()])
}

fn key(k: &'static str, rest: &'static str) -> Line<'static> {
    tag(vec![Span::styled(k, theme().key).bold(), Span::styled(rest, theme().fg)])
}

fn boxed() -> Block<'static> {
    Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(theme().border))
}

fn fit(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        return format!("{s:<width$}");
    }
    let cut: String = s.chars().take(width.saturating_sub(1)).collect();
    cut + "…"
}

fn hours(h: f64) -> String {
    let minutes = (h * 60.0) as u64;
    format!("{}:{:02}", minutes / 60, minutes % 60)
}

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Total,
    Cpu,
    Gpu,
}

const SORTS: [Sort; 3] = [Sort::Total, Sort::Cpu, Sort::Gpu];

struct Part {
    name: &'static str,
    history: VecDeque<f64>,
}

struct App {
    last: Option<Sample>,
    total: VecDeque<f64>,
    parts: [Part; 5],
    on_battery: Option<bool>,
    used_wh: f64,
    measured_s: f64,
    apps_view: bool,
    sort: usize,
    scroll: usize,
    interval: usize,
}

fn push(h: &mut VecDeque<f64>, v: f64) {
    if h.len() == HISTORY {
        h.pop_front();
    }
    h.push_back(v);
}

impl App {
    fn new() -> Self {
        let part = |name| Part { name, history: VecDeque::new() };
        App {
            last: None,
            total: VecDeque::new(),
            parts: [part("CPU cores"), part("GPU"), part("NPU"), part("SoC other"), part("Outside SoC")],
            on_battery: None,
            used_wh: 0.0,
            measured_s: 0.0,
            apps_view: false,
            sort: 0,
            scroll: 0,
            interval: 1,
        }
    }

    fn add(&mut self, s: Sample) {
        // Laptop power and SoC-only power must not share one graph.
        if self.on_battery.replace(s.rest.is_some()) != Some(s.rest.is_some()) {
            self.total.clear();
            (self.used_wh, self.measured_s) = (0.0, 0.0);
        }
        push(&mut self.total, s.total());
        self.used_wh += s.total() * s.dt / 3600.0;
        self.measured_s += s.dt;
        let values = [s.soc.cores, s.soc.gpu, s.soc.npu, s.soc.other, s.rest.unwrap_or(0.0)];
        for (p, v) in self.parts.iter_mut().zip(values) {
            push(&mut p.history, v);
        }
        self.last = Some(s);
    }

    /// Returns false to quit.
    fn key(&mut self, code: KeyCode, ctrl: bool) -> bool {
        match code {
            KeyCode::Char('q') | KeyCode::Esc => return false,
            KeyCode::Char('c') if ctrl => return false,
            KeyCode::Char('g') => (self.apps_view, self.scroll) = (!self.apps_view, 0),
            KeyCode::Right => self.sort = (self.sort + 1) % SORTS.len(),
            KeyCode::Left => self.sort = (self.sort + SORTS.len() - 1) % SORTS.len(),
            KeyCode::Down => self.scroll += 1,
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageDown => self.scroll += 10,
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(10),
            KeyCode::Home => self.scroll = 0,
            KeyCode::Char('+' | '=') => self.interval = (self.interval + 1).min(INTERVALS.len() - 1),
            KeyCode::Char('-') => self.interval = self.interval.saturating_sub(1),
            _ => {}
        }
        true
    }

    fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        f.render_widget(Block::new().style(Style::new().fg(theme().fg).bg(theme().bg.unwrap_or(Color::Reset))), area);
        if area.width < 80 || area.height < 24 {
            f.render_widget(
                Paragraph::new("this view needs a terminal of at least 80x24").alignment(Alignment::Center),
                area,
            );
            return;
        }
        let Some(s) = self.last.take() else {
            f.render_widget(Paragraph::new("measuring…").alignment(Alignment::Center), area);
            return;
        };
        let top_height = (area.height * 2 / 5).clamp(10, 18);
        let [top, bottom] = Layout::vertical([Constraint::Length(top_height), Constraint::Fill(1)]).areas(area);
        let [left, right] = Layout::horizontal([Constraint::Percentage(46), Constraint::Fill(1)]).areas(bottom);
        let [split, devices] = Layout::vertical([Constraint::Length(7), Constraint::Fill(1)]).areas(left);
        self.draw_total(f, top, &s);
        self.draw_split(f, split, &s);
        draw_devices(f, devices, &s);
        self.draw_tasks(f, right, &s);
        self.last = Some(s);
    }

    fn draw_total(&self, f: &mut Frame, area: Rect, s: &Sample) {
        let b = &s.battery;
        let name = match s.rest {
            Some(_) => "power: whole laptop",
            None if s.battery.discharging() => "power: SoC only, waiting for the battery gauge",
            None => "power: SoC only, not on battery",
        };
        let charge = b.energy_wh / b.full_wh.max(1e-9);
        let [full, middle, empty] = theme().heat;
        let mut info = vec![
            Span::styled("BAT ", theme().title).bold(),
            Span::styled(format!("{:.0}% ", charge * 100.0), theme().fg),
        ];
        info.extend(meter(10, charge, &[empty, middle, full]));
        if s.rest.is_some() {
            // The long mean is steadier than the current value.
            let mean = self.used_wh * 3600.0 / self.measured_s.max(1e-9);
            info.push(Span::styled(format!(" {} left", hours(b.energy_wh / mean.max(0.1))), theme().fg));
        } else {
            info.push(Span::styled(format!(" {}", b.status), theme().fg));
        }
        let block = boxed()
            .title_top(title(name))
            .title_top(tag(info).right_aligned())
            .title_bottom(key("q", "uit"))
            .title_bottom(tag(vec![
                Span::styled("- ", theme().key).bold(),
                Span::styled(format!("{} ms", INTERVALS[self.interval]), theme().fg),
                Span::styled(" +", theme().key).bold(),
            ]));
        let block = if s.soc.exact_package && s.soc.exact_cores {
            block
        } else {
            block.title_bottom(title("firmware estimates: run with sudo for exact CPU counters").right_aligned())
        };
        let inner = block.inner(area);
        f.render_widget(block, area);

        let [plot, cores] = Layout::horizontal([Constraint::Fill(1), Constraint::Length(42)]).areas(inner);
        let visible = || self.total.iter().rev().take(plot.width as usize * 2);
        let peak = visible().copied().fold(0.0, f64::max);
        let max = (peak * 1.1 / 5.0).ceil().max(1.0) * 5.0;
        graph(f.buffer_mut(), plot, &self.total, max, &theme().heat);

        let low = visible().copied().fold(f64::MAX, f64::min);
        let mean = self.used_wh * 3600.0 / self.measured_s.max(1e-9);
        let mut lines = vec![
            Line::from(vec![
                Span::styled(format!(" {:.2} W ", s.total()), theme().title).bold(),
                Span::styled("now", theme().dim),
                Span::styled(format!("   {mean:.2} W "), theme().fg),
                Span::styled("mean ", theme().dim),
            ]),
            Line::styled(format!(" {low:.1}-{peak:.1} W seen, {:.2} Wh used ", self.used_wh), theme().dim),
        ];
        if s.rest.is_some() {
            let note = if s.settled { "" } else { " (settling, 20 s)" };
            lines.push(Line::styled(format!(" battery gauge {:.2} W{note} ", b.watts), theme().dim));
        }
        let height = lines.len() as u16;
        f.render_widget(Paragraph::new(lines), Rect { height, width: plot.width.min(44), ..plot });
        let scale = format!("{max:.0} W");
        let width = scale.len() as u16;
        f.render_widget(Line::styled(scale, theme().dim), Rect::new(plot.right() - width, plot.y, width, 1));
        draw_cores(f, cores, s);
    }

    fn draw_split(&self, f: &mut Frame, area: Rect, s: &Sample) {
        let block = boxed().title_top(title("where it goes"));
        let inner = block.inner(area);
        f.render_widget(block, area);
        let total = s.total().max(1e-9);
        let bar = (inner.width as usize).saturating_sub(12 + 8 + 5 + 14).clamp(4, 30);
        for (i, p) in self.parts.iter().enumerate() {
            let row = Rect { y: inner.y + i as u16, height: 1, ..inner };
            let outside = i == 4;
            if outside && s.rest.is_none() {
                let why = if s.battery.discharging() {
                    "waiting for the battery gauge"
                } else {
                    "unknown while not on battery"
                };
                f.render_widget(Line::styled(format!("{:<12}{why}", p.name), theme().off), row);
                continue;
            }
            let v = p.history.back().copied().unwrap_or(0.0);
            let mut spans = vec![
                Span::styled(format!("{:<12}", p.name), theme().title),
                Span::styled(format!("{v:>5.2} W "), theme().fg),
            ];
            spans.extend(meter(bar, v / total, &theme().heat));
            spans.push(Span::styled(format!("{:>4.0}% ", v / total * 100.0), theme().fg));
            let used = 12 + 8 + bar as u16 + 6;
            f.render_widget(Line::from(spans), row);
            let peak = p.history.iter().rev().take(60).copied().fold(0.5, f64::max);
            let plot = Rect { x: inner.x + used, width: inner.width.saturating_sub(used), ..row };
            graph(f.buffer_mut(), plot, &p.history, peak, &theme().cool);
        }
    }

    fn draw_tasks(&mut self, f: &mut Frame, area: Rect, s: &Sample) {
        let (label, all) = if self.apps_view { ("apps", &s.apps) } else { ("processes", &s.procs) };
        let sort = SORTS[self.sort];
        let sort_name = ["total", "cpu", "gpu"][self.sort];
        let mut block = boxed()
            .title_top(title(label))
            .title_top(key("g", if self.apps_view { ": show processes" } else { ": show apps" }))
            .title_top(
                tag(vec![
                    Span::styled("← ", theme().key).bold(),
                    Span::styled(sort_name, theme().fg),
                    Span::styled(" →", theme().key).bold(),
                ])
                .right_aligned(),
            );
        let me = std::process::id();
        if let Some(own) = s.procs.iter().find(|r| r.pid == Some(me)) {
            block = block.title_bottom(title(format!("own use: {:.0} mW", own.watts() * 1000.0)).right_aligned());
        }
        let inner = block.inner(area);

        let value = |r: &Row| match sort {
            Sort::Total => r.watts(),
            Sort::Cpu => r.cpu_w,
            Sort::Gpu => r.gpu_w,
        };
        let mut rows: Vec<&Row> = all.iter().filter(|r| r.watts() >= 0.0005).collect();
        rows.sort_by(|a, b| value(b).total_cmp(&value(a)).then_with(|| a.name.cmp(&b.name)));
        let height = inner.height.saturating_sub(1) as usize;
        self.scroll = self.scroll.min(rows.len().saturating_sub(height));
        let shown = (self.scroll + height).min(rows.len());
        block = block.title_bottom(title(format!("{shown}/{}", rows.len())));
        f.render_widget(block, area);

        // A narrow terminal shows only the total, so that names stay readable.
        let wide = inner.width >= 56;
        let bar = if inner.width >= 66 { 10 } else { 5 };
        let pid_width = if self.apps_view { 0 } else { 8 };
        let name = (inner.width as usize).saturating_sub(pid_width + if wide { 7 + 8 + 8 } else { 0 } + 9 + bar + 1);
        let mut head = String::new();
        if !self.apps_view {
            head += &format!("{:>7} ", "Pid");
        }
        head += &format!("{:<name$}", "Name");
        if wide {
            head += &format!("{:>7}{:>8}{:>8}", "Cpu%", "CPU W", "GPU W");
        }
        head += &format!("{:>9}", "Total W");
        let mut lines = vec![Line::styled(head, theme().title).bold()];
        let top = rows.iter().map(|r| r.watts()).fold(0.1, f64::max);
        for r in rows.iter().skip(self.scroll).take(height) {
            let share = r.watts() / top;
            let color = if r.remainder { theme().dim } else { theme().fg };
            let mut spans = Vec::new();
            if !self.apps_view {
                let pid = r.pid.map(|p| p.to_string()).unwrap_or_default();
                spans.push(Span::styled(format!("{pid:>7} "), theme().dim));
            }
            let cpu = if r.remainder { String::new() } else { format!("{:.1}", r.cpu_percent) };
            spans.push(Span::styled(fit(&r.name, name), color));
            if wide {
                spans.push(Span::styled(format!("{cpu:>7}{:>8.3}{:>8.3}", r.cpu_w, r.gpu_w), color));
            }
            spans.push(Span::styled(format!("{:>9.3} ", r.watts()), shade(&theme().heat, share)).bold());
            spans.extend(meter(bar, share, &theme().heat));
            lines.push(Line::from(spans));
        }
        f.render_widget(Paragraph::new(lines), inner);
    }
}

fn draw_cores(f: &mut Frame, area: Rect, s: &Sample) {
    let block = boxed().title_top(title("cores")).title_top(title(format!("{:.0}°C", s.soc.temp)).right_aligned());
    let inner = block.inner(area);
    f.render_widget(block, area);
    let rows = (inner.height as usize).min(6);
    let top = s.soc.per_core.iter().copied().fold(0.25, f64::max);
    let mut lines: Vec<Line> = (0..rows)
        .map(|r| {
            let mut spans = Vec::new();
            for i in [r, r + 6] {
                let (w, busy) = (s.soc.per_core[i], s.soc.core_busy[i]);
                // Fast Zen 5 cores are 0-3, compact Zen 5c cores 4-11.
                spans.push(Span::styled(format!("C{i:<2}"), if i < 4 { theme().title } else { theme().dim }));
                spans.extend(meter(5, w / top, &theme().heat));
                spans.push(Span::styled(format!("{busy:>4}%"), theme().dim));
                spans.push(Span::styled(format!("{w:>5.2}W "), theme().fg));
            }
            Line::from(spans)
        })
        .collect();
    let soc = &s.soc;
    if inner.height as usize > rows {
        lines.push(Line::styled(
            format!("GPU {:>3}% {:>4} MHz   memory {} MHz", soc.gpu_busy, soc.gpu_mhz, soc.mem_mhz),
            theme().dim,
        ));
    }
    if inner.height as usize > rows + 1 {
        let fast = soc.core_mhz[..4].iter().max().copied().unwrap_or(0);
        let small = soc.core_mhz[4..].iter().max().copied().unwrap_or(0);
        lines.push(Line::styled(format!("C0-3 {fast} MHz, C4-11 {small} MHz"), theme().dim));
    }
    if inner.height as usize > rows + 2 {
        lines.push(Line::styled(format!("fabric {} MHz", soc.fabric_mhz), theme().dim));
    }
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_devices(f: &mut Frame, area: Rect, s: &Sample) {
    let block = boxed().title_top(title("devices"));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let narrow = inner.width < 55;
    let watts_width = if narrow { 8 } else { 14 };
    let state = (inner.width as usize).saturating_sub(18 + watts_width);
    let lines: Vec<Line> = s
        .devices
        .iter()
        .take(inner.height as usize)
        .map(|d| {
            let (dot, color) = match d.level {
                Level::Active => ("● ", shade(&theme().heat, 0.5)),
                Level::On => ("● ", theme().border),
                Level::Asleep => ("○ ", theme().off),
            };
            let watts = if d.watts.starts_with('≤') { theme().fg } else { theme().off };
            let text = if narrow && (d.watts == "no sensor" || d.watts == "in SoC other") { "-" } else { &d.watts };
            Line::from(vec![
                Span::styled(dot, color),
                Span::styled(
                    format!("{:<16}", d.name),
                    if d.level == Level::Asleep { theme().dim } else { theme().title },
                ),
                Span::styled(fit(&d.state, state), if d.level == Level::Asleep { theme().dim } else { theme().fg }),
                Span::styled(format!("{text:>watts_width$}"), watts),
            ])
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

pub fn run(sampler: Sampler, theme: Theme) -> Result<(), String> {
    THEME.get_or_init(|| theme);
    // SIGHUP keeps its default action (exit): without a terminal, event::poll would spin forever.
    // SAFETY: the handler only stores to an atomic, which is allowed in a signal handler.
    unsafe { libc::signal(libc::SIGTERM, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    let mut terminal = ratatui::try_init().map_err(|e| format!("cannot use this terminal: {e}"))?;
    let result = event_loop(&mut terminal, sampler);
    ratatui::restore();
    result
}

fn event_loop(terminal: &mut ratatui::DefaultTerminal, mut sampler: Sampler) -> Result<(), String> {
    let mut app = App::new();
    let mut next = Instant::now() + Duration::from_millis(500);
    while !STOP.load(Ordering::Relaxed) {
        terminal.draw(|f| app.draw(f)).map_err(|e| e.to_string())?;
        // Sleep until a key or the next sample.
        let ready = event::poll(next.saturating_duration_since(Instant::now())).map_err(|e| e.to_string())?;
        if ready
            && let Event::Key(k) = event::read().map_err(|e| e.to_string())?
            && k.kind == KeyEventKind::Press
            && !app.key(k.code, k.modifiers.contains(KeyModifiers::CONTROL))
        {
            break;
        }
        if Instant::now() >= next {
            app.add(sampler.sample()?);
            next = Instant::now() + Duration::from_millis(INTERVALS[app.interval]);
        }
    }
    Ok(())
}
