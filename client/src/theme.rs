//! How the app looks: koeyo's own colors, one of the themes that Squint has, or a very dark one.

use crate::{AppWindow, Hub, LookRow, Theme};
use slint::{Color, ComponentHandle, ModelRc, Timer, VecModel};
use std::time::Duration;
#[cfg(windows)]
use windows::Win32::{
    Foundation::COLORREF,
    Graphics::Dwm::{
        DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
    },
};

/// By then, the window is drawn in the colors of another theme.
const DRAWN: Duration = Duration::from_millis(50);

#[derive(Clone)]
pub struct Look {
    pub id: &'static str,
    pub name: &'static str,
    pub light: bool,
    base: u32,
    panel: u32,
    line: u32,
    raised: u32,
    text: u32,
    dim: u32,
    accent: u32,
    on_accent: u32,
    danger: u32,
    live: u32,
}

/// koeyo's first, then the others as Squint lists them, then the very dark ones. The picker shows
/// them in threes, and has no room for an eighth row in the smallest window.
pub const LOOKS: [Look; 21] = [
    look(
        "koeyo",
        "Koeyo",
        false,
        [
            0x15161c, 0x1b1d25, 0x2a2d39, 0x282b37, 0xe7e9f0, 0xa2a8ba, 0x7c8cff, 0x10121a,
            0xff7b7b, 0x4fd18b,
        ],
    ),
    look(
        "github-dark",
        "GitHub Dark",
        false,
        [
            0x0d1117, 0x161b22, 0x30363d, 0x21262d, 0xe6edf3, 0x9198a1, 0x1f6feb, 0xffffff,
            0xf85149, 0x3fb950,
        ],
    ),
    look(
        "github-light",
        "GitHub Light",
        true,
        [
            0xf6f8fa, 0xffffff, 0xd1d9e0, 0xeaeef2, 0x1f2328, 0x59636e, 0x0969da, 0xffffff,
            0xd1242f, 0x1a7f37,
        ],
    ),
    look(
        "dracula",
        "Dracula",
        false,
        [
            0x282a36, 0x2f3240, 0x44475a, 0x383b4b, 0xf8f8f2, 0x9aa0b5, 0xbd93f9, 0x21222c,
            0xff5555, 0x50fa7b,
        ],
    ),
    look(
        "one-dark",
        "One Dark",
        false,
        [
            0x282c34, 0x2f343f, 0x3e4451, 0x353b45, 0xdcdfe4, 0x9199a6, 0x61afef, 0x1b1f27,
            0xe06c75, 0x98c379,
        ],
    ),
    look(
        "nord",
        "Nord",
        false,
        [
            0x2e3440, 0x3b4252, 0x434c5e, 0x434c5e, 0xeceff4, 0xa3aec1, 0x88c0d0, 0x22272f,
            0xbf616a, 0xa3be8c,
        ],
    ),
    look(
        "catppuccin",
        "Catppuccin",
        false,
        [
            0x1e1e2e, 0x313244, 0x45475a, 0x3b3d51, 0xcdd6f4, 0xa6adc8, 0x89b4fa, 0x11111b,
            0xf38ba8, 0xa6e3a1,
        ],
    ),
    look(
        "tokyo-night",
        "Tokyo Night",
        false,
        [
            0x1a1b26, 0x24283b, 0x2f334d, 0x292e42, 0xc0caf5, 0xa9b1d6, 0x7aa2f7, 0x16161e,
            0xf7768e, 0x9ece6a,
        ],
    ),
    look(
        "gruvbox",
        "Gruvbox",
        false,
        [
            0x282828, 0x32302f, 0x504945, 0x3c3836, 0xebdbb2, 0xa89984, 0xfe8019, 0x1d2021,
            0xfb4934, 0xb8bb26,
        ],
    ),
    look(
        "monokai",
        "Monokai",
        false,
        [
            0x272822, 0x31322a, 0x494a41, 0x3e3d32, 0xf8f8f2, 0xb6b5a6, 0xf92672, 0x14150f,
            0xfd971f, 0xa6e22e,
        ],
    ),
    look(
        "everforest",
        "Everforest",
        false,
        [
            0x2d353b, 0x343f44, 0x475258, 0x3d484d, 0xd3c6aa, 0x9da9a0, 0xa7c080, 0x2d353b,
            0xe67e80, 0x83c092,
        ],
    ),
    look(
        "kanagawa",
        "Kanagawa",
        false,
        [
            0x1f1f28, 0x2a2a37, 0x363646, 0x2f2f3d, 0xdcd7ba, 0xa9a48f, 0x7e9cd8, 0x1f1f28,
            0xe46876, 0x98bb6c,
        ],
    ),
    look(
        "solarized-light",
        "Solarized Light",
        true,
        [
            0xfdf6e3, 0xfffbf0, 0xe5dcc3, 0xf2ead5, 0x073642, 0x657b83, 0x2076b3, 0xffffff,
            0xdc322f, 0x859900,
        ],
    ),
    look(
        "bubblegum-dark",
        "Bubblegum Dark",
        false,
        [
            0x1a0f16, 0x241722, 0x3d2434, 0x2e1c29, 0xfbe9f3, 0xbd94aa, 0xff5eb0, 0x2a0512,
            0xff8a72, 0x5fd38d,
        ],
    ),
    look(
        "bubblegum-light",
        "Bubblegum Light",
        true,
        [
            0xfff0f7, 0xffffff, 0xf5b8d4, 0xffe3f0, 0x3d0d28, 0x8a5f77, 0xd81b7f, 0xffffff,
            0xb3261e, 0x1f8a4c,
        ],
    ),
    // Black where nothing is, so that an OLED screen turns those pixels off: lines part things.
    look(
        "amoled",
        "AMOLED",
        false,
        [
            0x000000, 0x000000, 0x27272c, 0x1e1e23, 0xf2f2f5, 0xa0a0aa, 0x7c8cff, 0x000000,
            0xff6b6b, 0x3ddc84,
        ],
    ),
    look(
        "midnight",
        "Midnight",
        false,
        [
            0x07090f, 0x0c0f18, 0x1d2335, 0x1a2032, 0xdfe6f5, 0x8f9bb6, 0x5ec8f2, 0x04121a,
            0xff7a85, 0x4fd6a0,
        ],
    ),
    look(
        "moonfly",
        "Moonfly",
        false,
        [
            0x080808, 0x121212, 0x2a2a2a, 0x242424, 0xc6c6c6, 0x949494, 0x80a0ff, 0x080808,
            0xff5454, 0x36c692,
        ],
    ),
    look(
        "ayu-dark",
        "Ayu Dark",
        false,
        [
            0x0b0e14, 0x11151c, 0x232a35, 0x1e242e, 0xd1cec6, 0x8a9199, 0xe6b450, 0x0b0e14,
            0xf07178, 0xaad94c,
        ],
    ),
    look(
        "vesper",
        "Vesper",
        false,
        [
            0x101010, 0x171717, 0x2c2c2c, 0x262626, 0xffffff, 0xa0a0a0, 0xffc799, 0x101010,
            0xff8080, 0x99ffe4,
        ],
    ),
    look(
        "night-owl",
        "Night Owl",
        false,
        [
            0x011627, 0x071f33, 0x173550, 0x153048, 0xd6deeb, 0x89a4bb, 0x82aaff, 0x011627,
            0xef5350, 0x22da6e,
        ],
    ),
];

