//! The setup of an MCP that MyMCPs runs itself (Gmail, Google Ads, Search
//! Console, Strava, iCloud Mail): the steps the admin follows on the
//! provider's site, and what they bring back from it. The steps track how
//! far the setup has come.
//!
//! What is saved of a client secret or a password is never drawn: the form
//! only knows that one is saved, and says it is kept when left blank.

use prism::prelude::*;
use prism::{Div, Handler, InputEvent};

use crate::live::chrome::{Look, Tone, banner, color, icon, link_to, pill};
use crate::live::kit;
use crate::live::mcps_form::{
    Errors, Form, McpFormScreen, chosen_credential, code_box, copy_field, select_box, switch_row,
    text_field,
};
use crate::mcp_view::{
    CredentialChoice, GuideBlock, Inline, McpView, OauthGuide, PasswordGuide, SetupGuide, SignIn,
    builtin_setup_guide,
};

/// What a saved client is listed as: its name and the start of its Client ID.
fn credential_label(credential: &CredentialChoice) -> String {
    let client: String = credential.client_id.chars().take(18).collect();
    let more = if credential.client_id.chars().count() > 18 {
        "…"
    } else {
        ""
    };
    format!("{} · {client}{more}", credential.name)
}

/// A paragraph of a step, with the links to the provider's site.
fn paragraph(parts: &[Inline], size: f32, tone: prism::Color) -> prism::Text {
    let spans: Vec<prism::Span> = parts
        .iter()
        .map(|part| match part {
            Inline::Text(words) => prism::span(*words),
            Inline::Link { href, label } => prism::link(*label, *href),
        })
        .collect();
    prism::rich_text(spans)
        .text_size(size)
        .line_height(size + 7.)
        .text_color(tone)
}

/// What a step says, as its guide writes it.
fn blocks(blocks: Vec<GuideBlock>) -> Div {
    let mut body = div().flex_col().gap(12.).min_w(0.);
    for block in blocks {
        body = body.child(match block {
            GuideBlock::Paragraph(parts) => div().child(paragraph(&parts, 14., color::text())),
            GuideBlock::Note(words) => div().child(
                text(words)
                    .text_size(13.)
                    .line_height(20.)
                    .text_color(color::text_secondary()),
            ),
            GuideBlock::Copy {
                label,
                value,
                copy_label,
            } => copy_field(label, &value, copy_label),
            GuideBlock::AppIcon { url } => div()
                .flex_row()
                .items_center()
                .gap(12.)
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .justify_center()
                        .size(48.)
                        .rounded(12.)
                        .bg(color::surface_tertiary())
                        .child(prism::picture(url.clone()).size(36.).accessibility_hidden()),
                )
                .child(link_to(
                    pill("Download app icon", Look::Secondary, Some("download"))
                        .attr("data-action", "download-app-icon"),
                    &url,
                )),
        });
    }
    body
}

/// One step of the setup: done, the one to do, or one still to come.
fn step(index: usize, active: usize, title: &str, body: Div) -> Div {
    let done = index < active;
    let current = index == active;
    let marker = div()
        .flex_row()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(24.)
        .rounded(999.)
        .border(1.)
        .border_color(if done || current {
            color::brand()
        } else {
            color::border_control()
        })
        .bg(if done {
            color::brand()
        } else {
            color::surface()
        })
        .accessibility_hidden()
        .child(if done {
            div().child(icon("check", 14.).text_color(color::on_brand()))
        } else {
            div().child(
                text((index + 1).to_string())
                    .text_size(12.)
                    .line_height(16.)
                    .medium()
                    .text_color(if current {
                        color::brand()
                    } else {
                        color::text_secondary()
                    }),
            )
        });
    div()
        .attr("data-step", (index + 1).to_string())
        .attr(
            "data-state",
            if done {
                "done"
            } else if current {
                "current"
            } else {
                "upcoming"
            },
        )
        .flex_row()
        .items_start()
        .gap(12.)
        .min_w(0.)
        .child(marker)
        .child(
            div()
                .flex_col()
                .gap(12.)
                .flex_1()
                .min_w(0.)
                .child(
                    text(title.to_string())
                        // The mark says it is done; a screen reader says it.
                        .when(done, |title_| {
                            title_.accessibility_label(format!("Done: {title}"))
                        })
                        .heading(3)
                        .text_size(14.)
                        .line_height(24.)
                        .semibold()
                        .text_color(color::text()),
                )
                .child(body),
        )
}

