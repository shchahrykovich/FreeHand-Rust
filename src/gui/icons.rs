//! The Python page's line icons (web/app.js `ICONS`: 24×24 paths, stroked 1.7 wide with round ends), its logo and
//! tagline, and the models' brand icons, drawn as SVG images through egui_extras.

use super::models;
use eframe::egui;
use egui::{Color32, Image, ImageSource, Response, Sense, Ui, Vec2};

/// The paths of web/app.js `ICONS`, for the icons this window uses.
const PATHS: &[(&str, &str)] = &[
    ("more", "M5 12h.01M12 12h.01M19 12h.01"),
    ("send", "M12 19V5M5 12l7-7 7 7"),
    ("moreVertical", "M12 5h.01M12 12h.01M12 19h.01"),
    ("stop", "M8.5 8.5h7v7h-7z"),
    ("close", "M6 6l12 12M18 6L6 18"),
    ("check", "M5 12.5l4.5 4.5L19 7.5"),
    ("plus", "M12 5v14M5 12h14"),
    ("search", "M17.5 11a6.5 6.5 0 1 1-13 0 6.5 6.5 0 0 1 13 0zM20 20l-4.4-4.4"),
    ("chev", "M9 6l6 6-6 6"),
    ("down", "M7 10l5 5 5-5"),
    ("back", "M15 6l-6 6 6 6"),
    (
        "globe",
        concat!(
            "M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18zM3.5 9h17M3.5 15h17",
            "M12 3c2.4 2.5 3.6 5.5 3.6 9s-1.2 6.5-3.6 9c-2.4-2.5-3.6-5.5-3.6-9S9.6 5.5 12 3z",
        ),
    ),
    ("trash", "M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3"),
    ("pencil", "M4 20l4.5-1 10-10a2.1 2.1 0 0 0-3-3l-10 10L4 20zM14 7l3 3"),
    ("copy", "M9 9h10v10H9zM5 15V5h10"),
    (
        "branch",
        concat!(
            "M6 4v10M6 20a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5z",
            "M18 9.5a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5zM18 9.5c0 5-6 4-11 7",
        ),
    ),
    ("pin", "M9 4h6M10 4v5.5L7 13h10l-3-3.5V4M12 13v7"),
    ("side", "M4 5h16v14H4zM9.5 5v14"),
    ("file", "M7 3h7l4 4v14H7zM14 3v4h4"),
    ("folder", "M3 7V5h6l2 2h10v13H3z"),
    ("folderOpen", "M3 20V5h6l2 2h8v3M3 20l3-10h15l-3 10z"),
    ("refresh", "M20 5v5h-5M20 10a8 8 0 1 0-1 7"),
    (
        "gear",
        concat!(
            "M10.2 5.3L10.6 2.9h2.8l.4 2.4L15.5 6l1.9-1.4 2 2L18 8.5l.7 1.7 2.4.4v2.8l-2.4.4-.7 1.7 1.4 1.9-2 2",
            "L15.5 18l-1.7.7-.4 2.4h-2.8l-.4-2.4L8.5 18l-1.9 1.4-2-2L6 15.5l-.7-1.7-2.4-.4v-2.8l2.4-.4.7-1.7",
            "-1.4-1.9 2-2L8.5 6zM15 12a3 3 0 1 1-6 0 3 3 0 0 1 6 0z",
        ),
    ),
    ("activity", "M3 12h4l3-7 4 14 3-7h4"),
    ("wrap", "M4 6h16M4 12h12.5a3 3 0 0 1 0 6H13M15 16l-2 2 2 2M4 18h5"),
    ("checkCircle", "M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18zM8.5 12.5l2.5 2.5 4.5-5"),
    ("alert", "M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18zM12 7.5v5.5M12 16.5h.01"),
];

/// The icon as an SVG image in white, to be tinted; the dots of "more" are drawn heavier, as on the page.
fn svg(name: &str) -> String {
    let d = PATHS.iter().find(|(n, _)| *n == name).map(|(_, d)| *d).unwrap_or("");
    let width = if name.starts_with("more") { "2.6" } else { "1.7" };
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\" width=\"24\" height=\"24\" fill=\"none\" \
         stroke=\"#ffffff\" stroke-width=\"{width}\" stroke-linecap=\"round\" stroke-linejoin=\"round\">\
         <path d=\"{d}\"/></svg>"
    )
}

