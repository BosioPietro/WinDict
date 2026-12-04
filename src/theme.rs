//! Colors that follow the Windows light/dark setting and accent color,
//! or the colors of a contrast theme while one is on.

use windows::core::{w, PCWSTR};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};
use windows::UI::Color;
use windows::UI::ViewManagement::{UIColorType, UISettings};

use crate::config::ThemeMode;
use crate::win;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Theme {
    pub dark: bool,
    pub transparency: bool,
    pub accent: Color,
    /// The contrast theme's colors, while one is on.
    pub contrast: Option<Contrast>,
}

/// A contrast theme's colors, as Windows has them: everything is drawn
/// solid in these, whatever the app's own theme.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Contrast {
    pub back: Color,
    pub text: Color,
    pub link: Color,
    pub gray: Color,
    /// What's chosen, and the text on it.
    pub chosen: Color,
    pub chosen_text: Color,
}

impl Contrast {
    fn current() -> Option<Contrast> {
        let mut hc = HIGHCONTRASTW {
            cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        let on = unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                hc.cbSize,
                Some(&mut hc as *mut _ as *mut _),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        }
        .is_ok()
            && hc.dwFlags.contains(HCF_HIGHCONTRASTON);
        let color = |index| {
            let c = unsafe { GetSysColor(index) };
            rgb(c as u8, (c >> 8) as u8, (c >> 16) as u8)
        };
        on.then(|| Contrast {
            back: color(COLOR_WINDOW),
            text: color(COLOR_WINDOWTEXT),
            link: color(COLOR_HOTLIGHT),
            gray: color(COLOR_GRAYTEXT),
            chosen: color(COLOR_HIGHLIGHT),
            chosen_text: color(COLOR_HIGHLIGHTTEXT),
        })
    }
}

