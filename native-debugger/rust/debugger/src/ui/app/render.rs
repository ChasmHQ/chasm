//! The compositor: paints [`App`] state into a Ratatui buffer.
//!
//! This is the Rust side of Textual's `Compositor` for the widgets `ChasmApp` composes.
//! It reproduces the resolved boxes, the `round`/`tall`/top-rule borders, the border
//! titles and subtitles, the 1-cell vertical scrollbars, the Input's placeholder and
//! block cursor, and the selection overlay. Everything is written cell by cell, so a
//! `TestBackend` buffer is the same value the Python recording captured.
//!
//! Painting order is DOM order, as the compositor does it: screen background, status,
//! the seven panes, the log, then the prompt. Panes with a zero box (the hidden
//! low-level row) draw nothing. Overlaps below the layout's minimum height are resolved
//! by that order, which is why the log covers the low-level row at 60x16.

use ratatui::buffer::Buffer;
use ratatui::style::{Color as RColor, Modifier, Style as RStyle};

use crate::ui::app::{
    pane_metrics, pane_spec, App, PaneGeometry, PaneState, PANE_ORDER,
};
use crate::ui::layout::{PaneId, Rect, Span, TextContent};
use crate::ui::panes;
use crate::ui::theme::{Color, Style};

/// The Input placeholder (`Input(placeholder=...)` in `ChasmApp.compose`).
pub const PLACEHOLDER: &str = "(chasm) type a gdb command, or `help`";

use std::cell::Cell;

thread_local! {
    /// The theme the current `draw` paints with; set at the top of `draw`.
    static THEME: Cell<crate::ui::theme::ThemeColors> = const { Cell::new(crate::ui::theme::ANSI_DARK) };
}

pub(super) fn theme() -> crate::ui::theme::ThemeColors {
    THEME.with(Cell::get)
}

type RgbTheme = crate::ui::theme_table::RgbTheme;

/// A widget's base style: its `background`, and its `color` for content cells. The
/// ANSI themes leave both to the terminal, so the base is empty there.
pub(super) fn base(bg: fn(&RgbTheme) -> Color, fg: Option<fn(&RgbTheme) -> Color>) -> Style {
    match theme().rgb {
        None => Style::new(),
        Some(rgb) => Style {
            bg: Some(bg(rgb)),
            fg: fg.map(|fg| fg(rgb)),
            ..Style::new()
        },
    }
}

/// The pane background (`$surface`) and, for content, the text colour.
pub(super) fn surface(content: bool) -> Style {
    let text: fn(&RgbTheme) -> Color = |t| t.text_fg;
    base(|t| t.surface, content.then_some(text))
}

/// What Textual's `ANSIToTruecolor` filter and dim handling do to a cell under a
/// true-colour theme: ANSI slots map through the theme's terminal palette, and `dim`
/// becomes the foreground blended 66% of the way from the background.
fn true_colour(style: &Style) -> Style {
    let Some(rgb) = theme().rgb else {
        return style.clone();
    };
    let map = |color: Option<Color>| {
        color.map(|color| match color {
            Color::Ansi(index) => rgb.palette[usize::from(index) & 15],
            other => other,
        })
    };
    let mut style = style.clone();
    style.fg = map(style.fg);
    style.bg = map(style.bg);
    if style.dim {
        if let (Some(Color::Rgb(fr, fg, fb)), Some(Color::Rgb(br, bg, bb))) = (style.fg, style.bg) {
            let (r, g, b) = crate::ui::theme::blend((br, bg, bb), (fr, fg, fb), 0.66);
            style.fg = Some(Color::Rgb(r, g, b));
            style.dim = false;
        }
    }
    style
}

/// The command palette's `ModalScreen` backdrop: `$background 60%` over every cell, and
/// the screen's text colour on cells that had none.
pub(super) fn shade_backdrop(buf: &mut Buffer) {
    let Some(rgb) = theme().rgb else {
        return;
    };
    let Color::Rgb(br, bg, bb) = rgb.background else {
        return;
    };
    let toward = |color: RColor| match color {
        RColor::Rgb(r, g, b) => {
            let (r, g, b) = crate::ui::theme::blend((r, g, b), (br, bg, bb), 0.6);
            RColor::Rgb(r, g, b)
        }
        other => other,
    };
    let text = to_ratatui_color(Some(rgb.text_fg));
    for cell in buf.content.iter_mut() {
        cell.fg = if cell.fg == RColor::Reset { text } else { toward(cell.fg) };
        cell.bg = toward(cell.bg);
    }
}

