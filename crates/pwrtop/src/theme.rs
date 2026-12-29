//! Colors of the live view: a btop theme, chosen in `pwrtop.conf`.
//!
//! btop's files are read where they are installed; none are copied into this project.

use std::ffi::{CStr, OsStr};
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use ratatui::style::Color;

type Rgb = (u8, u8, u8);
pub type Gradient = [Rgb; 3];

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    /// None keeps the background of the terminal.
    pub bg: Option<Color>,
    pub fg: Color,
    pub title: Color,
    pub key: Color,
    pub dim: Color,
    pub off: Color,
    pub border: Color,
    pub heat: Gradient,
    pub cool: Gradient,
}

/// Follows btop's "adapta" theme.
pub const BUILT_IN: Theme = Theme {
    bg: None,
    fg: Color::Rgb(0xcf, 0xd8, 0xdc),
    title: Color::Rgb(0xff, 0xff, 0xff),
    key: Color::Rgb(0xff, 0x50, 0x70),
    dim: Color::Rgb(0x80, 0x88, 0x8c),
    off: Color::Rgb(0x40, 0x40, 0x40),
    border: Color::Rgb(0x00, 0xbc, 0xd4),
    heat: [(0x00, 0xbc, 0xd4), (0xd4, 0xd4, 0x00), (0xff, 0x00, 0x40)],
    cool: [(0x00, 0xbc, 0xd4), (0x99, 0x11, 0x99), (0xff, 0x00, 0x40)],
};

const DEFAULT_CONFIG: &str = r#"# Configuration of pwrtop. The syntax is that of btop.conf.

# "btop"     the theme that btop is set to, or the built-in one if btop has no config
# "Default"  the built-in theme
# Otherwise the name of an installed btop theme, such as "nord", or the full path of a .theme file.
color_theme = "btop"
"#;

/// Reads the configured theme. Writes the default `pwrtop.conf` first if there is none.
pub fn load() -> Result<Theme, String> {
    as_invoking_user(|config| {
        // btop's own search order: the user's themes, then the installed ones.
        let dirs = [config.join("btop/themes"), "/usr/local/share/btop/themes".into(), "/usr/share/btop/themes".into()];
        load_from(config, &dirs)
    })?
}

fn load_from(config: &Path, dirs: &[PathBuf]) -> Result<Theme, String> {
    let path = config.join("pwrtop/pwrtop.conf");
    // The config is optional, so a home that cannot be written is not an error.
    let _ = create_default(&path);
    let own = fs::read_to_string(&path).unwrap_or_default();
    let btop = fs::read_to_string(config.join("btop/btop.conf")).unwrap_or_default();

    let chosen = setting(&own, "color_theme").unwrap_or("btop");
    let follow = chosen == "btop";
    let name = if follow { setting(&btop, "color_theme").unwrap_or("Default") } else { chosen };
    // "TTY" is a palette inside btop, not a file.
    if matches!(name, "Default" | "TTY") {
        return Ok(BUILT_IN);
    }
    let Some(text) = find(name, dirs).and_then(|p| fs::read_to_string(p).ok()) else {
        // btop too falls back when its theme is gone, but a theme named in pwrtop.conf must exist.
        return if follow { Ok(BUILT_IN) } else { Err(format!("{}: no btop theme \"{name}\" found", path.display())) };
    };
    let mut theme = parse(&text);
    if setting(&btop, "theme_background").is_some_and(|v| v.eq_ignore_ascii_case("false")) {
        theme.bg = None;
    }
    Ok(theme)
}

fn create_default(path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::File::create_new(path)?.write_all(DEFAULT_CONFIG.as_bytes())
}

/// The value of `key = value` or `key = "value"`.
fn setting<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"'))
    })
}

/// A theme by full path, file name or name. A full path that is gone is looked up by its file name.
fn find(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let given = Path::new(name);
    if given.is_absolute() && given.is_file() {
        return Some(given.into());
    }
    let mut file = given.file_name()?.to_os_string();
    if given.extension() != Some(OsStr::new("theme")) {
        file.push(".theme");
    }
    dirs.iter().map(|d| d.join(&file)).find(|p| p.is_file())
}

fn parse(text: &str) -> Theme {
    let value = |key: &str| {
        text.lines().find_map(|l| {
            let (k, v) = l.trim().strip_prefix("theme[")?.split_once("]=")?;
            // A comment may follow the closing quote.
            (k == key).then(|| v.strip_prefix('"').map_or(v.trim(), |v| v.split('"').next().unwrap_or(v)))
        })
    };
    let rgb = |key: &str| value(key).and_then(color);
    let paint = |key: &str, fallback: Color| rgb(key).map_or(fallback, |(r, g, b)| Color::Rgb(r, g, b));
    let gradient = |name: &str, fallback: Gradient| {
        let at = |end: &str| rgb(&format!("{name}_{end}"));
        let Some(start) = at("start") else { return fallback };
        let end = at("end").unwrap_or(start);
        [start, at("mid").filter(|_| end != start).unwrap_or_else(|| mix(start, end, 0.5)), end]
    };

    let bg = rgb("main_bg");
    // btop has no color for secondary text: take one between text and background.
    let dim = rgb("main_fg").map_or(BUILT_IN.dim, |fg| {
        let light_text = fg.0 as u32 + fg.1 as u32 + fg.2 as u32 > 3 * 128;
        let behind = bg.unwrap_or(if light_text { (0, 0, 0) } else { (255, 255, 255) });
        let (r, g, b) = mix(fg, behind, 0.35);
        Color::Rgb(r, g, b)
    });
    Theme {
        bg: bg.map(|(r, g, b)| Color::Rgb(r, g, b)),
        fg: paint("main_fg", BUILT_IN.fg),
        title: paint("title", BUILT_IN.title),
        key: paint("hi_fg", BUILT_IN.key),
        dim,
        off: paint("inactive_fg", BUILT_IN.off),
        border: paint("cpu_box", BUILT_IN.border),
        heat: gradient("cpu", BUILT_IN.heat),
        cool: gradient("download", BUILT_IN.cool),
    }
}

