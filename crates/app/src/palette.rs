//! The dark palette from the design.

use gpui_kit::component::Theme;
use gpui_kit::{App, Hsla, px, rgb, rgba};

macro_rules! colors {
    ($($name:ident = $hex:literal),* $(,)?) => {
        $(pub fn $name() -> Hsla { rgb($hex).into() })*
    };
}

colors![
    bg = 0x141416,
    panel = 0x1B1B1E,
    raised = 0x262629,
    pop = 0x2A2A2E,
    sel = 0x2E2E33,
    ink = 0xEDEDEF,
    soft = 0xA9A9B1,
    faint = 0x8E8E97,
    add = 0x5FCB8B,
    del = 0xF2807A,
    wait = 0xF2B84B,
    plan = 0x6CB2F5,
    claude = 0xE38DB4,
];

pub fn line() -> Hsla {
    rgba(0xFFFF_FF1A).into()
}

pub const SANS: &str = "Geist";
pub const MONO: &str = "Geist Mono";

/// Makes the library's own controls and Markdown use the same colours.
pub fn apply(cx: &mut App) {
    Theme::update(cx, |theme| {
        theme.font_family = SANS.into();
        theme.mono_font_family = MONO.into();
        theme.font_size = px(14.);
        theme.colors.background = panel();
        theme.colors.foreground = ink();
        theme.colors.muted = raised();
        theme.colors.muted_foreground = faint();
        theme.colors.border = line();
        theme.colors.accent = sel();
        theme.colors.popover = pop();
        theme.colors.caret = ink();
    });
}
