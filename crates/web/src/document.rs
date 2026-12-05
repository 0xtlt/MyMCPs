//! The two pages that are not screens: the error page of a request that
//! failed before or outside Prism, and the page a consent form posted
//! without a script is answered with. Each is a whole document of its own,
//! static apart from the values it escapes, and runs no script.

use crate::assets::asset_url;
use crate::views::icon::{icon_markup, logo_markup};

/// `text` as it may go in HTML text or in a quoted attribute.
pub fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// A page of the centred card: `title` (escaped) in the tab, `extra_head`
/// (markup) in `<head>`, `card` (markup) in the page.
fn card_page(title: &str, extra_head: &str, card: &str) -> String {
    let title = escape(title);
    let favicon = escape(&asset_url("brand/favicon.svg"));
    let touch_icon = escape(&asset_url("brand/apple-touch-icon.png"));
    let stylesheet = escape(&asset_url("css/app.css"));
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head>\
         <meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <meta name=\"robots\" content=\"noindex, nofollow, noarchive, nosnippet\">\
         <meta name=\"googlebot\" content=\"noindex, nofollow, noarchive, nosnippet\">\
         {extra_head}\
         <title>{title} · MyMCPs</title>\
         <link rel=\"icon\" href=\"{favicon}\" type=\"image/svg+xml\">\
         <link rel=\"alternate icon\" href=\"/favicon.png\" type=\"image/png\">\
         <link rel=\"apple-touch-icon\" href=\"{touch_icon}\">\
         <link rel=\"stylesheet\" href=\"{stylesheet}\">\
         </head><body class=\"auth\"><main class=\"auth__main\" id=\"main\">{card}\
         <p class=\"auth__footnote\">Self-hosted · invite-only\
         <span class=\"hide-mobile\"> · no public registration</span></p>\
         </main></body></html>"
    )
}

/// The page of an error: what happened, and the way home. Drawn without the
/// session: an error can happen before it is known, and the page must not
/// depend on what failed.
pub fn error_page(icon: &str, critical: bool, title: &str, description: &str) -> String {
    let tile = if critical {
        "tile tile--round tile--critical"
    } else {
        "tile tile--round"
    };
    let card = format!(
        "<section class=\"auth-card control-lg\" aria-labelledby=\"error-title\">{logo}\
         <span class=\"{tile}\">{icon}</span>\
         <div class=\"auth-card__heading\">\
         <h1 class=\"auth-card__title\" id=\"error-title\">{title}</h1>\
         <p class=\"auth-card__subtitle\">{description}</p></div>\
         <a class=\"button button--primary button--block\" href=\"/\">Go home</a></section>",
        logo = logo_markup(),
        icon = icon_markup(icon, "icon--lg"),
        title = escape(title),
        description = escape(description),
    );
    card_page(title, "", &card)
}

/// What a consent form posted without a script is answered with: a page
/// that sends the browser on to the client, by itself and through a link.
/// The policy of the pages (`form-action 'self'`) stops a form from being
/// answered with a redirect to another site, and it stays that way; the
/// instruction to move on belongs in the head.
pub fn leaving_page(client_name: &str, redirect_host: &str, location: &str) -> String {
    let refresh = format!(
        "<meta http-equiv=\"refresh\" content=\"{}\">",
        escape(&format!("0;url={location}"))
    );
    let card = format!(
        "<section class=\"auth-card control-lg\" aria-labelledby=\"leaving-title\">{logo}\
         <div class=\"auth-card__heading\">\
         <h1 class=\"auth-card__title\" id=\"leaving-title\">Returning to {client}</h1>\
         <p class=\"auth-card__subtitle\">Your answer is on its way to {host}. \
         Continue there if this page does not move on by itself.</p></div>\
         <a class=\"button button--primary button--block\" id=\"oauth-continue\" \
         href=\"{location}\" rel=\"noreferrer\">Continue</a></section>",
        logo = logo_markup(),
        client = escape(client_name),
        host = escape(redirect_host),
        location = escape(location),
    );
    card_page(&format!("Returning to {client_name}"), &refresh, &card)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_what_it_is_given() {
        let page = leaving_page(
            "<script>alert(1)</script>",
            "evil\".example",
            "https://client.example/cb?code=a&state=\"x\"",
        );
        assert!(!page.contains("<script>"));
        assert!(page.contains("Returning to &lt;script&gt;alert(1)&lt;/script&gt;</h1>"));
        assert!(page.contains("evil&quot;.example"));
        assert!(page.contains(
            "href=\"https://client.example/cb?code=a&amp;state=&quot;x&quot;\" rel=\"noreferrer\""
        ));
        assert!(page.contains(
            "<meta http-equiv=\"refresh\" content=\"0;url=https://client.example/cb?code=a&amp;state=&quot;x&quot;\">"
        ));
    }

    #[test]
    fn draws_an_error_card() {
        let page = error_page("search", false, "Page not found", "Nothing here.");
        assert!(page.starts_with("<!DOCTYPE html>"));
        assert!(
            page.contains("<h1 class=\"auth-card__title\" id=\"error-title\">Page not found</h1>")
        );
        assert!(page.contains("<title>Page not found · MyMCPs</title>"));
        assert!(page.contains("class=\"icon icon--lg\""));
        assert!(!page.contains("<script"));
    }
}