fn steps(provider: &str, steps: Vec<Div>) -> Div {
    let mut list = div()
        .attr("data-section", "setup-steps")
        .accessibility_label(format!("{provider} setup"))
        .flex_col()
        .gap(24.)
        .min_w(0.);
    for step in steps {
        list = list.child(step);
    }
    list
}

fn bind(
    cx: &mut Context<McpFormScreen>,
    set: impl Fn(&mut Form, String) + 'static,
) -> Handler<InputEvent> {
    McpFormScreen::bind(cx, set)
}

/// The Client ID and Client Secret of a client the form adds.
fn client_fields(
    screen: &McpFormScreen,
    oauth: &OauthGuide,
    errors: &Errors,
    saved_secret: bool,
    cx: &mut Context<McpFormScreen>,
) -> Div {
    let form = screen.form();
    let secret_error = errors.take("oauthClientSecret");
    let shown = form.show_client_secret;
    div()
        .flex_col()
        .gap(16.)
        .min_w(0.)
        .child(
            text(oauth.credentials_hint)
                .text_size(13.)
                .line_height(20.)
                .text_color(color::text_secondary()),
        )
        .child(text_field(
            "oauthClientId",
            "Client ID",
            false,
            code_box(
                &form.values.oauth_client_id,
                errors.refuses("oauthClientId"),
            )
            .placeholder(oauth.client_id_placeholder)
            .on_input(bind(cx, |form, value| form.values.oauth_client_id = value)),
            errors.take("oauthClientId"),
            None,
        ))
        .child(
            kit::field(
                if saved_secret {
                    "Client Secret (leave blank to keep)"
                } else {
                    "Client Secret"
                },
                saved_secret,
                crate::live::mcps_form::secret_box(
                    &form.oauth_client_secret,
                    secret_error.is_some(),
                    shown,
                    "Client secret",
                    bind(cx, |form, value| form.oauth_client_secret = value),
                    cx.listener(|this, _, cx| {
                        this.edit(cx, |form| {
                            form.show_client_secret = !form.show_client_secret
                        })
                    }),
                ),
                secret_error.as_deref(),
                Some("Encrypted at rest and only sent to the provider."),
            )
            .attr("data-field", "oauthClientSecret"),
        )
}

