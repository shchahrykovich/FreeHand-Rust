//! The Python window's look: its colours (web/app.css, `:root` and the dark theme), the system font, and the sizes
//! of its controls, applied to egui.

use eframe::egui;
use egui::epaint::text::VariationCoords;
use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Shadow, Stroke, TextStyle, Theme,
    ThemePreference,
};
use std::sync::Arc;

/// The CSS variables of web/app.css, by name.
#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color32,
    pub side: Color32,
    pub raised: Color32,
    pub ink: Color32,
    pub soft: Color32,
    pub muted: Color32,
    /// The lightest grey words may have (4.5:1 on `bg` and `side`).
    pub faint: Color32,
    /// Lighter still, for lines and dots, never for words.
    pub edge: Color32,
    pub hair: Color32,
    pub hover: Color32,
    pub press: Color32,
    pub violet: Color32,
    pub pink: Color32,
    pub red: Color32,
    /// What is switched on (`--accent`), and the track of a switch that is off (`--fill-strong`).
    pub accent: Color32,
    pub fill_strong: Color32,
    pub ok: Color32,
    pub amber: Color32,
    pub codebg: Color32,
    pub select: Color32,
    /// `color-mix(in srgb, var(--ink) 6.5%, transparent)`: the tint behind code in a sentence.
    pub code_tint: Color32,
    pub keyword: Color32,
    pub string: Color32,
    pub number: Color32,
    pub function: Color32,
    pub kind: Color32,
    pub dark: bool,
}

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(r, g, b, (a * 255.0).round() as u8)
}

pub fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            bg: hex(0x0f0f11),
            side: hex(0x141417),
            raised: hex(0x18181c),
            ink: hex(0xededef),
            soft: hex(0xc9c9cf),
            muted: hex(0xa4a4ad),
            faint: hex(0x84848f),
            edge: hex(0x6b6b75),
            hair: hex(0x27272d),
            hover: rgba(255, 255, 255, 0.06),
            press: rgba(255, 255, 255, 0.1),
            violet: hex(0xa48bff),
            pink: hex(0xff6f9f),
            red: hex(0xf87171),
            accent: hex(0x4f8cff),
            fill_strong: rgba(255, 255, 255, 0.12),
            ok: hex(0x4ade80),
            amber: hex(0xeab308),
            codebg: hex(0x151518),
            select: rgba(164, 139, 255, 0.28),
            code_tint: rgba(237, 237, 239, 0.065),
            keyword: hex(0xe5a0cb),
            string: hex(0x8bc7a3),
            number: hex(0xd7b87a),
            function: hex(0xbaa7ed),
            kind: hex(0x89bddd),
            dark,
        }
    } else {
        Palette {
            bg: hex(0xffffff),
            side: hex(0xf7f7f8),
            raised: hex(0xffffff),
            ink: hex(0x18181b),
            soft: hex(0x3f3f46),
            muted: hex(0x5c5c65),
            faint: hex(0x6e6e77),
            edge: hex(0xa1a1aa),
            hair: hex(0xe4e4e7),
            hover: rgba(24, 24, 27, 0.05),
            press: rgba(24, 24, 27, 0.09),
            violet: hex(0x6b3ff2),
            pink: hex(0xd92a5e),
            red: hex(0xdc2626),
            accent: hex(0x2f6fed),
            fill_strong: rgba(24, 24, 27, 0.09),
            ok: hex(0x16803c),
            amber: hex(0xa16207),
            codebg: hex(0xf6f6f7),
            select: rgba(107, 63, 242, 0.18),
            code_tint: rgba(24, 24, 27, 0.065),
            keyword: hex(0xa33b75),
            string: hex(0x26734d),
            number: hex(0x956218),
            function: hex(0x6550ad),
            kind: hex(0x28618b),
            dark,
        }
    }
}

pub fn pal(ui: &egui::Ui) -> Palette {
    palette(ui.visuals().dark_mode)
}