impl Theme {
    pub fn current(mode: ThemeMode) -> Theme {
        if let Some(c) = Contrast::current() {
            let (r, g, b) = (c.back.R as u32, c.back.G as u32, c.back.B as u32);
            return Theme {
                dark: 299 * r + 587 * g + 114 * b < 128_000,
                transparency: false,
                accent: c.chosen,
                contrast: Some(c),
            };
        }
        let dark = match mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => read_personalize_dword(w!("AppsUseLightTheme")) == Some(0),
        };
        let transparency = read_personalize_dword(w!("EnableTransparency")) != Some(0);
        let fallback = if dark {
            rgb(0x99, 0xEB, 0xFF)
        } else {
            rgb(0x00, 0x5F, 0xB8)
        };
        let accent = UISettings::new()
            .and_then(|s| {
                s.GetColorValue(if dark {
                    UIColorType::AccentLight2
                } else {
                    UIColorType::AccentDark1
                })
            })
            .unwrap_or(fallback);
        Theme {
            dark,
            transparency,
            accent,
            contrast: None,
        }
    }

    /// The theme to draw on the accent in: white ink or black, whichever
    /// stands out more on the accent itself, or a contrast theme's colors
    /// for what's chosen.
    pub fn on_accent(&self) -> Theme {
        let white = contrast_ratio(rgb(0xFF, 0xFF, 0xFF), self.accent);
        let black = contrast_ratio(rgb(0x00, 0x00, 0x00), self.accent);
        Theme {
            dark: white > black,
            contrast: self.contrast.map(|c| Contrast {
                text: c.chosen_text,
                ..c
            }),
            ..*self
        }
    }

    /// Color laid over the blurred backdrop.
    pub fn tint(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.back;
        }
        match (self.dark, self.transparency) {
            (true, true) => argb(0xB8, 0x20, 0x20, 0x20),
            (true, false) => rgb(0x2B, 0x2B, 0x2B),
            (false, true) => argb(0xC4, 0xF6, 0xF6, 0xF6),
            (false, false) => rgb(0xF6, 0xF6, 0xF6),
        }
    }

    pub fn border(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.text;
        }
        if self.dark {
            argb(0x26, 0xFF, 0xFF, 0xFF)
        } else {
            argb(0x1A, 0x00, 0x00, 0x00)
        }
    }

    /// The soft fill behind whatever is under the pointer.
    pub fn highlight(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.see_through(c.text, FADED);
        }
        if self.dark {
            argb(0x17, 0xFF, 0xFF, 0xFF)
        } else {
            argb(0x0F, 0x00, 0x00, 0x00)
        }
    }

    /// Behind selected text: the accent, or the contrast theme's color for
    /// what's chosen, faint enough to read the text through.
    pub fn selection(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.see_through(c.chosen, SELECTED);
        }
        Color {
            A: SELECTED,
            ..self.accent
        }
    }

    /// Laid over the tint where something sits on the card: lighter in
    /// light mode, darker in dark mode.
    pub fn badge_shade(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.back;
        }
        if self.dark {
            argb(0x33, 0x00, 0x00, 0x00)
        } else {
            argb(0x80, 0xFF, 0xFF, 0xFF)
        }
    }

    /// The ring around what the keyboard is on, as on Windows 11 controls.
    pub fn focus(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.text;
        }
        if self.dark {
            rgb(0xFF, 0xFF, 0xFF)
        } else {
            argb(0xE4, 0x00, 0x00, 0x00)
        }
    }

    /// The search field's background, as on a focused Windows 11 text box.
    pub fn field(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.back;
        }
        if self.dark {
            argb(0xB3, 0x1E, 0x1E, 0x1E)
        } else {
            rgb(0xFF, 0xFF, 0xFF)
        }
    }

    /// The list a language is picked from: solid, as it covers what's
    /// under it, a step up from the card in dark mode, as a flyout is.
    pub fn list(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.back;
        }
        if self.dark {
            rgb(0x2C, 0x2C, 0x2C)
        } else {
            rgb(0xFF, 0xFF, 0xFF)
        }
    }

    /// A group of settings, a step up from the card it's on.
    pub fn group(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.back;
        }
        if self.dark {
            argb(0x0D, 0xFF, 0xFF, 0xFF)
        } else {
            argb(0xB3, 0xFF, 0xFF, 0xFF)
        }
    }

    pub fn group_stroke(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.text;
        }
        if self.dark {
            argb(0x33, 0x00, 0x00, 0x00)
        } else {
            argb(0x12, 0x00, 0x00, 0x00)
        }
    }

    /// The line between two settings in a group.
    pub fn separator(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.gray;
        }
        if self.dark {
            argb(0x15, 0xFF, 0xFF, 0xFF)
        } else {
            argb(0x0F, 0x00, 0x00, 0x00)
        }
    }

    /// The scrollbar's thumb.
    pub fn thumb(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.text;
        }
        if self.dark {
            argb(0x60, 0xFF, 0xFF, 0xFF)
        } else {
            argb(0x50, 0x00, 0x00, 0x00)
        }
    }

    /// The line between groups of commands in the tray menu.
    pub fn menu_separator(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.gray;
        }
        if self.dark {
            argb(0x24, 0xFF, 0xFF, 0xFF)
        } else {
            argb(0x1A, 0x00, 0x00, 0x00)
        }
    }

    /// A button's face, as on Windows 11 controls.
    pub fn control(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.back;
        }
        if self.dark {
            argb(0x0F, 0xFF, 0xFF, 0xFF)
        } else {
            argb(0xB3, 0xFF, 0xFF, 0xFF)
        }
    }

    pub fn control_stroke(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.text;
        }
        if self.dark {
            argb(0x12, 0xFF, 0xFF, 0xFF)
        } else {
            argb(0x17, 0x00, 0x00, 0x00)
        }
    }

    /// The groove behind a switch that's off, or a choice of options.
    pub fn sunken(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.back;
        }
        if self.dark {
            argb(0x1F, 0x00, 0x00, 0x00)
        } else {
            argb(0x0A, 0x00, 0x00, 0x00)
        }
    }

    /// The chosen one of a choice of options, raised out of the groove.
    pub fn raised(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.see_through(c.text, FADED);
        }
        if self.dark {
            argb(0x1F, 0xFF, 0xFF, 0xFF)
        } else {
            rgb(0xFF, 0xFF, 0xFF)
        }
    }

    /// The outline of a switch that's off.
    pub fn strong_stroke(&self) -> Color {
        if let Some(c) = self.contrast {
            return c.text;
        }
        if self.dark {
            argb(0x8B, 0xFF, 0xFF, 0xFF)
        } else {
            argb(0x72, 0x00, 0x00, 0x00)
        }
    }

    /// A switch's knob, off and on.
    pub fn knob(&self, on: bool) -> Color {
        if let Some(c) = self.contrast {
            return if on { c.chosen_text } else { c.text };
        }
        match (on, self.dark) {
            (false, true) => argb(0xC5, 0xFF, 0xFF, 0xFF),
            (false, false) => argb(0x9E, 0x00, 0x00, 0x00),
            (true, true) => rgb(0x00, 0x00, 0x00),
            (true, false) => rgb(0xFF, 0xFF, 0xFF),
        }
    }

    pub fn shadow_opacity(&self) -> f32 {
        if self.contrast.is_some() {
            return 0.0;
        }
        if self.dark {
            0.55
        } else {
            0.22
        }
    }

    pub fn text(&self) -> D2D1_COLOR_F {
        if let Some(c) = self.contrast {
            return to_d2d(c.text);
        }
        self.ink(if self.dark { 0.96 } else { 0.90 })
    }

    pub fn text_secondary(&self) -> D2D1_COLOR_F {
        if let Some(c) = self.contrast {
            return to_d2d(c.text);
        }
        self.ink(if self.dark { 0.68 } else { 0.62 })
    }

    pub fn text_tertiary(&self) -> D2D1_COLOR_F {
        if let Some(c) = self.contrast {
            return to_d2d(c.gray);
        }
        self.ink(if self.dark { 0.46 } else { 0.45 })
    }

    pub fn divider(&self) -> D2D1_COLOR_F {
        if let Some(c) = self.contrast {
            return to_d2d(c.gray);
        }
        self.ink(if self.dark { 0.09 } else { 0.08 })
    }

    /// The edge around a language's flag, so its white parts don't melt
    /// into the card.
    pub fn flag_edge(&self) -> D2D1_COLOR_F {
        if let Some(c) = self.contrast {
            return to_d2d(c.text);
        }
        self.ink(if self.dark { 0.16 } else { 0.28 })
    }

    /// The cap behind a key's name.
    pub fn key(&self) -> D2D1_COLOR_F {
        if let Some(c) = self.contrast {
            return to_d2d(c.see_through(c.text, FADED));
        }
        self.ink(if self.dark { 0.08 } else { 0.05 })
    }

    pub fn accent_d2d(&self) -> D2D1_COLOR_F {
        if let Some(c) = self.contrast {
            return to_d2d(c.link);
        }
        to_d2d(self.accent)
    }

    /// Text that says something went wrong.
    pub fn critical(&self) -> D2D1_COLOR_F {
        if let Some(c) = self.contrast {
            return to_d2d(c.text);
        }
        to_d2d(if self.dark {
            rgb(0xFF, 0x99, 0xA4)
        } else {
            rgb(0xC4, 0x2B, 0x1C)
        })
    }

    fn ink(&self, a: f32) -> D2D1_COLOR_F {
        let v = if self.dark { 1.0 } else { 0.0 };
        D2D1_COLOR_F {
            r: v,
            g: v,
            b: v,
            a,
        }
    }
}

