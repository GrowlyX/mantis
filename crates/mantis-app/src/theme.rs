//! Colour tokens for both appearances. Every colour in the app comes from here.

use gpui::{Rgba, WindowAppearance, rgb};

#[derive(Copy, Clone, PartialEq)]
pub struct Theme {
    pub dark: bool,
    pub bg: Rgba,
    pub panel: Rgba,
    pub raised: Rgba,
    pub border: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    pub accent: Rgba,
    pub neutral: Rgba,
    pub green: Rgba,
    pub red: Rgba,
    pub yellow: Rgba,
    pub grey_badge: Rgba,
    /// Backdrop behind the board, as bytes for the renderer.
    pub stage: [u8; 3],
}

impl Theme {
    pub fn for_appearance(a: WindowAppearance) -> Theme {
        match a {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Theme {
                dark: true,
                bg: rgb(0x0f1113),
                panel: rgb(0x16181b),
                raised: rgb(0x202327),
                border: rgb(0x282b30),
                text: rgb(0xe8e9ec),
                muted: rgb(0x8d929b),
                accent: rgb(0x2f7df6),
                neutral: rgb(0x3d4148),
                green: rgb(0x1a9f4b),
                red: rgb(0xe5484d),
                yellow: rgb(0xffd60a),
                grey_badge: rgb(0x4a4f57),
                stage: [15, 17, 19],
            },
            _ => Theme {
                dark: false,
                bg: rgb(0xf4f4f5),
                panel: rgb(0xffffff),
                raised: rgb(0xededf0),
                border: rgb(0xe2e2e6),
                text: rgb(0x17181a),
                muted: rgb(0x6b7078),
                accent: rgb(0x1f6feb),
                neutral: rgb(0x52565e),
                green: rgb(0x168a41),
                red: rgb(0xd93a3f),
                yellow: rgb(0xffd60a),
                grey_badge: rgb(0x7a7f88),
                stage: [228, 229, 232],
            },
        }
    }
}