/// `screen--selection`: `$screen-selection-background` / `-foreground`.
pub fn selection_style() -> Style {
    let theme = theme();
    Style {
        fg: Some(theme.screen_selection_fg),
        bg: Some(theme.screen_selection_bg),
        ..Style::new()
    }
}

/// A selected cell. A true-colour theme's selection background is translucent with a
/// transparent foreground, so `Style.__add__` blends it over the cell's background
/// (after the ANSI palette mapping) and keeps the cell's own foreground.
fn select(style: &Style) -> Style {
    let Some(rgb) = theme().rgb else {
        return layer(style, &selection_style());
    };
    // Dim is resolved last, against the blended background, so map the colours first.
    let resolved = true_colour(&Style { dim: false, ..style.clone() });
    let (Some(Color::Rgb(r, g, b)), Color::Rgb(sr, sg, sb)) = (resolved.bg, rgb.selection_rgb) else {
        return resolved;
    };
    let (r, g, b) = crate::ui::theme::blend((r, g, b), (sr, sg, sb), rgb.selection_alpha);
    Style { bg: Some(Color::Rgb(r, g, b)), dim: style.dim, ..resolved }
}

/// `input--cursor`: `$input-cursor-*`, reversed where the theme says so.
pub(super) fn cursor_style() -> Style {
    let theme = theme();
    Style {
        fg: Some(theme.cursor_fg),
        bg: Some(theme.cursor_bg),
        reverse: theme.cursor_reverse,
        ..Style::new()
    }
}

/// The scrollbar's resolved `Style.from_color(bar, back)`.
fn scrollbar_colors() -> (Style, Style) {
    // track/upper/lower: background only; thumb body: reverse foreground;
    // head/tail glyphs: both colours (the tail also reversed).
    let theme = theme();
    let track = Style {
        bg: Some(theme.scrollbar_background),
        ..Style::new()
    };
    let body = Style {
        fg: Some(theme.scrollbar),
        reverse: true,
        ..Style::new()
    };
    (track, body)
}

// ==================================================================
// cells
// ==================================================================

fn to_ratatui_color(color: Option<Color>) -> RColor {
    match color {
        None => RColor::Reset,
        Some(Color::Ansi(index)) => RColor::Indexed(index),
        Some(Color::Rgb(red, green, blue)) => RColor::Rgb(red, green, blue),
    }
}

fn to_ratatui_style(style: &Style) -> RStyle {
    let mut modifier = Modifier::empty();
    if style.bold {
        modifier |= Modifier::BOLD;
    }
    if style.dim {
        modifier |= Modifier::DIM;
    }
    if style.italic {
        modifier |= Modifier::ITALIC;
    }
    if style.underline {
        modifier |= Modifier::UNDERLINED;
    }
    if style.reverse {
        modifier |= Modifier::REVERSED;
    }
    RStyle::default()
        .fg(to_ratatui_color(style.fg))
        .bg(to_ratatui_color(style.bg))
        .add_modifier(modifier)
}

pub(super) fn put(buf: &mut Buffer, x: i32, y: i32, symbol: char, style: &Style) {
    let area = buf.area;
    if x < area.x as i32
        || y < area.y as i32
        || x >= area.x as i32 + area.width as i32
        || y >= area.y as i32 + area.height as i32
    {
        return;
    }
    let cell = &mut buf[(x as u16, y as u16)];
    let mut text = [0u8; 4];
    cell.set_symbol(symbol.encode_utf8(&mut text));
    // `Cell::set_style` merges modifiers; start from a blank slate so a glyph drawn
    // over a thumb cell does not inherit its reverse flag (Textual replaces the style).
    cell.set_style(RStyle::reset());
    cell.set_style(to_ratatui_style(&true_colour(style)));
}

/// Fill a rectangle with blank cells in `style`. The compositor paints each widget's
/// background, so a later widget covers whatever an overlapping earlier one drew.
fn fill(buf: &mut Buffer, rect: Rect, style: &Style) {
    for y in rect.y..rect.y + rect.height {
        for x in rect.x..rect.x + rect.width {
            put(buf, x as i32, y as i32, ' ', style);
        }
    }
}