/// How opaque a contrast theme's text color is at most as a fill behind
/// text: under what's pointed at, a chosen option or a key's name.
const FADED: u8 = 0x40;
/// How opaque the selection is at most.
const SELECTED: u8 = 0x66;
/// How opaque a contrast theme's fill stays at least, so it still shows.
const FAINTEST: u8 = 0x1A;
/// The contrast text keeps on a contrast theme's fills: WCAG's AAA.
const TEXT_CONTRAST: f32 = 7.0;

impl Contrast {
    /// `fill`, at most `most` opaque and only as opaque as lets the text
    /// keep its contrast on it, laid over the window's color.
    fn see_through(&self, fill: Color, most: u8) -> Color {
        let reads = |a: u8| {
            let under = over(Color { A: a, ..fill }, self.back);
            contrast_ratio(self.text, under) >= TEXT_CONTRAST
        };
        let a = (FAINTEST..=most).rev().find(|&a| reads(a));
        Color {
            A: a.unwrap_or(FAINTEST.min(most)),
            ..fill
        }
    }
}

/// `top` laid over the solid `under`, as the compositor blends them.
fn over(top: Color, under: Color) -> Color {
    let a = top.A as f32 / 255.0;
    let mix = |t: u8, u: u8| (t as f32 * a + u as f32 * (1.0 - a)).round() as u8;
    rgb(
        mix(top.R, under.R),
        mix(top.G, under.G),
        mix(top.B, under.B),
    )
}

/// How bright `c` looks, from 0 for black to 1 for white, as WCAG has it.
fn luminance(c: Color) -> f32 {
    let linear = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(c.R) + 0.7152 * linear(c.G) + 0.0722 * linear(c.B)
}

/// How far apart `a` and `b` stand, from 1 for the same to 21 for black
/// on white, as WCAG has it.
fn contrast_ratio(a: Color, b: Color) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

pub fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        A: 0xFF,
        R: r,
        G: g,
        B: b,
    }
}

pub fn argb(a: u8, r: u8, g: u8, b: u8) -> Color {
    Color {
        A: a,
        R: r,
        G: g,
        B: b,
    }
}

pub fn to_d2d(c: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.R as f32 / 255.0,
        g: c.G as f32 / 255.0,
        b: c.B as f32 / 255.0,
        a: c.A as f32 / 255.0,
    }
}

