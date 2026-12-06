//! The command palette's "Screenshot": Textual's `deliver_screenshot`, which renders the
//! screen through Rich's `Console.export_svg` and saves it to the user's downloads.
//!
//! The SVG follows `export_svg` with `SVG_EXPORT_THEME`: the same template, CSS classes
//! (numbered by first use), rectangles, text runs and number formatting. Two things
//! cannot be reproduced from the composited cells, and neither changes the image: Rich
//! hashes the `repr` of Textual's own segments (including their `meta`) into the
//! `terminal-<adler32>` id, and Textual's segments break where its widgets do, so the
//! same row can be split into more `<text>` runs.

use std::fmt::Write as _;
use std::path::PathBuf;

use ratatui::buffer::Buffer;
use ratatui::style::{Color as RColor, Modifier};

use super::App;

const CHAR_HEIGHT: f64 = 20.0;
const CHAR_WIDTH: f64 = CHAR_HEIGHT * 0.61;
const LINE_HEIGHT: f64 = CHAR_HEIGHT * 1.22;

/// `SVG_EXPORT_THEME`: foreground, background, then the 16 ANSI colours.
const FOREGROUND: (u8, u8, u8) = (197, 200, 198);
const BACKGROUND: (u8, u8, u8) = (41, 41, 41);
const ANSI: [(u8, u8, u8); 16] = [
    (75, 78, 85),
    (204, 85, 90),
    (152, 168, 75),
    (208, 179, 68),
    (96, 138, 177),
    (152, 114, 159),
    (104, 160, 179),
    (197, 200, 198),
    (154, 155, 153),
    (255, 38, 39),
    (0, 130, 61),
    (208, 132, 66),
    (25, 132, 233),
    (255, 44, 122),
    (57, 130, 128),
    (253, 253, 197),
];

const TEMPLATE: &str = include_str!("screenshot_template.svg");

/// Python's `format(value, "g")`: six significant digits, trailing zeros dropped.
fn format_g(value: f64) -> String {
    if value == 0.0 {
        return "0".to_string();
    }
    let scientific = format!("{value:.5e}");
    let (_, exponent) = scientific.split_once('e').unwrap_or(("", "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if !(-4..6).contains(&exponent) {
        let mantissa = scientific.split_once('e').unwrap().0.trim_end_matches('0').trim_end_matches('.');
        return format!("{mantissa}e{exponent:+03}");
    }
    let decimals = (5 - exponent).max(0) as usize;
    let fixed = format!("{value:.decimals$}");
    if fixed.contains('.') { fixed.trim_end_matches('0').trim_end_matches('.').to_string() } else { fixed }
}

/// Python's `repr(float)`.
fn format_repr(value: f64) -> String {
    format!("{value:?}")
}

/// `html.escape`, then spaces as `&#160;`.
fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            ' ' => out.push_str("&#160;"),
            other => out.push(other),
        }
    }
    out
}

fn truecolor(color: RColor) -> Option<(u8, u8, u8)> {
    match color {
        RColor::Reset => None,
        RColor::Indexed(index) if index < 16 => Some(ANSI[index as usize]),
        RColor::Indexed(index) if index < 232 => {
            let cube = [0, 95, 135, 175, 215, 255];
            let offset = usize::from(index - 16);
            Some((cube[offset / 36], cube[offset / 6 % 6], cube[offset % 6]))
        }
        RColor::Indexed(index) => {
            let shade = 8 + (index - 232) * 10;
            Some((shade, shade, shade))
        }
        RColor::Rgb(red, green, blue) => Some((red, green, blue)),
        RColor::Black => Some(ANSI[0]),
        RColor::Red => Some(ANSI[1]),
        RColor::Green => Some(ANSI[2]),
        RColor::Yellow => Some(ANSI[3]),
        RColor::Blue => Some(ANSI[4]),
        RColor::Magenta => Some(ANSI[5]),
        RColor::Cyan => Some(ANSI[6]),
        RColor::Gray => Some(ANSI[7]),
        RColor::DarkGray => Some(ANSI[8]),
        RColor::LightRed => Some(ANSI[9]),
        RColor::LightGreen => Some(ANSI[10]),
        RColor::LightYellow => Some(ANSI[11]),
        RColor::LightBlue => Some(ANSI[12]),
        RColor::LightMagenta => Some(ANSI[13]),
        RColor::LightCyan => Some(ANSI[14]),
        RColor::White => Some(ANSI[15]),
    }
}