/// Textual `Style.__add__` for the attributes the panes use: booleans are sticky, a
/// colour in the later style wins.
fn layer(base: &Style, over: &Style) -> Style {
    let mut style = base.clone();
    if over.bold {
        style.bold = true;
    }
    if over.dim {
        style.dim = true;
    }
    if over.italic {
        style.italic = true;
    }
    if over.underline {
        style.underline = true;
    }
    if over.reverse {
        style.reverse = true;
    }
    if over.fg.is_some() {
        style.fg = over.fg;
    }
    if over.bg.is_some() {
        style.bg = over.bg;
    }
    style
}

fn style_at(content: &TextContent, index: usize, base: &Style) -> Style {
    let mut style = base.clone();
    for span in content.spans() {
        if span.start <= index && index < span.end {
            style = layer(&style, &span.style);
        }
    }
    style
}

/// Paint one content line, clipped to `[x, x + width)`, optionally overlaying a
/// selection's character span for this line.
pub(super) fn paint_line(
    buf: &mut Buffer,
    x: i32,
    y: i32,
    width: usize,
    line: &TextContent,
    base: &Style,
    selection: Option<(usize, usize)>,
) -> usize {
    // Rich cuts a line into graphemes: a wide glyph covers two columns (the second left
    // blank, as a terminal draws it) and the marks, joiners and selectors that follow a
    // character share its cell. The grapheme's style is its first character's.
    let chars = line.chars();
    let (spans, _) = crate::ui::cells::split_graphemes(chars);
    let mut column = 0usize;
    for span in spans {
        let cells = span.width;
        if cells == 0 {
            // Nothing is drawn for a grapheme with no width.
            continue;
        }
        if column + cells > width {
            break;
        }
        let mut style = style_at(line, span.start, base);
        if let Some((start, end)) = selection {
            if span.start >= start && span.start < end {
                style = select(&style);
            }
        }
        let at = x + column as i32;
        put_grapheme(buf, at, y, &chars[span.start..span.end], &style);
        for extra in 1..cells {
            put(buf, at + extra as i32, y, ' ', &style);
        }
        column += cells;
    }
    column
}

/// Draw a whole grapheme (its base character and everything joined to it) in one cell.
pub(super) fn put_grapheme(buf: &mut Buffer, x: i32, y: i32, grapheme: &[char], style: &Style) {
    let Some(&first) = grapheme.first() else { return };
    put(buf, x, y, first, style);
    if grapheme.len() > 1 {
        let area = buf.area;
        if x < area.x as i32 || y < area.y as i32 || x >= area.x as i32 + area.width as i32 || y >= area.y as i32 + area.height as i32 {
            return;
        }
        let symbol: String = grapheme.iter().collect();
        buf[(x as u16, y as u16)].set_symbol(&symbol);
    }
}

// ==================================================================
// content helpers
// ==================================================================

/// Rich's `cell_len` for one character.
fn char_cell_width(ch: char) -> usize {
    crate::ui::layout::character_width(ch)
}

pub fn content_cell_length(chars: &[char]) -> usize {
    crate::ui::cells::cell_len(chars)
}

/// `Content.divide(offsets)`: split a line at character offsets, keeping spans.
fn divide_content(content: &TextContent, offsets: &[usize]) -> Vec<TextContent> {
    let mut boundaries = vec![0usize];
    boundaries.extend(offsets.iter().copied());
    boundaries.push(content.len());
    boundaries.sort_unstable();
    boundaries.dedup();
    let chars = content.chars();
    let mut pieces = Vec::new();
    for pair in boundaries.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        let piece_chars: Vec<char> = chars[start..end].to_vec();
        let mut spans: Vec<Span> = Vec::new();
        for span in content.spans() {
            let new_start = span.start.saturating_sub(start).min(end - start);
            let new_end = span.end.saturating_sub(start).min(end - start);
            if new_end > new_start {
                spans.push(Span {
                    start: new_start,
                    end: new_end,
                    style: span.style.clone(),
                });
            }
        }
        pieces.push(TextContent::from_spans(
            &piece_chars.iter().collect::<String>(),
            spans,
        ));
    }
    pieces
}