const fn look(id: &'static str, name: &'static str, light: bool, c: [u32; 10]) -> Look {
    Look {
        id,
        name,
        light,
        base: c[0],
        panel: c[1],
        line: c[2],
        raised: c[3],
        text: c[4],
        dim: c[5],
        accent: c[6],
        on_accent: c[7],
        danger: c[8],
        live: c[9],
    }
}

/// The theme by that id, or koeyo's.
pub fn find(id: &str) -> &'static Look {
    LOOKS.iter().find(|look| look.id == id).unwrap_or(&LOOKS[0])
}

fn color(rgb: u32) -> Color {
    Color::from_argb_encoded(0xff00_0000 | rgb)
}

/// Halfway from one color to another.
fn between(a: u32, b: u32, part: f32) -> Color {
    let channel = |shift: u32| {
        let (a, b) = (((a >> shift) & 0xff) as f32, ((b >> shift) & 0xff) as f32);
        (a + (b - a) * part).round() as u8
    };
    Color::from_rgb_u8(channel(16), channel(8), channel(0))
}

/// What hints are written on: nearly black, unless the window is as dark already.
fn bubble(look: &Look) -> Color {
    let part = |shift: u32, weight: u32| ((look.base >> shift) & 0xff) * weight;
    let brightness = (part(16, 299) + part(8, 587) + part(0, 114)) / 1000;
    match (look.light, brightness) {
        (true, _) => color(0x1f2328),
        (false, 0..15) => color(look.raised),
        (false, _) => color(0x0b0c10),
    }
}