/// The logo's colours, in order (the CSS `--spectrum`).
pub const SPECTRUM: [Color32; 8] = [
    hex(0xffc42e),
    hex(0xff8a2a),
    hex(0xff4a4a),
    hex(0xff4d8d),
    hex(0xd43dd0),
    hex(0x7a4dff),
    hex(0x3a78ff),
    hex(0x22c3f3),
];

/// Every size of type is one of these (`--text-xs` to `--text-xl`) and so is every corner (`--radius-s` for a row in a
/// list, `m` for a control, `l` for a card or menu, `xl` for a window).
pub const XS: f32 = 11.0;
pub const S: f32 = 12.0;
pub const M: f32 = 13.0;
pub const L: f32 = 14.0;
pub const XL: f32 = 16.0;
pub const RADIUS_S: u8 = 6;
pub const RADIUS_M: u8 = 8;
pub const RADIUS_L: u8 = 12;
pub const RADIUS_XL: u8 = 16;

/// Font weights beyond the regular one, as egui font families: the CSS uses 500 and 600.
pub fn medium() -> FontFamily {
    FontFamily::Name("medium".into())
}

pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

pub fn font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn font_medium(size: f32) -> FontId {
    FontId::new(size, medium())
}

pub fn font_semibold(size: f32) -> FontId {
    FontId::new(size, semibold())
}

pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

/// The system font, as the page's `-apple-system` and `ui-monospace`: SF Pro at the text optical size, at the
/// weights the CSS uses, and SF Mono. Without those files the named weights are egui's own font.
pub fn install_fonts(ctx: &egui::Context) {
    let read = |p: &str| std::fs::read(p).ok().map(Arc::new);
    let weight = |bytes: &Arc<Vec<u8>>, w: f32, text: bool| {
        let mut data = FontData::from_blob(bytes.clone(), 0);
        let mut coords = VariationCoords::new([("wght", w)]);
        if text {
            coords.push("opsz", 17.0);
        }
        data.tweak.coords = coords;
        Arc::new(data)
    };
    let mut defs = FontDefinitions::default();
    let proportional = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let monospace = defs.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    let sans = read("/System/Library/Fonts/SFNS.ttf");
    for (name, family, w) in
        [("sf-400", FontFamily::Proportional, 400.0), ("sf-500", medium(), 500.0), ("sf-600", semibold(), 600.0)]
    {
        let mut list = proportional.clone();
        if let Some(bytes) = &sans {
            defs.font_data.insert(name.into(), weight(bytes, w, true));
            list.insert(0, name.into());
        }
        defs.families.insert(family, list);
    }
    if let Some(bytes) = read("/System/Library/Fonts/SFNSMono.ttf") {
        defs.font_data.insert("sf-mono".into(), weight(&bytes, 400.0, false));
        defs.families.insert(FontFamily::Monospace, [vec!["sf-mono".to_string()], monospace].concat());
    }
    ctx.set_fonts(defs);
}

/// Sizes and colours of the controls, for both themes; *choice* is the `web_theme` setting.
pub fn apply(ctx: &egui::Context, choice: &str) {
    ctx.set_theme(match choice {
        "light" => ThemePreference::Light,
        "system" => ThemePreference::System,
        _ => ThemePreference::Dark,
    });
    for theme in [Theme::Dark, Theme::Light] {
        let p = palette(theme == Theme::Dark);
        ctx.style_mut_of(theme, |s| style(s, &p));
    }
}

