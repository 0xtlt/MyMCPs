//! The page that sets an instance up from the backup of another one. Its
//! form carries a file, read by the server field by field as it arrives,
//! and works without a script: it stays a page the server draws.

use maud::{Markup, html};

use crate::forms::FormState;
use crate::views::icon::{icon, logo};
use crate::views::shell::{PageContext, auth_page};

/// The first error of a form, above its fields.
fn form_banner(form: &FormState) -> Markup {
    html! {
        @if let Some(message) = form.first_error() {
            div class="banner banner--critical" role="alert" {
                (icon("circle-x"))
                div class="banner__content" { p class="banner__title" { (message) } }
            }
        }
    }
}

/// A password field with its show/hide button. Its value is never rendered.
fn password_field(form: &FormState, id: &str, name: &str, label: &str, autofocus: bool) -> Markup {
    let error = form.error(name);
    let error_id = format!("{id}-error");
    html! {
        div class="field" {
            label class="field__label" for=(id) { (label) }
            div class="input-group" {
                input class="input-group__control" id=(id) name=(name) type="password" autocomplete="off"
                    autofocus[autofocus] aria-invalid=[error.map(|_| "true")] aria-describedby=[error.map(|_| error_id.as_str())];
                button type="button" class="input-group__action" data-password-toggle=(format!("#{id}")) aria-pressed="false"
                    aria-label="Show password" data-label-pressed="Hide password" { (icon("eye")) (icon("eye-off")) }
            }
            @if let Some(message) = error { p class="field__error" id=(error_id) { (message) } }
        }
    }
}

/// `GET /onboarding/import`. The form carries a file, and works without
/// the page's script.
pub fn import_page(context: &PageContext, form: &FormState) -> Markup {
    let file_error = form.error("backup");
    // After a refusal, the field to correct takes the focus.
    let password_refused = file_error.is_none() && form.error("password").is_some();
    let content = html! {
        section class="auth-card control-lg" aria-labelledby="import-title" {
            (logo())
            div class="auth-card__heading" {
                h1 class="auth-card__title" id="import-title" { "Import a backup" }
                p class="auth-card__subtitle" { "Restore the users, MCPs, access tokens, call logs and settings of another MyMCPs instance." }
            }
            form class="form" method="post" action="/onboarding/import" enctype="multipart/form-data" {
                // First: the file is not read before the token was.
                (context.csrf_field())
                div class="stack" {
                    (form_banner(form))
                    div class="field" {
                        label class="field__label" for="backup" { "Backup file" }
                        input class="input" id="backup" name="backup" type="file" accept=".mymcps" required
                            aria-invalid=[file_error.map(|_| "true")] aria-describedby=[file_error.map(|_| "backup-error")];
                        @if let Some(message) = file_error { p class="field__error" id="backup-error" { (message) } }
                    }
                    (password_field(form, "password", "password", "Backup password", password_refused))
                }
                div class="stack gap-300" {
                    button type="submit" class="button button--primary button--block" data-busy-label="Importing…" { "Import backup" }
                    a class="button button--block" href="/onboarding" { "Create a new instance instead" }
                }
            }
        }
    };
    auth_page(context, "Import a backup", content)
}
