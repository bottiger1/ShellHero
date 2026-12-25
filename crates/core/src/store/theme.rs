//! Terminal colours.

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

use crate::term::Rgb;

impl Rgb {
    pub const fn hex(value: u32) -> Self {
        Rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let digits = text.trim().trim_start_matches('#');
        (digits.len() == 6 && digits.is_ascii())
            .then(|| u32::from_str_radix(digits, 16).ok())
            .flatten()
            .map(Self::hex)
    }
}

impl std::fmt::Display for Rgb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }
}

impl Serialize for Rgb {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Rgb::parse(&text).ok_or_else(|| D::Error::custom("expected a colour like #1a2b3c"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Theme {
    pub name: String,
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
    pub selection: Rgb,
    /// Black, red, green, yellow, blue, magenta, cyan, white, then the bright versions.
    pub colors: [Rgb; 16],
    /// Show bold text in the bright version of its colour.
    #[serde(default)]
    pub bold_is_bright: bool,
}

pub const DEFAULT_THEME: &str = "PuTTY";

const fn theme_colors(v: [u32; 16]) -> [Rgb; 16] {
    let mut out = [Rgb(0, 0, 0); 16];
    let mut i = 0;
    while i < 16 {
        out[i] = Rgb::hex(v[i]);
        i += 1;
    }
    out
}

fn built(name: &str, [fg, bg, cursor, selection]: [u32; 4], colors: [u32; 16]) -> Theme {
    Theme {
        name: name.into(),
        foreground: Rgb::hex(fg),
        background: Rgb::hex(bg),
        cursor: Rgb::hex(cursor),
        selection: Rgb::hex(selection),
        colors: theme_colors(colors),
        bold_is_bright: name == DEFAULT_THEME,
    }
}

/// The themes that come with the app. They cannot be changed, only duplicated.
pub fn built_in() -> Vec<Theme> {
    vec![
        built(DEFAULT_THEME, [0xbbbbbb, 0x000000, 0x00ff00, 0x3a5f8a], [
            0x000000, 0xbb0000, 0x00bb00, 0xbbbb00, 0x0000bb, 0xbb00bb, 0x00bbbb, 0xbbbbbb,
            0x555555, 0xff5555, 0x55ff55, 0xffff55, 0x5555ff, 0xff55ff, 0x55ffff, 0xffffff,
        ]),
        built("Campbell", [0xcccccc, 0x0c0c0c, 0xffffff, 0x3b5070], [
            0x0c0c0c, 0xc50f1f, 0x13a10e, 0xc19c00, 0x0037da, 0x881798, 0x3a96dd, 0xcccccc,
            0x767676, 0xe74856, 0x16c60c, 0xf9f1a5, 0x3b78ff, 0xb4009e, 0x61d6d6, 0xf2f2f2,
        ]),
        built("Solarized Dark", [0x839496, 0x002b36, 0x93a1a1, 0x0f4a58], [
            0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5,
            0x586e75, 0xcb4b16, 0x93a1a1, 0xfdf6e3, 0x6c71c4, 0xd33682, 0x93e0d8, 0xfdf6e3,
        ]),
        built("Solarized Light", [0x657b83, 0xfdf6e3, 0x586e75, 0xd6cfb8], [
            0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5,
            0x586e75, 0xcb4b16, 0x586e75, 0x657b83, 0x6c71c4, 0xd33682, 0x1f7a73, 0x93a1a1,
        ]),
        built("Gruvbox Dark", [0xebdbb2, 0x282828, 0xebdbb2, 0x504945], [
            0x282828, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0xa89984,
            0x928374, 0xfb4934, 0xb8bb26, 0xfabd2f, 0x83a598, 0xd3869b, 0x8ec07c, 0xebdbb2,
        ]),
        built("Nord", [0xd8dee9, 0x2e3440, 0xd8dee9, 0x434c5e], [
            0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0,
            0x4c566a, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4,
        ]),
        built("Dracula", [0xf8f8f2, 0x282a36, 0xf8f8f2, 0x44475a], [
            0x21222c, 0xff5555, 0x50fa7b, 0xf1fa8c, 0xbd93f9, 0xff79c6, 0x8be9fd, 0xf8f8f2,
            0x6272a4, 0xff6e6e, 0x69ff94, 0xffffa5, 0xd6acff, 0xff92df, 0xa4ffff, 0xffffff,
        ]),
        built("Light", [0x24292e, 0xffffff, 0x24292e, 0xb6d6fb], [
            0x24292e, 0xc6222f, 0x1c7c37, 0x8a6100, 0x0451b8, 0x6f42c1, 0x1b6f80, 0x6a737d,
            0x57606a, 0xa40e26, 0x116329, 0x704f00, 0x0349a4, 0x5a32a3, 0x135a68, 0x24292e,
        ]),
    ]
}