fn style(s: &mut egui::Style, p: &Palette) {
    s.text_styles.insert(TextStyle::Body, font(L));
    s.text_styles.insert(TextStyle::Button, font(M));
    s.text_styles.insert(TextStyle::Small, font(S));
    s.text_styles.insert(TextStyle::Heading, font_semibold(XL));
    s.text_styles.insert(TextStyle::Monospace, mono(S));
    s.spacing.item_spacing = egui::vec2(8.0, 4.0);
    s.spacing.button_padding = egui::vec2(12.0, 6.0);
    s.spacing.interact_size.y = 28.0;
    s.spacing.menu_margin = egui::Margin::same(5);
    s.spacing.window_margin = egui::Margin::same(20);
    s.spacing.scroll.bar_width = 6.0;
    s.spacing.scroll.floating = true;
    let v = &mut s.visuals;
    v.dark_mode = p.dark;
    v.override_text_color = None;
    v.panel_fill = p.bg;
    v.window_fill = p.raised;
    v.extreme_bg_color = p.raised;
    v.text_edit_bg_color = Some(p.raised);
    v.faint_bg_color = p.side;
    v.hyperlink_color = p.violet;
    v.warn_fg_color = p.amber;
    v.error_fg_color = p.red;
    v.selection.bg_fill = p.select;
    v.selection.stroke = Stroke::new(1.0, p.ink);
    v.window_stroke = Stroke::new(1.0, p.hair);
    v.window_corner_radius = CornerRadius::same(RADIUS_XL);
    v.menu_corner_radius = CornerRadius::same(RADIUS_L);
    let shadow = Color32::from_black_alpha(if p.dark { 115 } else { 20 });
    v.window_shadow = Shadow { offset: [0, 10], blur: 30, spread: 0, color: shadow };
    v.popup_shadow = Shadow { offset: [0, 8], blur: 24, spread: 0, color: shadow };
    v.text_cursor.stroke = Stroke::new(1.5, p.ink);
    v.indent_has_left_vline = false;
    let r = CornerRadius::same(RADIUS_M);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.bg;
    w.noninteractive.weak_bg_fill = p.bg;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.hair);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.ink);
    w.noninteractive.corner_radius = r;
    w.inactive.bg_fill = p.raised;
    w.inactive.weak_bg_fill = p.raised;
    w.inactive.bg_stroke = Stroke::new(1.0, p.hair);
    w.inactive.fg_stroke = Stroke::new(1.0, p.ink);
    w.inactive.corner_radius = r;
    w.inactive.expansion = 0.0;
    w.hovered.bg_fill = p.hover;
    w.hovered.weak_bg_fill = p.hover;
    w.hovered.bg_stroke = Stroke::new(1.0, p.hair);
    w.hovered.fg_stroke = Stroke::new(1.0, p.ink);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;
    w.active.bg_fill = p.press;
    w.active.weak_bg_fill = p.press;
    w.active.bg_stroke = Stroke::new(1.0, p.muted);
    w.active.fg_stroke = Stroke::new(1.0, p.ink);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;
    w.open = w.active;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contrast(a: Color32, b: Color32) -> f32 {
        let light = |c: Color32| {
            let c = egui::Rgba::from(c); // linear, as the WCAG formula wants it
            0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b() + 0.05
        };
        (light(a) / light(b)).max(light(b) / light(a))
    }

    #[test]
    fn every_grey_for_words_can_be_read() {
        for dark in [false, true] {
            let p = palette(dark);
            for ground in [p.bg, p.side] {
                for (name, words) in [("soft", p.soft), ("muted", p.muted), ("faint", p.faint)] {
                    let ratio = contrast(words, ground);
                    assert!(ratio >= 4.5, "{name} (dark: {dark}): {ratio}");
                }
            }
        }
    }

    #[test]
    fn every_size_of_type_and_every_corner_is_of_the_scale() {
        let literal = regex::Regex::new(
            r"(?:theme::(?:font|font_medium|font_semibold|mono)|CornerRadius::same)\(\d|Look \{ size: \d",
        );
        let literal = literal.unwrap();
        for (name, text) in [
            ("mod.rs", include_str!("mod.rs")),
            ("view.rs", include_str!("view.rs")),
            ("questions.rs", include_str!("questions.rs")),
            ("md.rs", include_str!("md.rs")),
        ] {
            let found: Vec<&str> = text.lines().filter(|l| literal.is_match(l)).collect();
            assert!(found.is_empty(), "{name}: use a size of theme.rs: {found:?}");
        }
    }
}