fn slice_content(content: &TextContent, start: usize, end: usize) -> TextContent {
    let end = end.min(content.len()).max(start);
    let chars: Vec<char> = content.chars()[start..end].to_vec();
    let mut spans = Vec::new();
    for span in content.spans() {
        let new_start = span.start.saturating_sub(start).min(end - start);
        let new_end = span.end.saturating_sub(start).min(end - start);
        if new_end > new_start {
            spans.push(Span {
                start: new_start,
                end: new_end,
                style: span.style.clone(),
            });
        }
    }
    TextContent::from_spans(&chars.iter().collect::<String>(), spans)
}

fn rstrip_content(content: &TextContent) -> TextContent {
    let mut end = content.len();
    let chars = content.chars();
    while end > 0 && chars[end - 1].is_whitespace() {
        end -= 1;
    }
    slice_content(content, 0, end)
}

/// `rich._wrap.words`: `\s*\S+\s*` matches from `position`.
fn next_word(chars: &[char], position: usize) -> Option<(usize, usize)> {
    let mut start = position;
    while start < chars.len() && chars[start].is_whitespace() {
        start += 1;
    }
    if start >= chars.len() {
        return None;
    }
    // The leading whitespace belongs to the word too.
    let word_start = position;
    let mut end = start;
    while end < chars.len() && !chars[end].is_whitespace() {
        end += 1;
    }
    while end < chars.len() && chars[end].is_whitespace() {
        end += 1;
    }
    Some((word_start, end))
}

/// `rich._wrap.divide_line(text, width, fold=True)`.
fn divide_line(chars: &[char], width: usize) -> Vec<usize> {
    let mut breaks = Vec::new();
    let mut cell_offset = 0usize;
    let mut position = 0usize;
    while let Some((start, end)) = next_word(chars, position) {
        let word = &chars[start..end];
        let trimmed_end = {
            let mut trimmed = word.len();
            while trimmed > 0 && word[trimmed - 1].is_whitespace() {
                trimmed -= 1;
            }
            trimmed
        };
        let word_length = content_cell_length(&word[..trimmed_end]);
        let remaining_space = width.saturating_sub(cell_offset);
        if remaining_space >= word_length {
            cell_offset += content_cell_length(word);
        } else if word_length > width {
            let mut folded_start = start;
            let chunks: Vec<usize> = if width == 0 {
                vec![word.len()]
            } else {
                (0..word.len()).step_by(width.max(1)).collect()
            };
            let last_index = chunks.len().saturating_sub(1);
            for (index, chunk_start) in chunks.iter().enumerate() {
                let chunk_end = (chunk_start + width.max(1)).min(word.len());
                if start != 0 {
                    breaks.push(folded_start);
                }
                if index == last_index {
                    cell_offset = content_cell_length(&word[*chunk_start..chunk_end]);
                } else {
                    folded_start += chunk_end - chunk_start;
                }
            }
        } else if cell_offset != 0 && start != 0 {
            breaks.push(start);
            cell_offset = content_cell_length(word);
        }
        position = end;
        if position >= chars.len() {
            break;
        }
    }
    breaks
}

/// `Content._wrap_and_format` with wrap/fold (the defaults) at `width`.
pub fn wrap_content(content: &TextContent, width: usize) -> Vec<TextContent> {
    if width == 0 {
        return Vec::new();
    }
    let mut output = Vec::new();
    for line in content.split_lines() {
        let chars = line.chars().to_vec();
        let offsets = divide_line(&chars, width);
        if offsets.is_empty() {
            output.push(truncate_no_ellipsis(&line, width));
            continue;
        }
        let pieces = divide_content(&line, &offsets);
        let last_index = pieces.len().saturating_sub(1);
        for (index, piece) in pieces.into_iter().enumerate() {
            let piece = if index == last_index {
                piece
            } else {
                rstrip_content(&piece)
            };
            output.push(truncate_no_ellipsis(&piece, width));
        }
    }
    output
}

fn truncate_no_ellipsis(content: &TextContent, width: usize) -> TextContent {
    if content.cell_length() > width {
        content.truncate(width, false)
    } else {
        content.clone()
    }
}

// ==================================================================
// scrollbar
// ==================================================================

/// One column of a vertical scrollbar, for widgets outside the pane renderer.
pub(super) fn paint_scrollbar_column(buf: &mut Buffer, x: u32, rect_y: u32, size: usize, virtual_size: usize, window_size: usize, position: f32, color: Color) {
    paint_scrollbar_with_color(buf, x, rect_y, size, virtual_size, window_size, position, color, &surface(true));
}