/// "#RRGGBB", "#BW" for gray, or "R G B" in decimal.
fn color(s: &str) -> Option<Rgb> {
    let Some(hex) = s.strip_prefix('#') else {
        let v: Vec<u8> = s.split_whitespace().map(|n| n.parse().ok()).collect::<Option<_>>()?;
        return <[u8; 3]>::try_from(v).ok().map(|[r, g, b]| (r, g, b));
    };
    let n = u32::from_str_radix(hex, 16).ok()?;
    let [_, r, g, b] = n.to_be_bytes();
    match hex.len() {
        2 => Some((b, b, b)),
        6 => Some((r, g, b)),
        _ => None,
    }
}

pub fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let mix = |x: u8, y: u8| (x as f64 + (y as f64 - x as f64) * t).round() as u8;
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

/// Calls `f` with the config folder of the person at the keyboard. Under sudo it also
/// runs with that person's rights, so that root never writes to, or reads for, their home.
fn as_invoking_user<T>(f: impl FnOnce(&Path) -> T) -> Result<T, String> {
    let id = |name| std::env::var(name).ok()?.parse::<u32>().ok().filter(|&id| id != 0);
    // SAFETY: geteuid has no preconditions.
    let root = unsafe { libc::geteuid() } == 0;
    let (true, Some(uid), Some(gid)) = (root, id("SUDO_UID"), id("SUDO_GID")) else {
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
        return Ok(f(&config.unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join(".config"))));
    };
    // SAFETY: the result is copied before any other call could overwrite it; no other thread runs.
    let home = unsafe {
        let user = libc::getpwuid(uid);
        if user.is_null() {
            return Err(format!("user {uid} is unknown"));
        }
        PathBuf::from(OsStr::from_bytes(CStr::from_ptr((*user).pw_dir).to_bytes()))
    };
    // SAFETY: these calls only change the effective ids of this process. The group goes first and
    // comes back last, because changing it needs root.
    unsafe {
        if libc::setegid(gid) != 0 || libc::seteuid(uid) != 0 {
            return Err(format!("cannot act as user {uid}: {}", std::io::Error::last_os_error()));
        }
        let result = f(&home.join(".config"));
        if libc::seteuid(0) != 0 || libc::setegid(0) != 0 {
            return Err(format!("cannot return to root: {}", std::io::Error::last_os_error()));
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_formats() {
        assert_eq!(color("#1a2B3c"), Some((0x1a, 0x2b, 0x3c)));
        assert_eq!(color("#40"), Some((0x40, 0x40, 0x40)));
        assert_eq!(color("1 20 255"), Some((1, 20, 255)));
        for bad in ["", "#", "#123", "#жж", "1 2", "1 2 256"] {
            assert_eq!(color(bad), None, "{bad}");
        }
    }

    #[test]
    fn theme_file() {
        let t = parse(
            "# theme[title]=\"#00\"\ntheme[main_bg]=\"\"\ntheme[main_fg]=\"#c8\" # note\n\
             theme[cpu_start]=\"#00\"\ntheme[cpu_mid]=\"\"\ntheme[cpu_end]=\"#64\"\ntheme[download_start]=\"#10\"\n",
        );
        assert_eq!(t.bg, None);
        assert_eq!(t.fg, Color::Rgb(200, 200, 200));
        assert_eq!(t.dim, Color::Rgb(130, 130, 130));
        assert_eq!(t.title, BUILT_IN.title);
        assert_eq!(t.heat, [(0, 0, 0), (50, 50, 50), (100, 100, 100)]);
        assert_eq!(t.cool, [(16, 16, 16); 3]);
    }

    #[test]
    fn config_is_created_then_respected() {
        let config = std::env::temp_dir().join(format!("pwrtop-theme-test-{}", std::process::id()));
        let themes = config.join("btop/themes");
        fs::create_dir_all(&themes).unwrap();
        fs::write(themes.join("mine.theme"), "theme[main_bg]=\"#10\"\ntheme[main_fg]=\"#20\"\n").unwrap();
        let load = || load_from(&config, std::slice::from_ref(&themes));
        let own = config.join("pwrtop/pwrtop.conf");

        assert_eq!(load(), Ok(BUILT_IN)); // no btop.conf
        assert_eq!(fs::read_to_string(&own).unwrap(), DEFAULT_CONFIG);

        fs::write(config.join("btop/btop.conf"), "color_theme = \"/gone/mine.theme\"\ntheme_background = true\n")
            .unwrap();
        assert_eq!(load().unwrap().bg, Some(Color::Rgb(16, 16, 16)));
        fs::write(config.join("btop/btop.conf"), "color_theme = \"mine\"\ntheme_background = false\n").unwrap();
        assert_eq!(load().unwrap().fg, Color::Rgb(32, 32, 32));
        assert_eq!(load().unwrap().bg, None);

        fs::write(&own, "color_theme = \"Default\"\n").unwrap();
        assert_eq!(load(), Ok(BUILT_IN));
        fs::write(&own, "color_theme = \"missing\"\n").unwrap();
        assert!(load().unwrap_err().contains("missing"));
        fs::remove_dir_all(&config).unwrap();
    }
}