fn source(uri: String, bytes: Vec<u8>) -> ImageSource<'static> {
    ImageSource::Bytes { uri: uri.into(), bytes: bytes.into() }
}

/// An icon image of *size* points in *color*.
pub fn image(name: &str, size: f32, color: Color32) -> Image<'static> {
    Image::new(source(format!("bytes://icon/{name}.svg"), svg(name).into_bytes()))
        .fit_to_exact_size(Vec2::splat(size))
        .tint(color)
}

/// Draw an icon in a box of its own; the response is a hover/click area of the box.
pub fn icon(ui: &mut Ui, name: &str, size: f32, color: Color32) -> Response {
    ui.add(image(name, size, color).sense(Sense::hover()))
}

/// Paint an icon centered in *rect*.
pub fn paint(ui: &Ui, rect: egui::Rect, name: &str, size: f32, color: Color32) {
    image(name, size, color).paint_at(ui, egui::Rect::from_center_size(rect.center(), Vec2::splat(size)));
}

/// The mark of a finished task in a list, as drawn with a pen (`.say .box.on`), around *center*.
pub fn pen_check(ui: &Ui, center: egui::Pos2, color: Color32) {
    const SVG: &str = concat!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 20 20\" width=\"20\" height=\"20\" fill=\"#ffffff\">",
        "<path d=\"M2 10.6 Q3.1 8.5 4.6 9.8 L7.3 12.65 ",
        "Q11.5 6.9 18.8 3.4 Q12.5 8.8 8.35 15.8 Q7.6 17 6.7 15.9 Z\"/></svg>",
    );
    let size = Vec2::splat(20.0);
    Image::new(source("bytes://pen-check.svg".into(), SVG.into()))
        .fit_to_exact_size(size)
        .tint(color)
        .paint_at(ui, egui::Rect::from_center_size(center, size));
}

/// The Freehand logo of the theme (assets/logo-on-*.svg, the Python page's), *height* points tall.
pub fn logo(dark: bool, height: f32) -> Image<'static> {
    let (uri, bytes): (&str, &'static [u8]) = if dark {
        ("bytes://logo-on-dark.svg", include_bytes!("../../assets/logo-on-dark.svg"))
    } else {
        ("bytes://logo-on-light.svg", include_bytes!("../../assets/logo-on-light.svg"))
    };
    let ratio = 904.75 / 259.78;
    Image::new(ImageSource::Bytes { uri: uri.into(), bytes: bytes.into() })
        .fit_to_exact_size(egui::vec2(height * ratio, height))
}

/// "Give the model a freehand!", in the logo's colours (assets/welcome-tagline.svg).
pub fn tagline(height: f32) -> Image<'static> {
    let bytes: &'static [u8] = include_bytes!("../../assets/welcome-tagline.svg");
    Image::new(ImageSource::Bytes { uri: "bytes://welcome-tagline.svg".into(), bytes: bytes.into() })
        .fit_to_exact_size(egui::vec2(height * 550.0 / 76.0, height))
}

/// A model's brand icon, or None when the bundled index knows none. One-colour marks take *color*.
pub fn model(name: &str, size: f32, color: Color32) -> Option<Image<'static>> {
    let slug = models::icon_for(name);
    let body = models::svg(&slug)?;
    // the LobeHub files are sized "1em" for a page: give them a size the SVG renderer knows
    let body = body.replace("height=\"1em\"", "height=\"24\"").replace("width=\"1em\"", "width=\"24\"");
    let image = |body: String| {
        Image::new(source(format!("bytes://model-icon/{slug}.svg"), body.into_bytes()))
            .fit_to_exact_size(Vec2::splat(size))
    };
    Some(if slug.ends_with("-color") {
        image(body)
    } else {
        image(body.replace("currentColor", "#ffffff")).tint(color)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_the_window_names_has_a_path() {
        for name in [
            "plus",
            "search",
            "folder",
            "folderOpen",
            "gear",
            "side",
            "moreVertical",
            "send",
            "stop",
            "copy",
            "back",
            "alert",
        ] {
            assert!(svg(name).contains("<path d=\"M"), "{name}");
        }
    }
}
