//! The pane palette and the Solidity syntax theme.
//!
//! Ported from `src/chasm_debugger/tui/theme.py` and the parts of `panes.py` that
//! configure Rich's `Syntax` renderable. One accent per data class, in ANSI colours,
//! so the debugger follows the terminal's own palette: source green, stack cyan,
//! memory blue, storage amber, gas magenta, control flow yellow, errors red.
//!
//! Styles are modelled as plain attribute sets rather than Rich/Textual objects. That
//! is all the panes actually use, and it keeps span comparison deterministic: a span
//! is `(start, end, bold, dim, italic, underline, reverse, fg, bg)`.

/// Source text, breakpoint-adjacent code and the current line's marker.
pub const C_SOURCE: &str = "ansi_green";
/// Stack words and addresses.
pub const C_STACK: &str = "ansi_cyan";
/// Memory pane's accent (used by the border in the CSS).
pub const C_MEMORY: &str = "ansi_blue";
/// Non-zero memory bytes; plain blue is too dark against hex-digit density.
pub const C_MEMORY_TEXT: &str = "ansi_bright_blue";
/// Zero words are dimmed instead, so non-zero bytes stand out.
pub const C_MEMORY_ZERO: &str = "ansi_bright_black";
/// Storage slots and the memory region headings.
pub const C_STORAGE: &str = "ansi_yellow";
/// Gas counters.
pub const C_GAS: &str = "ansi_magenta";
/// Control flow: the current pc, jump targets, watches.
pub const C_FLOW: &str = "ansi_bright_yellow";
/// Errors.
pub const C_ERROR: &str = "bold ansi_red";
/// De-emphasised text.
pub const C_DIM: &str = "dim";

/// Rich's Pygments theme name (`SYNTAX_THEME` in `theme.py`).
pub const SYNTAX_THEME: &str = "monokai";

/// A colour the way the span model needs it: an ANSI palette slot or RGB triple.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    /// A 0-15 ANSI palette index, as in `ansi_green` / `ansi_bright_black`.
    Ansi(u8),
    Rgb(u8, u8, u8),
}

/// The attributes a pane span can carry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub reverse: bool,
    pub fg: Option<Color>,
    pub bg: Option<Color>,
}

impl Style {
    pub const fn new() -> Self {
        Self {
            bold: false,
            dim: false,
            italic: false,
            underline: false,
            reverse: false,
            fg: None,
            bg: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::new()
    }

    /// Parse the small style language the panes pass to `Content.styled`/`stylize`.
    ///
    /// Supports the attributes and colours Textual accepts for these strings, plus
    /// `on <colour>` for a background. Unknown words are ignored (Textual would drop
    /// them too when rendering, but the recorded reference only uses known words).
    pub fn parse(spec: &str) -> Self {
        let mut style = Self::new();
        let mut background = false;
        for word in spec.split_whitespace() {
            match word {
                "on" => {
                    background = true;
                    continue;
                }
                "bold" | "b" => {
                    style.bold = true;
                    continue;
                }
                "dim" | "d" => {
                    style.dim = true;
                    continue;
                }
                "italic" | "i" => {
                    style.italic = true;
                    continue;
                }
                // `uu` is Textual's underline2; the span model has one underline bit.
                "underline" | "u" | "uu" => {
                    style.underline = true;
                    continue;
                }
                "reverse" | "r" => {
                    style.reverse = true;
                    continue;
                }
                "not" | "noinherit" => continue,
                _ => {}
            }
            if let Some(color) = parse_color(word) {
                if background {
                    style.bg = Some(color);
                    background = false;
                } else {
                    style.fg = Some(color);
                }
            }
        }
        style
    }
}

/// Textual's CSS colour names used by this frontend, plus hex literals.
fn parse_color(word: &str) -> Option<Color> {
    let ansi = match word {
        "ansi_black" => Some(0),
        "ansi_red" => Some(1),
        "ansi_green" => Some(2),
        "ansi_yellow" => Some(3),
        "ansi_blue" => Some(4),
        "ansi_magenta" => Some(5),
        "ansi_cyan" => Some(6),
        "ansi_white" => Some(7),
        "ansi_bright_black" => Some(8),
        "ansi_bright_red" => Some(9),
        "ansi_bright_green" => Some(10),
        "ansi_bright_yellow" => Some(11),
        "ansi_bright_blue" => Some(12),
        "ansi_bright_magenta" => Some(13),
        "ansi_bright_cyan" => Some(14),
        "ansi_bright_white" => Some(15),
        _ => None,
    };
    if let Some(index) = ansi {
        return Some(Color::Ansi(index));
    }
    let rgb = match word {
        "black" => (0x00, 0x00, 0x00),
        "red" => (0xFF, 0x00, 0x00),
        "green" => (0x00, 0x80, 0x00),
        "yellow" => (0xFF, 0xFF, 0x00),
        "blue" => (0x00, 0x00, 0xFF),
        "magenta" => (0xFF, 0x00, 0xFF),
        "cyan" => (0x00, 0xFF, 0xFF),
        "white" => (0xFF, 0xFF, 0xFF),
        "gray" | "grey" => (0x80, 0x80, 0x80),
        "orange" => (0xFF, 0xA5, 0x00),
        "purple" => (0x80, 0x00, 0x80),
        _ => return parse_hex_color(word),
    };
    Some(Color::Rgb(rgb.0, rgb.1, rgb.2))
}

fn parse_hex_color(word: &str) -> Option<Color> {
    let digits = word.strip_prefix('#')?;
    let byte = |text: &str| u8::from_str_radix(text, 16).ok();
    match digits.len() {
        6 => Some(Color::Rgb(
            byte(&digits[0..2])?,
            byte(&digits[2..4])?,
            byte(&digits[4..6])?,
        )),
        3 => {
            let expand = |text: &str| {
                let value = byte(text)?;
                Some(value * 17)
            };
            Some(Color::Rgb(
                expand(&digits[0..1])?,
                expand(&digits[1..2])?,
                expand(&digits[2..3])?,
            ))
        }
        _ => None,
    }
}

/// The token classes Pygments' `SolidityLexer` emits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyntaxToken {
    Text,
    Whitespace,
    Comment,
    Keyword,
    KeywordType,
    NameEntity,
    NameVariable,
    NameBuiltin,
    NumberHex,
    /// Pygments' `Number.Decimal` has no entry in monokai's style map.
    NumberDecimal,
    StringDouble,
    StringSingle,
    Operator,
    Punctuation,
    Error,
}