/// The OAuth client of a provider whose clients the team shares: one of
/// its saved clients, or a new one.
fn shared_client_fields(
    screen: &McpFormScreen,
    oauth: &OauthGuide,
    errors: &Errors,
    cx: &mut Context<McpFormScreen>,
) -> Div {
    let saved = screen.credentials().to_vec();
    let form = screen.form();
    let chosen = chosen_credential(&form.values, &saved);
    let adding = chosen == "new" || saved.is_empty();
    let new_client = div()
        .flex_col()
        .gap(16.)
        .min_w(0.)
        .child(text_field(
            "credentialName",
            "Name",
            true,
            kit::text_box(
                form.values.credential_name.clone(),
                errors.refuses("credentialName"),
            )
            .placeholder("Google Cloud")
            .on_input(bind(cx, |form, value| form.values.credential_name = value)),
            errors.take("credentialName"),
            Some("What the Credentials page calls this client.".into()),
        ))
        .child(client_fields(screen, oauth, errors, false, cx));
    if saved.is_empty() {
        return new_client;
    }
    let mut menu = Menu::titled("OAuth client");
    let mut label = "Add another OAuth client".to_string();
    for credential in &saved {
        let id = credential.id.to_string();
        if id == chosen {
            label = credential_label(credential);
        }
        let set = id.clone();
        menu = menu.item(
            MenuItem::new(credential_label(credential))
                .checked(id == chosen)
                .on_select(cx.listener(move |this, _, cx| {
                    let set = set.clone();
                    this.edit(cx, |form| form.values.oauth_credential_id = set)
                })),
        );
    }
    menu = menu.item(
        MenuItem::new("Add another OAuth client")
            .checked(adding)
            .on_select(cx.listener(|this, _, cx| {
                this.edit(cx, |form| form.values.oauth_credential_id = "new".into())
            })),
    );
    let error = errors.take("oauthCredentialId");
    let select = kit::field(
        "OAuth client",
        false,
        select_box("OAuth client", label, error.is_some(), menu),
        error.as_deref(),
        None,
    )
    .attr("data-field", "oauthCredentialId")
    .child(
        prism::rich_text([
            prism::span("Saved on the "),
            prism::link("Credentials", "/credentials"),
            prism::span(" page, where a change applies to every MCP that uses it."),
        ])
        .text_size(12.)
        .line_height(16.)
        .text_color(color::text_secondary()),
    );
    let mut fields = div().flex_col().gap(16.).min_w(0.).child(select);
    if adding {
        fields = fields.child(new_client);
    }
    fields
}

fn oauth_steps(
    screen: &McpFormScreen,
    guide: &SetupGuide,
    oauth: &OauthGuide,
    errors: &Errors,
    saved: Option<&McpView>,
    cx: &mut Context<McpFormScreen>,
) -> Div {
    let connected = saved.is_some_and(McpView::is_connected);
    let saved_secret = saved.is_some_and(|mcp| mcp.has_oauth_client_secret);
    let active = if connected {
        3
    } else if saved_secret {
        2
    } else if oauth.shares_credentials && !screen.credentials().is_empty() {
        1
    } else {
        0
    };
    let provider = guide.provider;
    let application = match screen.public_app() {
        Some(public_app) => blocks((oauth.create_application)(public_app)),
        None => banner(
            Tone::Warning,
            "Set APP_URL first",
            Some(format!(
                "{provider} sends you back to this instance after you approve access. Set APP_URL to its public HTTPS origin and redeploy to see the values to enter."
            )),
        ),
    };
    let mut credentials = if oauth.shares_credentials {
        shared_client_fields(screen, oauth, errors, cx)
    } else {
        client_fields(screen, oauth, errors, saved_secret, cx)
    };
    let values = &screen.form().values;
    for setting in oauth.settings {
        let field = format!("builtinSettings.{}", setting.key);
        let key = setting.key;
        let mut control = code_box(
            values
                .builtin_settings
                .get(setting.key)
                .map_or("", String::as_str),
            errors.refuses(&field),
        )
        .on_input(bind(cx, move |form, value| {
            form.values.builtin_settings.insert(key.to_string(), value);
        }));
        if let Some(placeholder) = setting.placeholder {
            control = control.placeholder(placeholder);
        }
        credentials = credentials.child(text_field(
            &field,
            setting.label,
            setting.optional,
            control,
            errors.take(&field),
            Some(setting.description.to_string()),
        ));
    }
    let applies = if oauth.write_applies_on_save {
        "It applies as soon as you save."
    } else {
        "Turning it on applies the next time you connect or re-authorize."
    };
    let connect = div()
        .flex_col()
        .gap(12.)
        .min_w(0.)
        .child(
            text(if connected {
                format!("Connected. {}", oauth.read_access)
            } else {
                format!(
                    "Once this MCP is saved, select Connect and approve access on {provider}. {}",
                    oauth.read_access
                )
            })
            .text_size(13.)
            .line_height(20.)
            .text_color(color::text_secondary()),
        )
        .child(switch_row(
            "builtinWriteEnabled",
            "Allow write access",
            &format!("{} {applies}", oauth.write_access),
            values.builtin_write_enabled,
            cx.listener(|this, _, cx| {
                this.edit(cx, |form| {
                    form.values.builtin_write_enabled = !form.values.builtin_write_enabled
                })
            }),
        ));
    steps(
        provider,
        vec![
            step(
                0,
                active,
                &oauth.create_application_label.map_or_else(
                    || format!("Create a {provider} API application"),
                    str::to_string,
                ),
                application,
            ),
            step(
                1,
                active,
                oauth
                    .credentials_label
                    .unwrap_or("Paste its Client ID and Client Secret"),
                credentials,
            ),
            step(
                2,
                active,
                &format!("Connect your {provider} account"),
                connect,
            ),
        ],
    )
}