/// A color as how light it is and how far from gray, along two axes: in OKLab, where equal steps
/// look alike.
fn lab(rgb: u32) -> [f32; 3] {
    let linear = |shift: u32| {
        let c = ((rgb >> shift) & 0xff) as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = (linear(16), linear(8), linear(0));
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

/// The color that is, unless screens have none like it.
fn from_lab([light, a, b]: [f32; 3]) -> Option<u32> {
    let l = (light + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
    let m = (light - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
    let s = (light - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
    let linear = [
        4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
        -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
        -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
    ];
    if linear.iter().any(|c| !(-0.002..=1.002).contains(c)) {
        return None;
    }
    let part = |c: f32| {
        let c = c.clamp(0.0, 1.0);
        let c = if c <= 0.003_130_8 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        };
        (c * 255.0).round() as u32
    };
    Some(part(linear[0]) << 16 | part(linear[1]) << 8 | part(linear[2]))
}

/// A color that's so many times as far from gray and as light as before, so that what's written on
/// it can be read as well; or as far as screens go. It may lean toward another first.
fn stronger(rgb: u32, times: f32, lean: [f32; 2]) -> u32 {
    let [light, a, b] = lab(rgb);
    // (Toward the opposite, it would only get weaker.)
    let lean = if a * lean[0] + b * lean[1] < -1e-5 {
        [0.0, 0.0]
    } else {
        lean
    };
    let (a, b) = (a * times + lean[0], b * times + lean[1]);
    let found = (0..=20).rev().find_map(|part| {
        let part = part as f32 / 20.0;
        from_lab([light, a * part, b * part])
    });
    found.unwrap_or(rgb)
}

impl Look {
    /// The theme with its colors this strong, in percent: without any at 0, as it comes at 100.
    /// Stronger than that, what's behind everything takes on some of the accent too.
    pub fn at(&self, percent: u32) -> Self {
        if percent == 100 {
            return self.clone();
        }
        let times = percent as f32 / 100.0;
        let [_, a, b] = lab(self.accent);
        let far = a.hypot(b).max(0.001);
        let lean = (times - 1.0).max(0.0) * 0.022 / far;
        let behind = |rgb| stronger(rgb, times, [a * lean, b * lean]);
        let plain = |rgb| stronger(rgb, times, [0.0, 0.0]);
        // (What's dangerous and who talks stays as it is: that's what their colors say.)
        Self {
            base: behind(self.base),
            panel: behind(self.panel),
            line: behind(self.line),
            raised: behind(self.raised),
            text: plain(self.text),
            dim: plain(self.dim),
            accent: plain(self.accent),
            on_accent: plain(self.on_accent),
            ..self.clone()
        }
    }
}

/// Paints the window so, with colors this strong, in percent.
pub fn apply(window: &AppWindow, look: &Look, percent: u32) {
    window.global::<Hub>().set_intensity(percent as i32);
    let look = &look.at(percent);
    let theme = window.global::<Theme>();
    // All of it changes at once: what fades when it's hovered doesn't now.
    theme.set_changing(true);
    let weak = window.as_weak();
    Timer::single_shot(DRAWN, move || {
        if let Some(window) = weak.upgrade() {
            window.global::<Theme>().set_changing(false);
        }
    });
    theme.set_base(color(look.base));
    theme.set_panel(color(look.panel));
    theme.set_raised(color(look.raised));
    theme.set_line(color(look.line));
    theme.set_text(color(look.text));
    theme.set_dim(color(look.dim));
    // Fainter than dim, toward the background.
    theme.set_faint(between(look.dim, look.base, 0.32));
    theme.set_accent(color(look.accent));
    theme.set_on_accent(color(look.on_accent));
    theme.set_danger(color(look.danger));
    theme.set_live(color(look.live));
    theme.set_mention(if look.light {
        color(0xb7791f)
    } else {
        color(0xf0b232)
    });
    // Lighter than the background, also where panels aren't.
    theme.set_hover(match look.panel == look.base {
        true => color(look.raised).with_alpha(0.5),
        false => color(look.panel).with_alpha(0.7),
    });
    theme.set_bubble(bubble(look));
    theme.set_light(look.light);
    window.set_light_scheme(look.light);
    title_bar(window, look);
    let hub = window.global::<Hub>();
    hub.set_look(LOOKS.iter().position(|l| l.id == look.id).unwrap_or(0) as i32);
}

/// What the theme picker shows.
pub fn rows() -> ModelRc<LookRow> {
    let row = |look: &Look| LookRow {
        name: look.name.into(),
        base: color(look.base),
        panel: color(look.panel),
        raised: color(look.raised),
        accent: color(look.accent),
        text: color(look.text),
    };
    ModelRc::new(VecModel::from(LOOKS.iter().map(row).collect::<Vec<_>>()))
}

/// Windows draws the bar at the top: in the theme's colors, once there's a window.
#[cfg(windows)]
pub fn title_bar(window: &AppWindow, look: &Look) {
    let Ok(handle) = crate::stage::handle(window) else {
        return;
    };
    // Windows wants 0x00bbggrr.
    let bgr = |rgb: u32| COLORREF(((rgb & 0xff) << 16) | (rgb & 0xff00) | ((rgb >> 16) & 0xff));
    let dark: i32 = (!look.light).into();
    let (caption, text) = (bgr(look.panel), bgr(look.text));
    // SAFETY: each points at what lives through the call, of the size given. Older versions
    // of Windows don't know some of these, which is fine.
    unsafe {
        let _ = DwmSetWindowAttribute(
            handle,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            handle,
            DWMWA_CAPTION_COLOR,
            (&raw const caption).cast(),
            size_of::<COLORREF>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            handle,
            DWMWA_TEXT_COLOR,
            (&raw const text).cast(),
            size_of::<COLORREF>() as u32,
        );
    }
}

/// Phones draw what's above a page in its color, and what's behind it shows while it's moved.
#[cfg(target_arch = "wasm32")]
pub fn title_bar(_window: &AppWindow, look: &Look) {
    crate::web::page::set_colors(look.panel, look.base, look.light);
}

/// Linux draws the bar at the top as its own theme has it, or the window does, as on GNOME: light
/// or dark, as the theme is, once there's a window. KDE takes the theme's colors, too.
#[cfg(not(any(windows, target_arch = "wasm32")))]
pub fn title_bar(window: &AppWindow, look: &Look) {
    bar(window, look.light);
}

/// The window was made anew (as Wayland does each time it's shown): the same once more.
#[cfg(target_os = "linux")]
pub fn title_bar_again(window: &AppWindow) {
    bar(window, window.global::<Theme>().get_light());
}

#[cfg(not(any(windows, target_arch = "wasm32")))]
fn bar(window: &AppWindow, light: bool) {
    use slint::winit_030::{WinitWindowAccessor, winit::window::Theme as Bar};
    let bar = if light { Bar::Light } else { Bar::Dark };
    window
        .window()
        .with_winit_window(|window| window.set_theme(Some(bar)));
    #[cfg(target_os = "linux")]
    crate::title::color(window);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_theme_is_found_by_its_id() {
        for look in &LOOKS {
            assert_eq!(find(look.id).name, look.name);
        }
        assert_eq!(find("gone").id, "koeyo");
        let mut ids: Vec<_> = LOOKS.iter().map(|look| look.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), LOOKS.len());
    }

    #[test]
    fn hints_stand_out_from_the_window() {
        for look in &LOOKS {
            assert_ne!(bubble(look), color(look.base), "{}", look.name);
        }
        assert_eq!(bubble(find("koeyo")), color(0x0b0c10));
        assert_eq!(bubble(find("amoled")), color(find("amoled").raised));
    }

    #[test]
    fn colors_get_stronger_and_weaker() {
        let gray = |rgb: u32| {
            let [_, a, b] = lab(rgb);
            a.hypot(b)
        };
        for look in &LOOKS {
            for rgb in [look.base, look.text, look.accent, look.danger] {
                assert_eq!(from_lab(lab(rgb)), Some(rgb), "{}", look.name);
            }
            let (none, strong) = (look.at(0), look.at(200));
            assert_eq!(look.at(100).base, look.base);
            for (as_it_is, none, strong) in [
                (look.base, none.base, strong.base),
                (look.panel, none.panel, strong.panel),
                (look.accent, none.accent, strong.accent),
                (look.text, none.text, strong.text),
            ] {
                assert!(gray(none) < 0.006, "{}: {none:06x}", look.name);
                assert!(
                    gray(strong) >= gray(as_it_is) - 0.004,
                    "{}: {as_it_is:06x} {strong:06x}",
                    look.name
                );
                // As light as ever, so it's as easy to read.
                for other in [none, strong] {
                    assert!(
                        (lab(other)[0] - lab(as_it_is)[0]).abs() < 0.012,
                        "{}: {as_it_is:06x} {other:06x}",
                        look.name
                    );
                }
            }
            assert_eq!((none.danger, strong.live), (look.danger, look.live));
        }
        // Black stays black, for screens that turn it off.
        assert_eq!(find("amoled").at(200).base, 0);
    }

    #[test]
    fn faint_is_between_dim_and_the_background() {
        assert_eq!(
            between(0x000000, 0xffffff, 0.5),
            Color::from_rgb_u8(128, 128, 128)
        );
    }
}