/// Rich's background for a `Syntax` renderable; also the background on every token
/// span it produces.
pub const SYNTAX_BACKGROUND: Color = Color::Rgb(0x27, 0x28, 0x22);

/// (foreground, background, bold, italic, underline) for a Pygments/monokai token.
///
/// This mirrors what `rich.syntax.PygmentsSyntaxTheme` returns for monokai:
/// `PygmentsStyle.style_for_token` resolves inheritance through `StyleMeta`, and Rich
/// stamps `#f8f8f2` (the base token colour) on plain text. Only the tokens the
/// Solidity lexer can emit are listed.
pub type SyntaxStyle = (Color, Color, bool, bool, bool);

pub fn syntax_style(token: SyntaxToken) -> Option<SyntaxStyle> {
    const fn rgb(value: u32) -> Color {
        Color::Rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
    }
    let style = match token {
        SyntaxToken::Text
        | SyntaxToken::Whitespace
        | SyntaxToken::NameEntity
        | SyntaxToken::NameVariable
        | SyntaxToken::Punctuation => (rgb(0xF8F8F2), SYNTAX_BACKGROUND, false, false, false),
        SyntaxToken::Comment => (rgb(0x959077), SYNTAX_BACKGROUND, false, false, false),
        SyntaxToken::Keyword | SyntaxToken::KeywordType => {
            (rgb(0x66D9EF), SYNTAX_BACKGROUND, false, false, false)
        }
        SyntaxToken::NameBuiltin => (rgb(0xA6E22E), SYNTAX_BACKGROUND, false, false, false),
        SyntaxToken::NumberHex => (rgb(0xAE81FF), SYNTAX_BACKGROUND, false, false, false),
        // Rich catches Pygments' KeyError for this token and returns `Style.null()`,
        // which `Text.append_tokens` skips. Parity means no span at all.
        SyntaxToken::NumberDecimal => return None,
        SyntaxToken::StringDouble | SyntaxToken::StringSingle => {
            (rgb(0xE6DB74), SYNTAX_BACKGROUND, false, false, false)
        }
        SyntaxToken::Operator => (rgb(0xFF4689), SYNTAX_BACKGROUND, false, false, false),
        SyntaxToken::Error => (
            rgb(0xED007E),
            Color::Rgb(0x1E, 0x00, 0x10),
            false,
            false,
            false,
        ),
    };
    Some(style)
}

/// The Textual theme variables the frontend's chrome reads (`ansi-dark` is what Chasm
/// sets; the palette's Theme picker can switch to `ansi-light`). Pane content uses
/// fixed ANSI colours and the syntax theme, so it does not change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThemeColors {
    pub name: &'static str,
    /// `$success`: the source and stack borders, the prompt's blurred border.
    pub success: Color,
    /// `$warning`: disassembly and storage borders, the warning toast accent.
    pub warning: Color,
    /// `$accent`: the stack/variables borders and the focused prompt.
    pub accent: Color,
    pub primary: Color,
    pub secondary: Color,
    /// `$scrollbar` / `$scrollbar-background`.
    pub scrollbar: Color,
    pub scrollbar_hover: Color,
    pub scrollbar_active: Color,
    pub scrollbar_background: Color,
    /// `$input-cursor-*`; `reverse` is `$input-cursor-text-style`.
    pub cursor_fg: Color,
    pub cursor_bg: Color,
    pub cursor_reverse: bool,
    /// `$input-selection-*`.
    pub input_selection_fg: Color,
    pub input_selection_bg: Color,
    /// `$screen-selection-*`.
    pub screen_selection_fg: Color,
    pub screen_selection_bg: Color,
    /// `$block-cursor-*`: the palette's highlighted option.
    pub block_cursor_fg: Color,
    pub block_cursor_bg: Color,
    /// `$ansi-background`: toasts.
    pub ansi_background: Color,
    /// `$border-blurred`: the key panel's left rule.
    pub border_blurred: Color,
    /// The rendered roles of a true-colour theme; `None` for the ANSI themes, whose
    /// colours the terminal resolves.
    pub rgb: Option<&'static crate::ui::theme_table::RgbTheme>,
}