/// A box to tick, with what it allows (`.choice`).
fn permission(
    key: &'static str,
    label: &str,
    description: &str,
    on: bool,
    cx: &mut Context<McpFormScreen>,
) -> Div {
    div()
        .attr("data-permission", key)
        .flex_row()
        .items_start()
        .gap(10.)
        .min_w(0.)
        .cursor(prism::Cursor::Pointer)
        .accessibility_role(prism::Role::Checkbox)
        .accessibility_label(label.to_string())
        .accessibility_checked(on)
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .mt(2.)
                .size(16.)
                .rounded(4.)
                .border(1.)
                .border_color(if on {
                    color::brand()
                } else {
                    color::border_control()
                })
                .bg(if on { color::brand() } else { color::surface() })
                .accessibility_hidden()
                .when(on, |box_| {
                    box_.child(icon("check", 12.).text_color(color::on_brand()))
                }),
        )
        .child(
            div()
                .flex_col()
                .gap(2.)
                .flex_1()
                .min_w(0.)
                .accessibility_hidden()
                .child(
                    text(label.to_string())
                        .text_size(13.)
                        .line_height(20.)
                        .medium()
                        .text_color(color::text()),
                )
                .child(
                    text(description.to_string())
                        .text_size(12.)
                        .line_height(16.)
                        .text_color(color::text_secondary()),
                ),
        )
        .on_click(cx.listener(move |this, _, cx| {
            this.edit(cx, |form| {
                let permissions = &mut form.values.builtin_permissions;
                if let Some(at) = permissions.iter().position(|allowed| allowed == key) {
                    permissions.remove(at);
                } else {
                    permissions.push(key.to_string());
                }
            })
        }))
}