/// `ScrollBarRender.render_bar` for a vertical bar, thickness 1.
fn paint_scrollbar_with_color(
    buf: &mut Buffer,
    x: u32,
    rect_y: u32,
    size: usize,
    virtual_size: usize,
    window_size: usize,
    position: f32,
    color: Color,
    base: &Style,
) {
    if size == 0 {
        return;
    }
    let bars = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', ' '];
    let (track, mut body) = scrollbar_colors();
    let track = layer(base, &track);
    body.fg = Some(color);
    let body = layer(base, &body);
    let glyph = Style {
        fg: body.fg,
        bg: track.bg,
        ..Style::new()
    };
    let tail = Style {
        reverse: true,
        ..glyph.clone()
    };

    if window_size == 0 || virtual_size == 0 || size == virtual_size {
        for index in 0..size {
            put(buf, x as i32, (rect_y as usize + index) as i32, ' ', &track);
        }
        return;
    }

    let window_size = window_size as f64;
    let size_f = size as f64;
    let virtual_f = virtual_size as f64;
    let bar_ratio = virtual_f / size_f;
    let thumb_size = f64::max(1.0, window_size / bar_ratio);
    let denominator = virtual_f - window_size;
    let position_ratio = if denominator == 0.0 {
        0.0
    } else {
        position as f64 / denominator
    };
    let position = (size_f - thumb_size) * position_ratio;
    let start = (position * 8.0) as i64;
    let end = start + (thumb_size * 8.0).ceil() as i64;
    let start_index = start.max(0) as usize / 8;
    let start_bar = start.max(0) as usize % 8;
    let end_index = end.max(0) as usize / 8;
    let end_bar = end.max(0) as usize % 8;

    // Upper track, then the lower track from end_index.
    for index in 0..size {
        let style = if index >= end_index { &track } else { &track };
        put(buf, x as i32, (rect_y as usize + index) as i32, ' ', style);
    }
    for index in start_index..end_index.min(size) {
        put(buf, x as i32, (rect_y as usize + index) as i32, ' ', &body);
    }
    if start_index < size {
        let character = bars[7 - start_bar.min(7)];
        if character != ' ' {
            put(
                buf,
                x as i32,
                (rect_y as usize + start_index) as i32,
                character,
                &glyph,
            );
        }
    }
    if end_index < size {
        let character = bars[7 - end_bar.min(7)];
        if character != ' ' {
            put(
                buf,
                x as i32,
                (rect_y as usize + end_index) as i32,
                character,
                &tail,
            );
        }
    }
}

// ==================================================================
// borders
// ==================================================================

fn border_style(color: Option<Color>, bold: bool) -> Style {
    let border = Style {
        fg: color,
        bold,
        ..Style::new()
    };
    layer(&surface(false), &border)
}

/// The plain text of a border label (`Content.from_markup(...).plain`), with the
/// surrounding spaces Textual adds before rendering it on the border.
fn label_text(markup: &str) -> String {
    let content = panes::render_log(&[markup]);
    content.plain()
}

/// `render_border_label` + `render_row` for a left-aligned title.
fn paint_title(
    buf: &mut Buffer,
    rect: Rect,
    title: &str,
    color: Option<Color>,
    bold: bool,
) {
    if title.is_empty() || rect.width < 7 {
        return;
    }
    let available = (rect.width as usize).saturating_sub(6);
    let mut label = TextContent::from_plain(title);
    if label.cell_length() > available {
        label = label.truncate(available, true);
    }
    let mut text = String::from(" ");
    text.push_str(&label.plain());
    text.push(' ');
    let label_width = content_cell_length(&text.chars().collect::<Vec<_>>());
    let space_available = (rect.width as usize).saturating_sub(2 + label_width);
    let style = border_style(color, bold);
    let mut x = rect.x + 1;
    if space_available > 0 {
        // one rule cell before a left-aligned label
        x += 1;
    }
    let chars: Vec<char> = text.chars().collect();
    for (index, ch) in chars.iter().enumerate() {
        put(buf, (x as usize + index) as i32, rect.y as i32, *ch, &style);
    }
}