fn hex((red, green, blue): (u8, u8, u8)) -> String {
    format!("#{red:02x}{green:02x}{blue:02x}")
}

/// `blend_rgb(color1, color2, cross_fade)`, truncating as Python's `int` does.
fn blend((r1, g1, b1): (u8, u8, u8), (r2, g2, b2): (u8, u8, u8), fade: f64) -> (u8, u8, u8) {
    let mix = |a: u8, b: u8| (f64::from(a) + (f64::from(b) - f64::from(a)) * fade) as i64 as u8;
    (mix(r1, r2), mix(g1, g2), mix(b1, b2))
}

/// One cell's style as `export_svg` sees it.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CellStyle {
    fg: RColor,
    bg: RColor,
    modifiers: Modifier,
}

impl CellStyle {
    fn plain() -> Self {
        Self { fg: RColor::Reset, bg: RColor::Reset, modifiers: Modifier::empty() }
    }

    /// `get_svg_style`.
    fn css(&self) -> String {
        let mut color = truecolor(self.fg).unwrap_or(FOREGROUND);
        let mut background = truecolor(self.bg).unwrap_or(BACKGROUND);
        if self.modifiers.contains(Modifier::REVERSED) {
            std::mem::swap(&mut color, &mut background);
        }
        if self.modifiers.contains(Modifier::DIM) {
            color = blend(color, background, 0.4);
        }
        let mut rules = vec![format!("fill: {}", hex(color))];
        if self.modifiers.contains(Modifier::BOLD) {
            rules.push("font-weight: bold".to_string());
        }
        if self.modifiers.contains(Modifier::ITALIC) {
            rules.push("font-style: italic;".to_string());
        }
        if self.modifiers.contains(Modifier::UNDERLINED) {
            rules.push("text-decoration: underline;".to_string());
        }
        rules.join(";")
    }

    /// The `<rect>` fill behind a run, when it has one.
    fn background(&self) -> Option<String> {
        if self.modifiers.contains(Modifier::REVERSED) {
            return Some(hex(truecolor(self.fg).unwrap_or(FOREGROUND)));
        }
        truecolor(self.bg).map(hex)
    }
}

