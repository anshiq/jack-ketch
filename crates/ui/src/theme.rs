use gpui::{Rgba, rgb, rgba};

pub const UI_FONT: &str = "Inter";
pub const MONO_FONT: &str = "JetBrains Mono";

pub fn bg_base() -> Rgba {
    rgb(0x0b0d10)
}

pub fn bg_panel() -> Rgba {
    rgb(0x111317)
}

pub fn bg_hover() -> Rgba {
    rgb(0x1f232a)
}

pub fn border() -> Rgba {
    rgb(0x23272e)
}

pub fn text_primary() -> Rgba {
    rgb(0xe6e8eb)
}

pub fn text_secondary() -> Rgba {
    rgb(0xa4abb6)
}

pub fn text_muted() -> Rgba {
    rgb(0x7c8491)
}

pub fn cursor() -> Rgba {
    rgba(0x3b82f6b3)
}

pub fn ok() -> Rgba {
    rgb(0x3fb950)
}

pub fn warn() -> Rgba {
    rgb(0xd29922)
}

pub fn err() -> Rgba {
    rgb(0xf85149)
}