/// The same for a right-aligned subtitle (`border-subtitle-align: right`).
fn paint_subtitle(buf: &mut Buffer, rect: Rect, y: u32, markup: &str, color: Option<Color>) {
    if markup.is_empty() || rect.width < 7 {
        return;
    }
    let mut plain = label_text(markup);
    let available = (rect.width as usize).saturating_sub(6);
    if content_cell_length(&plain.chars().collect::<Vec<_>>()) > available {
        let mut chars: Vec<char> = plain.chars().take(available.saturating_sub(1)).collect();
        chars.push('…');
        plain = chars.into_iter().collect();
    }
    // `render_border_label` pads one cell on each side after truncation.
    plain = format!(" {plain} ");
    let chars: Vec<char> = plain.chars().collect();
    let label_width = content_cell_length(&chars);
    let space_available = (rect.width as usize).saturating_sub(2 + label_width);
    if space_available == 0 {
        return;
    }
    let x = rect.x + space_available as u32;
    let style = border_style(color, false);
    for (index, ch) in chars.iter().enumerate() {
        put(buf, (x as usize + index) as i32, y as i32, *ch, &style);
    }
}

fn paint_round_border(
    buf: &mut Buffer,
    rect: Rect,
    title: &str,
    subtitle: &str,
    color: Option<Color>,
    title_bold: bool,
) {
    let style = border_style(color, false);
    let right = rect.x + rect.width - 1;
    let bottom = rect.y + rect.height - 1;
    // top and bottom edges
    for x in rect.x..=right {
        put(buf, x as i32, rect.y as i32, '─', &style);
        put(buf, x as i32, bottom as i32, '─', &style);
    }
    put(buf, rect.x as i32, rect.y as i32, '╭', &style);
    put(buf, right as i32, rect.y as i32, '╮', &style);
    put(buf, rect.x as i32, bottom as i32, '╰', &style);
    put(buf, right as i32, bottom as i32, '╯', &style);
    // side edges
    for y in rect.y + 1..bottom {
        put(buf, rect.x as i32, y as i32, '│', &style);
        put(buf, right as i32, y as i32, '│', &style);
    }
    paint_title(buf, rect, title, color, title_bold);
    paint_subtitle(buf, rect, bottom, subtitle, color);
}

fn paint_log_top_rule(buf: &mut Buffer, rect: Rect) {
    // `border-top: solid $panel` is invisible in the ANSI themes.
    let style = border_style(theme().rgb.map(|rgb| rgb.log_rule), false);
    for x in rect.x..rect.x + rect.width {
        put(buf, x as i32, rect.y as i32, '─', &style);
    }
}

fn paint_tall_border(buf: &mut Buffer, rect: Rect, color: Option<Color>) {
    // The sides sit on the screen's surface, the top and bottom on the input's own
    // background.
    let style = border_style(color, false);
    let edge = layer(&base(|t| t.prompt_bg, None), &Style { fg: color, ..Style::new() });
    let reverse = Style {
        reverse: true,
        ..style.clone()
    };
    let right = rect.x + rect.width - 1;
    let bottom = rect.y + rect.height - 1;
    for x in rect.x..=right {
        put(buf, x as i32, rect.y as i32, '▔', &edge);
        put(buf, x as i32, bottom as i32, '▁', &edge);
    }
    for y in rect.y..=bottom {
        put(buf, rect.x as i32, y as i32, '▊', &reverse);
        put(buf, right as i32, y as i32, '▎', &style);
    }
}

// ==================================================================
// widgets
// ==================================================================

fn paint_status(app: &App, buf: &mut Buffer, rect: Rect) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    fill(buf, rect, &base(|t| t.status_bg, None));
    let content = panes::render_status(app.frame.as_ref(), app.status_running);
    let lines = wrap_content(&content, rect.width as usize);
    if let Some(line) = lines.first() {
        let text = base(|t| t.status_bg, Some(|t| t.status_fg));
        paint_line(buf, rect.x as i32, rect.y as i32, rect.width as usize, line, &text, None);
    }
}

fn pane_selection(app: &App, index: usize, line: usize) -> Option<(usize, usize)> {
    let selection = app.selections.iter().find(|(pane, _)| *pane == index)?.1;
    let (start, end) = selection.span(line)?;
    Some((start, if end < 0 { usize::MAX } else { end as usize }))
}