/// The number `name` is set to in the Personalize key, if it's set.
fn read_personalize_dword(name: PCWSTR) -> Option<u32> {
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    win::reg_dword(HKEY_CURRENT_USER, key, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(dark: bool, accent: Color) -> Theme {
        Theme {
            dark,
            transparency: true,
            accent,
            contrast: None,
        }
    }

    /// Windows' Dusk contrast theme: white text on a slate that's not
    /// quite black, so a strong fill behind the text would wash it out.
    fn dusk() -> Contrast {
        Contrast {
            back: rgb(0x2D, 0x32, 0x36),
            text: rgb(0xFF, 0xFF, 0xFF),
            link: rgb(0x70, 0xEB, 0xDE),
            gray: rgb(0xA6, 0xA6, 0xA6),
            chosen: rgb(0xA1, 0xBF, 0xDE),
            chosen_text: rgb(0x21, 0x2D, 0x3B),
        }
    }

    fn black_on_white() -> Contrast {
        Contrast {
            back: rgb(0xFF, 0xFF, 0xFF),
            text: rgb(0x00, 0x00, 0x00),
            link: rgb(0x00, 0x00, 0x9F),
            gray: rgb(0x60, 0x00, 0x00),
            chosen: rgb(0x37, 0x00, 0x6E),
            chosen_text: rgb(0xFF, 0xFF, 0xFF),
        }
    }

    fn contrast_theme(c: Contrast) -> Theme {
        Theme {
            dark: luminance(c.back) < 0.18,
            transparency: false,
            accent: c.chosen,
            contrast: Some(c),
        }
    }

    #[test]
    fn contrast_ratio_spans_wcag_range() {
        let (white, black) = (rgb(0xFF, 0xFF, 0xFF), rgb(0, 0, 0));
        assert!((contrast_ratio(white, black) - 21.0).abs() < 0.01);
        assert!((contrast_ratio(black, white) - 21.0).abs() < 0.01);
        assert!((contrast_ratio(white, white) - 1.0).abs() < 0.001);
    }

    #[test]
    fn default_accents_keep_their_ink() {
        // Windows' own accents: dark blue in light mode, light blue in dark.
        assert!(theme(false, rgb(0x00, 0x5F, 0xB8)).on_accent().dark);
        assert!(!theme(true, rgb(0x99, 0xEB, 0xFF)).on_accent().dark);
    }

    #[test]
    fn bright_accent_takes_black_ink_in_light_mode() {
        for accent in [
            rgb(0xFF, 0xE1, 0x00),
            rgb(0x9A, 0xFF, 0x00),
            rgb(0x00, 0xE5, 0xFF),
        ] {
            let ink = theme(false, accent).on_accent();
            assert!(!ink.dark, "{accent:?}");
        }
    }

    #[test]
    fn dark_accent_takes_white_ink_in_dark_mode() {
        for accent in [rgb(0x10, 0x1E, 0x5A), rgb(0x5A, 0x00, 0x2A)] {
            let ink = theme(true, accent).on_accent();
            assert!(ink.dark, "{accent:?}");
        }
    }

    #[test]
    fn on_accent_in_contrast_theme_writes_in_chosen_text() {
        let c = dusk();
        let ink = contrast_theme(c).on_accent();
        assert_eq!(ink.contrast.map(|c| c.text), Some(c.chosen_text));
    }

    #[test]
    fn contrast_fills_keep_text_readable() {
        for c in [dusk(), black_on_white()] {
            let t = contrast_theme(c);
            let key = t.key();
            let channel = |v: f32| (v * 255.0).round() as u8;
            let key = argb(
                channel(key.a),
                channel(key.r),
                channel(key.g),
                channel(key.b),
            );
            for fill in [t.highlight(), t.raised(), key, t.selection()] {
                assert!(fill.A >= FAINTEST, "{fill:?} doesn't show");
                let under = over(fill, c.back);
                let ratio = contrast_ratio(c.text, under);
                assert!(ratio >= TEXT_CONTRAST, "{fill:?}: {ratio}");
            }
        }
    }

    #[test]
    fn contrast_fills_stay_strong_where_text_allows() {
        let t = contrast_theme(black_on_white());
        assert_eq!(t.highlight().A, FADED);
        assert_eq!(t.raised().A, FADED);
        // Dusk's text would wash out under the full fill: it's thinned.
        assert!(contrast_theme(dusk()).highlight().A < FADED);
    }

    #[test]
    fn selection_outside_contrast_theme_is_unchanged() {
        let accent = rgb(0x00, 0x5F, 0xB8);
        assert_eq!(
            theme(false, accent).selection(),
            Color { A: 0x66, ..accent }
        );
    }
}