pub const ANSI_DARK: ThemeColors = ThemeColors {
    name: "ansi-dark",
    success: Color::Ansi(2),
    warning: Color::Ansi(3),
    accent: Color::Ansi(2),
    primary: Color::Ansi(4),
    secondary: Color::Ansi(6),
    scrollbar: Color::Ansi(4),
    scrollbar_hover: Color::Ansi(4),
    scrollbar_active: Color::Ansi(12),
    scrollbar_background: Color::Ansi(0),
    cursor_fg: Color::Ansi(0),
    cursor_bg: Color::Ansi(7),
    cursor_reverse: false,
    input_selection_fg: Color::Ansi(0),
    input_selection_bg: Color::Ansi(12),
    screen_selection_fg: Color::Ansi(0),
    screen_selection_bg: Color::Ansi(12),
    block_cursor_fg: Color::Ansi(0),
    block_cursor_bg: Color::Ansi(7),
    ansi_background: Color::Ansi(0),
    border_blurred: Color::Ansi(0),
    rgb: None,
};

pub const ANSI_LIGHT: ThemeColors = ThemeColors {
    name: "ansi-light",
    success: Color::Ansi(2),
    warning: Color::Ansi(9),
    accent: Color::Ansi(5),
    primary: Color::Ansi(4),
    secondary: Color::Ansi(6),
    scrollbar: Color::Ansi(12),
    scrollbar_hover: Color::Ansi(4),
    scrollbar_active: Color::Ansi(4),
    scrollbar_background: Color::Ansi(7),
    cursor_fg: Color::Ansi(0),
    cursor_bg: Color::Ansi(7),
    cursor_reverse: true,
    input_selection_fg: Color::Ansi(7),
    input_selection_bg: Color::Ansi(6),
    screen_selection_fg: Color::Ansi(15),
    screen_selection_bg: Color::Ansi(6),
    block_cursor_fg: Color::Ansi(15),
    block_cursor_bg: Color::Ansi(4),
    ansi_background: Color::Ansi(7),
    border_blurred: Color::Ansi(0),
    rgb: None,
};

/// Every theme the palette's picker lists, as `sorted(available_themes)` names them.
pub const THEME_NAMES: [&str; 21] = [
    "ansi-dark", "ansi-light", "atom-one-dark", "atom-one-light", "catppuccin-frappe", "catppuccin-latte",
    "catppuccin-macchiato", "catppuccin-mocha", "dracula", "flexoki", "gruvbox", "monokai", "nord", "rose-pine",
    "rose-pine-dawn", "rose-pine-moon", "solarized-dark", "solarized-light", "textual-dark", "textual-light", "tokyo-night",
];

/// The colours for a theme name.
pub fn theme_colors(name: &str) -> ThemeColors {
    if name == "ansi-light" {
        return ANSI_LIGHT;
    }
    match crate::ui::theme_table::RGB_THEMES.iter().find(|theme| theme.name == name) {
        Some(theme) => rgb_theme_colors(theme),
        None => ANSI_DARK,
    }
}

/// The chrome roles of a true-colour theme, read from its rendered table.
fn rgb_theme_colors(theme: &'static crate::ui::theme_table::RgbTheme) -> ThemeColors {
    ThemeColors {
        name: theme.name,
        success: theme.success,
        warning: theme.warning,
        accent: theme.accent,
        primary: theme.primary,
        secondary: theme.secondary,
        scrollbar: theme.scrollbar,
        scrollbar_hover: theme.scrollbar_hover,
        scrollbar_active: theme.scrollbar_active,
        scrollbar_background: theme.scrollbar_background,
        cursor_fg: theme.text_cursor_fg,
        cursor_bg: theme.text_cursor_bg,
        cursor_reverse: false,
        input_selection_fg: theme.input_selection_fg,
        input_selection_bg: theme.input_selection_bg,
        screen_selection_fg: theme.screen_selection_fg,
        screen_selection_bg: theme.screen_selection_bg,
        block_cursor_fg: theme.palette_selected_fg,
        block_cursor_bg: theme.palette_selected_bg,
        ansi_background: theme.toast_bg,
        border_blurred: theme.keys_rule,
        rgb: Some(theme),
    }
}

/// Textual's `Color.blend`: `int(a + (b - a) * factor)` per channel.
pub fn blend(a: (u8, u8, u8), b: (u8, u8, u8), factor: f64) -> (u8, u8, u8) {
    let mix = |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * factor) as u8;
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}