fn paint_pane_body(
    app: &App,
    buf: &mut Buffer,
    index: usize,
    geom: &PaneGeometry,
    pane: &PaneState,
) {
    if geom.content_height == 0 || geom.content_width == 0 {
        return;
    }
    let vscroll = pane.virtual_height > geom.content_height;
    let visible_width = geom.content_width.saturating_sub(usize::from(vscroll));
    let scroll = pane.scroll_y.round().max(0.0) as usize;
    let lines = if geom_content_is_log(index) {
        &app.log_lines
    } else {
        &pane.lines
    };
    for (line_index, line) in lines.iter().enumerate() {
        let y = geom.content_y as i64 - scroll as i64 + line_index as i64;
        if y < geom.content_y as i64 || y >= (geom.content_y + geom.content_height as u32) as i64 {
            continue;
        }
        let selection = pane_selection(app, index, line_index);
        paint_line(
            buf,
            geom.content_x as i32,
            y as i32,
            visible_width,
            line,
            &surface(true),
            selection,
        );
    }
    if vscroll {
        let x = geom.content_x + geom.content_width as u32 - 1;
        paint_scrollbar_with_color(
            buf,
            x,
            geom.content_y,
            geom.content_height,
            pane.virtual_height,
            geom.content_height,
            pane.scrollbar_position,
            app.scrollbar_color(index),
            &surface(true),
        );
    }
}

fn geom_content_is_log(index: usize) -> bool {
    PANE_ORDER[index] == PaneId::Log
}

fn paint_pane(app: &App, buf: &mut Buffer, id: PaneId) {
    let rect = app.pane_region(id);
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let geom = pane_metrics(id, rect, app.show_lowlevel);
    let spec = pane_spec(id);
    fill(buf, rect, &surface(false));
    if spec.log {
        paint_log_top_rule(buf, rect);
    } else {
        let pane = app.pane(id);
        paint_round_border(
            buf,
            rect,
            spec.title,
            &pane.subtitle,
            crate::ui::app::pane_spec_themed(id, &theme()).border_color,
            spec.title_bold,
        );
    }
    let pane = app.pane(id);
    paint_pane_body(app, buf, crate::ui::app::PANE_ORDER.iter().position(|pane_id| *pane_id == id).unwrap(), &geom, pane);
}

fn paint_prompt(app: &App, buf: &mut Buffer, rect: Rect) {
    if rect.width < 7 || rect.height < 3 {
        return;
    }
    fill(buf, rect, &base(|t| t.prompt_bg, None));
    // `#prompt:focus` is `$accent`, the blurred prompt `$success`.
    let theme = theme();
    paint_tall_border(buf, rect, Some(if app.prompt_focused { theme.accent } else { theme.success }));
    let content_x = rect.x + 3;
    let content_width = rect.width as usize - 6;
    let content_y = rect.y + 1;
    // The content region carries the input's colour even where it is blank.
    let base = base(|t| t.prompt_bg, Some(|t| t.prompt_fg));
    for x in content_x..content_x + content_width as u32 {
        put(buf, x as i32, content_y as i32, ' ', &base);
    }
    if app.prompt.is_empty() {
        // Rich word-wraps the placeholder one cell wider than the content region and the
        // Input shows the first line.
        // `Text.wrap` keeps a line's trailing space when it fits, so the space after the
        // last word on the line is still drawn in the placeholder style.
        let all: Vec<char> = PLACEHOLDER.chars().collect();
        let first_end = divide_line(&all, content_width + 1).first().copied().unwrap_or(all.len());
        let mut chars = all[..first_end].to_vec();
        while content_cell_length(&chars) > content_width + 1 {
            chars.pop();
        }
        for (index, ch) in chars.iter().enumerate().take(content_width) {
            // `input--placeholder` is `$text-disabled`, which a true-colour theme
            // resolves to a colour rather than the terminal's `dim`.
            let mut style = match theme.rgb {
                Some(rgb) => Style { fg: Some(rgb.placeholder_fg), ..base.clone() },
                None => Style { dim: true, ..base.clone() },
            };
            if app.prompt_focused && app.cursor_visible && index == 0 {
                style = match theme.rgb {
                    Some(rgb) => Style { fg: Some(rgb.cursor_fg), bg: Some(rgb.cursor_bg), ..Style::new() },
                    None => layer(&style, &cursor_style()),
                };
            }
            put(buf, content_x as i32 + index as i32, content_y as i32, *ch, &style);
        }
    } else {
        let value: Vec<char> = app.prompt.value().chars().collect();
        let cursor = app.prompt.cursor();
        let cursor_style = cursor_style();
        // `input--selection` under the cursor's own style.
        let selection_style = Style {
            fg: Some(theme.input_selection_fg),
            bg: Some(theme.input_selection_bg),
            ..Style::new()
        };
        let (start, end) = app.prompt.selection();
        let (start, end) = (start.min(end), start.max(end));
        // The value is laid out in cells, then cropped to the window at `scroll_x`.
        let scroll = app.prompt.scroll_x;
        // The strip is one cell wider, but the content region clips it.
        let visible = content_width;
        let mut column = 0usize;
        let (spans, _) = crate::ui::cells::split_graphemes(&value);
        for span in spans {
            let cells = span.width;
            let index = span.start;
            if cells == 0 {
                continue;
            }
            let mut style = base.clone();
            // Textual styles single characters and a cell shows the style of its first
            // one, so the selection and the cursor follow the grapheme's first character.
            if app.prompt_focused && index >= start && index < end {
                style = layer(&style, &selection_style);
            }
            if app.prompt_focused && app.cursor_visible && index == cursor {
                style = layer(&style, &cursor_style);
            }
            for cell in 0..cells {
                let at = column + cell;
                if at >= scroll && at < scroll + visible {
                    let x = content_x as i32 + (at - scroll) as i32;
                    if cell == 0 && column >= scroll {
                        put_grapheme(buf, x, content_y as i32, &value[span.start..span.end], &style);
                    } else {
                        put(buf, x, content_y as i32, ' ', &style);
                    }
                }
            }
            column += cells;
        }
        if app.prompt_focused && app.cursor_visible && cursor == value.len() && column >= scroll && column < scroll + visible {
            put(buf, content_x as i32 + (column - scroll) as i32, content_y as i32, ' ', &cursor_style);
        }
    }
}

