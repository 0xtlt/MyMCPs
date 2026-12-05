//! The icons and the logo, as SVG documents the screens draw as pictures.

use std::collections::HashMap;
use std::sync::LazyLock;

use crate::assets::{asset_names, asset_text};

/// What is between `<svg ...>` and `</svg>` in each icon file, by icon name.
/// Brand marks are under `brands/<name>`.
static ICONS: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    asset_names()
        .filter_map(|path| {
            let name = path
                .strip_prefix("icons/")?
                .strip_suffix(".svg")?
                .to_string();
            let svg = asset_text(&path)?;
            let start = svg.find('>')? + 1;
            let end = svg.rfind("</svg>")?;
            Some((name, svg[start..end].trim().to_string()))
        })
        .collect()
});

/// The whole SVG document of `icons/<name>.svg`, for the live screens, which
/// draw it as a picture. Outline icons are drawn with the 1.5px stroke of the
/// pages at 16px; brand marks keep their own colours.
pub fn icon_document(name: &str) -> Option<String> {
    let paths = ICONS.get(name)?;
    Some(if name.starts_with("brands/") {
        asset_text(&format!("icons/{name}.svg")).unwrap_or_default()
    } else {
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" viewBox=\"0 0 24 24\" \
             fill=\"none\" stroke=\"currentColor\" stroke-width=\"2.25\" stroke-linecap=\"round\" \
             stroke-linejoin=\"round\">{paths}</svg>"
        )
    })
}

/// The logo mark on the dark frame, as a document for the live screens:
/// the tile in `tile`, the letter in `letter`.
pub fn logo_document(tile: &str, letter: &str) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"28\" height=\"28\" viewBox=\"0 0 28 28\">\
         <path d=\"{LOGO_TILE}\" fill=\"{tile}\"/><path d=\"{}\" fill=\"{letter}\"/></svg>",
        LOGO_LETTER.as_str()
    )
}

/// Whether `icons/<name>.svg` exists.
pub fn has_icon(name: &str) -> bool {
    ICONS.contains_key(name)
}

const LOGO_TILE: &str = "M0 8C0 3.58172 3.58172 0 8 0H20C24.4183 0 28 3.58172 28 8V20C28 24.4183 24.4183 28 20 28H8C3.58172 28 0 24.4183 0 20V8Z";

/// The second path of `brand/logo-mark.svg`: the letter on the tile.
static LOGO_LETTER: LazyLock<String> = LazyLock::new(|| {
    asset_text("brand/logo-mark.svg")
        .and_then(|svg| {
            let second = svg.match_indices("<path d=\"").nth(1)?.0 + "<path d=\"".len();
            let end = svg[second..].find('"')? + second;
            Some(svg[second..end].to_string())
        })
        .unwrap_or_default()
});

/// The logo with its wordmark on a light surface, inlined in a static
/// page ([`crate::document`]): the classes of `app.css` colour it.
pub fn logo_markup() -> String {
    format!(
        "<span class=\"logo\"><svg class=\"logo__mark\" viewBox=\"0 0 28 28\" aria-hidden=\"true\">\
         <path class=\"logo__tile\" d=\"{LOGO_TILE}\"></path>\
         <path class=\"logo__letter\" d=\"{}\"></path></svg>\
         <span class=\"logo__wordmark\">MyMCPs</span></span>",
        LOGO_LETTER.as_str()
    )
}

/// The icon `icons/<name>.svg` inlined in a static page, with the classes
/// `icon` and `modifiers`; an unknown name draws nothing. `modifiers` is
/// written as given: only constant class names go there.
pub fn icon_markup(name: &str, modifiers: &str) -> String {
    let Some(paths) = ICONS.get(name) else {
        tracing::warn!(icon = name, "Unknown icon");
        return String::new();
    };
    format!(
        "<svg class=\"icon {modifiers}\" viewBox=\"0 0 24 24\" aria-hidden=\"true\">{paths}</svg>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inlines_the_paths_of_an_icon() {
        let house = icon_markup("house", "icon--lg");
        assert!(house.starts_with(
            "<svg class=\"icon icon--lg\" viewBox=\"0 0 24 24\" aria-hidden=\"true\"><path d=\"M15 21v-8"
        ));
        assert!(!house.contains("xmlns"));
        assert_eq!(icon_markup("no-such-icon", ""), "");
        assert!(has_icon("plug") && !has_icon("../css/app"));
        assert!(icon_document("house").is_some_and(|svg| svg.contains("xmlns")));
    }

    #[test]
    fn draws_the_logo_from_the_brand_file() {
        let logo = logo_markup();
        assert!(logo.contains("class=\"logo__letter\" d=\"M7 8.36501"));
        assert!(logo.contains("MyMCPs"));
        assert!(logo_document("#000", "#fff").contains("M7 8.36501"));
    }
}