fn password_steps(
    screen: &McpFormScreen,
    guide: &SetupGuide,
    password: &PasswordGuide,
    errors: &Errors,
    saved: Option<&McpView>,
    cx: &mut Context<McpFormScreen>,
) -> Div {
    let connected = saved.is_some_and(McpView::is_connected);
    let saved_password = saved.is_some_and(|mcp| mcp.has_builtin_password);
    let active = if connected {
        3
    } else if saved_password {
        1
    } else {
        0
    };
    let provider = guide.provider;
    let form = screen.form();
    let values = &form.values;
    let password_error = errors.take("builtinPassword");
    let mut password_box = code_box(&values.builtin_password, password_error.is_some())
        .secure(!form.show_client_secret)
        .accessibility_label(password.password_label)
        .flex_1()
        .on_input(bind(cx, |form, value| form.values.builtin_password = value));
    if !saved_password {
        password_box = password_box.placeholder(password.password_placeholder);
    }
    let shown = form.show_client_secret;
    let sign_in = div()
        .flex_col()
        .gap(16.)
        .min_w(0.)
        .child(text_field(
            "builtinUsername",
            password.username_label,
            false,
            code_box(&values.builtin_username, errors.refuses("builtinUsername"))
                .placeholder(password.username_placeholder)
                .keyboard(prism::Keyboard::Email)
                .on_input(bind(cx, |form, value| form.values.builtin_username = value)),
            errors.take("builtinUsername"),
            Some(password.username_hint.to_string()),
        ))
        .child(
            kit::field(
                &if saved_password {
                    format!("{} (leave blank to keep)", password.password_label)
                } else {
                    password.password_label.to_string()
                },
                saved_password,
                div()
                    .flex_row()
                    .items_center()
                    .gap(4.)
                    .min_w(0.)
                    .child(password_box.attr("autocomplete", "off"))
                    .child(
                        crate::live::chrome::icon_button(
                            if shown { "eye-off" } else { "eye" },
                            if shown {
                                "Hide password"
                            } else {
                                "Show password"
                            },
                        )
                        .on_click(cx.listener(|this, _, cx| {
                            this.edit(cx, |form| {
                                form.show_client_secret = !form.show_client_secret
                            })
                        })),
                    ),
                password_error.as_deref(),
                Some("Encrypted at rest and only sent to the provider's mail servers."),
            )
            .attr("data-field", "builtinPassword"),
        )
        .child(text_field(
            "builtinAliases",
            password.aliases_label,
            true,
            code_box(&values.builtin_aliases, errors.refuses("builtinAliases"))
                .placeholder(password.aliases_placeholder)
                .on_input(bind(cx, |form, value| form.values.builtin_aliases = value)),
            errors.take("builtinAliases"),
            Some(password.aliases_hint.to_string()),
        ));
    let mut choices = div()
        .attr("data-fieldset", "builtinPermissions")
        .accessibility_label("Choose what agents can do")
        .flex_col()
        .gap(12.)
        .min_w(0.);
    for guide in password.permissions {
        let on = values
            .builtin_permissions
            .iter()
            .any(|allowed| allowed == guide.key);
        choices = choices.child(permission(
            guide.key,
            guide.label,
            guide.description,
            on,
            cx,
        ));
    }
    let mut permissions = div()
        .flex_col()
        .gap(12.)
        .min_w(0.)
        .child(
            text(if connected {
                format!("Connected. {}", password.permissions_hint)
            } else {
                format!(
                    "Saving this MCP signs in to {provider} to check the password. {}",
                    password.permissions_hint
                )
            })
            .text_size(13.)
            .line_height(20.)
            .text_color(color::text_secondary()),
        )
        .child(choices);
    if let Some(message) = errors.take("builtinPermissions") {
        permissions = permissions.child(banner(
            Tone::Critical,
            message,
            Some("Without a permission, agents would get no tool from this MCP.".into()),
        ));
    }
    steps(
        provider,
        vec![
            step(
                0,
                active,
                password.create_password_label,
                blocks((password.create_password)()),
            ),
            step(1, active, "Enter your address and the password", sign_in),
            step(2, active, "Choose what agents can do", permissions),
        ],
    )
}

/// The fields of a built-in MCP: the steps of its setup.
pub(crate) fn fields(
    screen: &McpFormScreen,
    errors: &Errors,
    saved: Option<&McpView>,
    cx: &mut Context<McpFormScreen>,
) -> Div {
    let key = screen.form().values.builtin_key.clone();
    match builtin_setup_guide(Some(&key)) {
        None => banner(
            Tone::Critical,
            "Unknown built-in MCP",
            Some("This version of MyMCPs does not include this built-in MCP.".into()),
        ),
        Some(guide) => match &guide.sign_in {
            SignIn::Oauth(oauth) => oauth_steps(screen, guide, oauth, errors, saved, cx),
            SignIn::Password(password) => {
                password_steps(screen, guide, password, errors, saved, cx)
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_a_saved_client_by_its_name_and_the_start_of_its_id() {
        let credential = CredentialChoice {
            id: 1,
            name: "Google Cloud".into(),
            client_id: "1234567890-abcdefghijk.apps.googleusercontent.com".into(),
            provider: "google".into(),
        };
        assert_eq!(
            credential_label(&credential),
            "Google Cloud · 1234567890-abcdefg…"
        );
        let short = CredentialChoice {
            client_id: "123".into(),
            ..credential
        };
        assert_eq!(credential_label(&short), "Google Cloud · 123");
    }
}
