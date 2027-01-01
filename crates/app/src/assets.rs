//! Icons (Phosphor) and fonts (Geist), built into the program.

use std::borrow::Cow;

use gpui_kit::{App, AssetSource, SharedString};

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        fn icon(path: &str) -> Option<&'static [u8]> {
            match path {
                $(concat!("multiharness/", $name, ".svg") => {
                    Some(include_bytes!(concat!("../assets/icons/", $name, ".svg")))
                })*
                _ => None,
            }
        }
    };
}

icons![
    "sidebar-simple",
    "note-pencil",
    "gear-six",
    "folder",
    "folder-open",
    "folder-plus",
    "plus",
    "x",
    "caret-right",
    "caret-down",
    "arrow-up",
    "shield-check",
    "git-diff",
    "file-code",
    "terminal-window",
    "browser",
    "magnifying-glass",
    "check",
    "circle-fill",
    "square-fill",
    "triangle-fill",
    "stop-fill",
    "robot",
    "pulse",
    "cpu",
    "command",
    "copy",
    "circle-notch",
    "code",
];

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        match icon(path) {
            Some(bytes) => Ok(Some(Cow::Borrowed(bytes))),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

pub fn load_fonts(cx: &mut App) -> gpui_kit::Result<()> {
    cx.text_system().add_fonts(vec![
        Cow::Borrowed(include_bytes!("../assets/fonts/Geist-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/Geist-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/Geist-SemiBold.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/GeistMono-Regular.ttf")),
    ])
}