#[path = "palette_render.rs"]
mod palette_render;

/// Paint the whole app into a Ratatui buffer. Pure: reads `App`, writes cells.
pub fn draw(app: &App, buf: &mut Buffer) {
    THEME.with(|cell| cell.set(app.theme));
    buf.reset();
    let regions = app.region_rects();
    if app.maximized {
        // `-maximized-view`: `hatch: right $panel` behind the prompt (an ANSI `$panel`
        // draws nothing), and only the prompt and the toast rack are composited.
        if let Some(rgb) = theme().rgb {
            let hatch = Style { fg: Some(rgb.log_rule), bg: Some(rgb.surface), ..Style::new() };
            for y in 0..buf.area.height {
                for x in 0..buf.area.width {
                    put(buf, x.into(), y.into(), '╱', &hatch);
                }
            }
        }
        paint_prompt(app, buf, app.prompt_rect());
        // The help panel is docked on the screen, not inside the maximized widget.
        super::keys_panel::draw(app, buf);
        // The toast rack moves to the active screen: above the palette's shaded backdrop,
        // below its option list.
        if let Some(palette) = &app.palette {
            shade_backdrop(buf);
            super::toast::draw(app, buf);
            palette_render::draw(app, palette, buf);
        } else {
            super::toast::draw(app, buf);
        }
        return;
    }
    let screen = Rect { x: 0, y: 0, width: u32::from(buf.area.width), height: u32::from(buf.area.height) };
    fill(buf, screen, &surface(false));
    paint_status(app, buf, regions.status);
    for id in [
        PaneId::Source,
        PaneId::Disasm,
        PaneId::Stack,
        PaneId::Memory,
        PaneId::Callstack,
        PaneId::Variables,
        PaneId::Storage,
    ] {
        paint_pane(app, buf, id);
    }
    paint_pane(app, buf, PaneId::Log);
    paint_prompt(app, buf, regions.prompt);
    super::keys_panel::draw(app, buf);
    // The toast rack moves to the active screen: above the palette's shaded backdrop,
    // below its option list.
    if let Some(palette) = &app.palette {
        shade_backdrop(buf);
        super::toast::draw(app, buf);
        palette_render::draw(app, palette, buf);
    } else {
        super::toast::draw(app, buf);
    }
}

/// `App::draw`: render into a Ratatui frame and place the terminal cursor.
pub fn draw_frame(app: &App, frame: &mut ratatui::Frame) {
    draw(app, frame.buffer_mut());
    let (x, y) = app.palette.as_ref().map_or_else(|| app.prompt_screen_cursor(), |p| p.screen_cursor());
    frame.set_cursor_position((x, y));
}