/// `Console.export_svg(title=...)` for a composited buffer.
pub fn export_svg(buffer: &Buffer, title: &str) -> String {
    let width = usize::from(buffer.area.width);
    let height = usize::from(buffer.area.height);
    let mut classes: Vec<String> = Vec::new();
    let mut class_of = |css: String| -> usize {
        match classes.iter().position(|known| *known == css) {
            Some(index) => index + 1,
            None => {
                classes.push(css);
                classes.len()
            }
        }
    };
    let mut backgrounds = String::new();
    let mut matrix = String::new();
    let mut runs_text = String::new();
    for y in 0..height {
        // Runs of one style, as Textual's `simplify` would join them.
        let mut runs: Vec<(CellStyle, String, usize)> = Vec::new();
        let mut x = 0;
        while x < width {
            let cell = &buffer[(x as u16, y as u16)];
            let style = CellStyle { fg: cell.fg, bg: cell.bg, modifiers: cell.modifier };
            let symbol = cell.symbol().to_string();
            let cells = crate::ui::cells::cell_len(&symbol.chars().collect::<Vec<_>>()).max(1);
            match runs.last_mut() {
                Some((last, text, length)) if *last == style => {
                    text.push_str(&symbol);
                    *length += cells;
                }
                _ => runs.push((style, symbol, cells)),
            }
            x += cells;
        }
        if y + 1 < height {
            runs.push((CellStyle::plain(), "\n".to_string(), 1));
        }
        let mut column = 0usize;
        for (style, text, cells) in runs {
            let class = class_of(style.css());
            runs_text.push_str(&text);
            if let Some(fill) = style.background().filter(|_| text != "\n") {
                let _ = write!(
                    backgrounds,
                    r#"<rect fill="{fill}" x="{}" y="{}" width="{}" height="{}" shape-rendering="crispEdges"/>"#,
                    format_g(column as f64 * CHAR_WIDTH),
                    format_g(y as f64 * LINE_HEIGHT + 1.5),
                    format_g(CHAR_WIDTH * cells as f64),
                    format_g(LINE_HEIGHT + 0.25),
                );
            }
            if text.chars().any(|character| character != ' ') {
                let _ = write!(
                    matrix,
                    r#"<text class="{{id}}-r{class}" x="{}" y="{}" textLength="{}" clip-path="url(#{{id}}-line-{y})">{}</text>"#,
                    format_g(column as f64 * CHAR_WIDTH),
                    format_g(y as f64 * LINE_HEIGHT + CHAR_HEIGHT),
                    format_g(CHAR_WIDTH * text.chars().count() as f64),
                    escape_text(&text),
                );
            }
            column += cells;
        }
    }
    let last = height.saturating_sub(1);
    let unique_id = format!("terminal-{}", adler32(format!("{runs_text}{title}").as_bytes()));
    let lines = (0..last)
        .map(|line| {
            format!(
                "<clipPath id=\"{unique_id}-line-{line}\">\n    <rect x=\"0\" y=\"{}\" width=\"{}\" height=\"{}\"/>\n            </clipPath>",
                format_g(line as f64 * LINE_HEIGHT + 1.5),
                format_g(CHAR_WIDTH * width as f64),
                format_g(LINE_HEIGHT + 0.25),
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let styles = classes.iter().enumerate().map(|(index, css)| format!(".{unique_id}-r{} {{ {css} }}", index + 1)).collect::<Vec<_>>().join("\n");
    let terminal_width = (width as f64 * CHAR_WIDTH + 16.0).ceil() as i64;
    let terminal_height = (last + 1) as f64 * LINE_HEIGHT + 48.0;
    let mut chrome = format!(
        r#"<rect fill="{}" stroke="rgba(255,255,255,0.35)" stroke-width="1" x="1" y="1" width="{terminal_width}" height="{}" rx="8"/>"#,
        hex(BACKGROUND),
        format_g(terminal_height),
    );
    if !title.is_empty() {
        let _ = write!(
            chrome,
            r#"<text class="{unique_id}-title" fill="{}" text-anchor="middle" x="{}" y="27">{}</text>"#,
            hex(FOREGROUND),
            terminal_width / 2,
            escape_text(title),
        );
    }
    chrome.push_str("\n            <g transform=\"translate(26,22)\">\n            <circle cx=\"0\" cy=\"0\" r=\"7\" fill=\"#ff5f57\"/>\n            <circle cx=\"22\" cy=\"0\" r=\"7\" fill=\"#febc2e\"/>\n            <circle cx=\"44\" cy=\"0\" r=\"7\" fill=\"#28c840\"/>\n            </g>\n        ");
    TEMPLATE
        .replace("@@width@@", &(terminal_width + 2).to_string())
        .replace("@@height@@", &format_repr(terminal_height + 2.0))
        .replace("@@char_height@@", "20")
        .replace("@@line_height@@", &format_repr(LINE_HEIGHT))
        .replace("@@terminal_width@@", &format_repr(CHAR_WIDTH * width as f64 - 1.0))
        .replace("@@terminal_height@@", &format_repr((last + 1) as f64 * LINE_HEIGHT - 1.0))
        .replace("@@terminal_x@@", "9")
        .replace("@@terminal_y@@", "41")
        .replace("@@styles@@", &styles)
        .replace("@@chrome@@", &chrome)
        .replace("@@lines@@", &lines)
        .replace("@@backgrounds@@", &backgrounds)
        .replace("@@matrix@@", &matrix)
        .replace("@@unique_id@@", &unique_id)
        .replace("{id}", &unique_id)
}

/// `zlib.adler32`.
fn adler32(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for byte in bytes {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

/// `generate_datetime_filename(title, ".svg")`: the ISO timestamp with every reserved
/// character (space included) replaced by `_`.
pub fn screenshot_filename(title: &str, timestamp: &str) -> String {
    let mut stem = format!("{title} {timestamp}");
    for reserved in [' ', '<', '>', ':', '"', '/', '\\', '|', '?', '*', '.'] {
        stem = stem.replace(reserved, "_");
    }
    format!("{stem}.svg")
}

/// `datetime.now().isoformat()`: microseconds only when they are not zero.
fn now_isoformat() -> String {
    let now = chrono::Local::now().naive_local();
    let base = now.format("%Y-%m-%dT%H:%M:%S").to_string();
    let micros = now.and_utc().timestamp_subsec_micros();
    if micros == 0 { base } else { format!("{base}.{micros:06}") }
}

/// `platformdirs.user_downloads_path()`: the redirected known folder on Windows.
#[cfg(windows)]
fn downloads_dir() -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{System::Com::CoTaskMemFree, UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath}};
    let mut pointer = std::ptr::null_mut();
    // The shell allocates a NUL-terminated UTF-16 path; release it with its allocator.
    let result = unsafe { SHGetKnownFolderPath(&FOLDERID_Downloads, 0, std::ptr::null_mut(), &mut pointer) };
    if result >= 0 && !pointer.is_null() {
        let mut length = 0;
        unsafe {
            while *pointer.add(length) != 0 {
                length += 1;
            }
            let path = std::ffi::OsString::from_wide(std::slice::from_raw_parts(pointer, length));
            CoTaskMemFree(pointer.cast());
            return PathBuf::from(path);
        }
    }
    PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join("Downloads")
}

#[cfg(not(windows))]
fn downloads_dir() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    if let Some(path) = std::env::var_os("XDG_DOWNLOAD_DIR").filter(|path| !path.is_empty()) {
        let path = path.to_string_lossy();
        return path.strip_prefix("~/").map(|rest| home.join(rest)).unwrap_or_else(|| PathBuf::from(path.as_ref()));
    }
    home.join("Downloads")
}

impl App {
    /// `deliver_screenshot` and `_on_delivery_complete`/`_failed`: render the screen as
    /// it is (the palette has closed), save the SVG and say where it went.
    pub(super) fn deliver_screenshot(&mut self) {
        let area = ratatui::layout::Rect::new(0, 0, self.width, self.height);
        let mut buffer = Buffer::empty(area);
        super::render::draw(self, &mut buffer);
        let svg = export_svg(&buffer, "Chasm");
        let timestamp = self.screenshot_time.clone().unwrap_or_else(now_isoformat);
        let directory = self.screenshot_dir.clone().unwrap_or_else(downloads_dir);
        let path = directory.join(screenshot_filename("Chasm", &timestamp));
        // `open(save_path, "w", encoding="utf-8")`: text mode, platform newlines.
        let text = if cfg!(windows) { svg.replace('\n', "\r\n") } else { svg };
        match std::fs::write(&path, text) {
            Ok(()) => {
                let display = path.to_string_lossy();
                let display = if cfg!(windows) { display.replace('/', "\\") } else { display.into_owned() };
                let shown = crate::cheatcodes::util::str_repr(&display);
                self.notify(format!("Saved screenshot to [$text-success]{shown}"), "Screenshot", "information", 5);
            }
            Err(_) => self.notify("Failed to save screenshot".to_string(), "Screenshot", "error", 5),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_follow_rich_export_theme() {
        assert_eq!(truecolor(RColor::LightRed), Some(ANSI[9]));
        assert_eq!(truecolor(RColor::Indexed(16)), Some((0, 0, 0)));
        assert_eq!(truecolor(RColor::Indexed(196)), Some((255, 0, 0)));
        assert_eq!(truecolor(RColor::Indexed(255)), Some((238, 238, 238)));
        assert_eq!(truecolor(RColor::Reset), None);
    }

    #[test]
    fn template_fields_and_xml_are_expanded() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 4, 2));
        buffer[(0, 0)].set_symbol("&");
        let svg = export_svg(&buffer, "A < B");
        assert!(!svg.contains("@@"));
        assert!(!svg.contains("{id}"));
        assert!(svg.contains("&amp;"));
        assert!(svg.contains("A&#160;&lt;&#160;B"));
    }

    #[test]
    fn numbers_format_as_python() {
        assert_eq!(format_g(12.2 * 3.0), "36.6");
        assert_eq!(format_g(366.0), "366");
        assert_eq!(format_g(1_234_567.0), "1.23457e+06");
        assert_eq!(format_g(0.0000012), "1.2e-06");
        assert_eq!(format_g(24.4 * 3.0 + 1.5), "74.7");
        assert_eq!(format_g(LINE_HEIGHT + 0.25), "24.65");
        assert_eq!(format_repr(20.0 * LINE_HEIGHT - 1.0), "487.0");
        assert_eq!(adler32(b"abc"), 38600999);
        assert_eq!(screenshot_filename("Chasm", "2026-01-02T03:04:05.678901"), "Chasm_2026-01-02T03_04_05_678901.svg");
    }
}
