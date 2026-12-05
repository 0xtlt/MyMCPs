//! `/onboarding/import`: an instance that has no account yet is set up from
//! the backup of another one. The file is chosen with the browser's file
//! picker and goes up over the socket, then
//! [`import_file`](crate::routes::backup::import_file) imports it with
//! the checks of the form post: the rate limit, the one import that may
//! run, the size, the password. A plain form post of the file
//! (`POST /onboarding/import`) still works without the client.

use prism::prelude::*;
use prism::{Div, InputEvent, Params, PickFiles, PickedFile};

use crate::live::bridge::Viewer;
use crate::live::chrome::{Look, color, icon_button, link_to, pill, show_flashes};
use crate::live::kit::{self, Need, Refusal};
use mymcps_core::models::User;

const PATH: &str = "/onboarding/import";

pub struct ImportScreen {
    viewer: Option<Viewer>,
    /// The file the browser uploaded, once it is all here.
    file: Option<PickedFile>,
    /// Bytes sent of the file being uploaded, and how many it has.
    uploading: Option<(u64, u64)>,
    password: String,
    show_password: bool,
    refusal: Refusal,
    busy: bool,
}

pub fn build(cx: &mut App, _: &Params) -> Entity<ImportScreen> {
    let viewer = kit::admit(cx, Need::Anyone);
    // Once the instance has an account, the server answers (sign in).
    let set_up = viewer.as_ref().is_some_and(|viewer| {
        viewer
            .block_on(User::setup_complete(&*viewer.state.core.db))
            .unwrap_or(true)
    });
    let viewer = if set_up {
        if kit::is_live(cx) {
            cx.open_url(PATH);
        }
        None
    } else {
        viewer
    };
    // A refused plain post comes back with what was wrong.
    let refusal = Refusal {
        form: cx
            .page_request_context::<Viewer>()
            .map(|viewer| viewer.form.clone())
            .unwrap_or_default(),
        message: None,
    };
    show_flashes(cx);
    cx.new_entity(|_| ImportScreen {
        viewer,
        file: None,
        uploading: None,
        password: String::new(),
        show_password: false,
        refusal,
        busy: false,
    })
}

/// A size as people read it: `12.4 MB`.
fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = "B";
    for next in UNITS {
        if value < 1000. {
            break;
        }
        value /= 1000.;
        unit = next;
    }
    format!("{value:.1} {unit}")
}

impl ImportScreen {
    fn choose(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.uploading.is_some() {
            return;
        }
        // A socket opened before the instance had an account uploads
        // nothing once it has one: the setup is read again, not trusted.
        let Some(viewer) = self.viewer.as_ref() else {
            return;
        };
        let set_up = viewer
            .block_on(User::setup_complete(&*viewer.state.core.db))
            .unwrap_or(true);
        if set_up {
            self.viewer = None;
            self.file = None;
            cx.open_url(PATH);
            cx.notify();
            return;
        }
        let this = cx.entity();
        cx.spawn(async move |screen, cx| {
            let progress = move |upload: &prism::UploadProgress, cx: &mut App| {
                let (sent, total) = (upload.sent, upload.total);
                this.update(cx, |screen: &mut ImportScreen, cx| {
                    screen.uploading = Some((sent, total));
                    cx.notify();
                });
            };
            let picked = cx
                .pick_files_with_progress(PickFiles::new().types([".mymcps"]), progress)
                .await;
            cx.update_entity(&screen, |screen, cx| {
                screen.uploading = None;
                match picked {
                    Ok(mut files) if !files.is_empty() => {
                        screen.file = files.pop();
                        screen.refusal = Refusal::default();
                    }
                    Ok(_) => {}
                    Err(error) => {
                        screen.refusal = Refusal {
                            message: Some(format!("The backup file did not arrive: {error}")),
                            ..Refusal::default()
                        };
                    }
                }
                cx.notify();
            });
        });
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        if self.busy || self.uploading.is_some() {
            return;
        }
        self.busy = true;
        self.refusal = Refusal::default();
        let picked = self
            .file
            .as_ref()
            .and_then(|file| prism::device::local_file(&file.path));
        let password = Some(self.password.clone()).filter(|password| !password.is_empty());
        cx.notify();
        kit::submit(
            cx,
            viewer,
            move |viewer, browser| async move {
                use axum::response::IntoResponse;
                // An instance set up since the screen was drawn takes no
                // backup: the page of the path answers, with its guard.
                let set_up = User::setup_complete(&*viewer.state.core.db)
                    .await
                    .unwrap_or(true);
                if set_up {
                    if let Some(picked) = picked.as_deref() {
                        let _ = tokio::fs::remove_file(picked).await;
                    }
                    return crate::redirect::redirect_to(PATH);
                }
                crate::routes::backup::import_file(
                    &viewer.state,
                    &browser.session,
                    &viewer.client_ip,
                    picked.as_deref(),
                    password,
                )
                .await
                .into_response()
            },
            |screen: &mut Self, refusal| {
                screen.busy = false;
                // The file was read, and deleted: it is chosen again.
                screen.file = None;
                screen.password.clear();
                screen.refusal = refusal;
            },
        );
    }

    fn file_field(&self, cx: &mut Context<Self>) -> Div {
        let status = match (&self.uploading, &self.file) {
            (Some((sent, total)), _) => {
                let percent = if *total == 0 {
                    0
                } else {
                    sent.saturating_mul(100) / total
                };
                format!("Uploading… {percent}%")
            }
            (None, Some(file)) => format!("{} · {}", file.name, size(file.size)),
            (None, None) => "No file chosen".into(),
        };
        let error = self.refusal.form.error("backup").map(str::to_string);
        let control = div()
            .attr("data-field", "backup")
            .flex_row()
            .items_center()
            .gap(12.)
            .min_w(0.)
            .p(6.)
            .rounded(8.)
            .border(1.)
            .border_color(if error.is_some() {
                color::critical()
            } else {
                color::border_control()
            })
            .bg(color::input())
            .child(kit::action(
                pill("Choose file", Look::Secondary, Some("file-text"))
                    .attr("data-action", "choose-backup"),
                self.busy || self.uploading.is_some(),
                cx.listener(|this, _, cx| this.choose(cx)),
            ))
            .child(
                text(status)
                    .attr("data-testid", "backup-file")
                    .flex_1()
                    .min_w(0.)
                    .text_size(13.)
                    .line_height(20.)
                    .truncate()
                    .text_color(if self.file.is_some() {
                        color::text()
                    } else {
                        color::text_secondary()
                    }),
            );
        kit::field(
            "Backup file",
            false,
            control,
            error.as_deref(),
            Some("A .mymcps file exported from the Settings of another instance."),
        )
    }

    fn password_field(&self, cx: &mut Context<Self>) -> Div {
        let error = self.refusal.form.error("password").map(str::to_string);
        let control = div()
            .attr("data-field", "password")
            .flex_row()
            .items_center()
            .gap(4.)
            .min_w(0.)
            .child(
                kit::text_box(self.password.clone(), error.is_some())
                    .secure(!self.show_password)
                    .attr("autocomplete", "off")
                    .accessibility_label("Backup password")
                    .flex_1()
                    .on_input(cx.listener(|this, e: &InputEvent, cx| {
                        this.password = e.value.clone();
                        cx.notify();
                    }))
                    .on_submit(cx.listener(|this, _, cx| this.submit(cx))),
            )
            .child(
                icon_button(
                    if self.show_password { "eye-off" } else { "eye" },
                    if self.show_password {
                        "Hide password"
                    } else {
                        "Show password"
                    },
                )
                .on_click(cx.listener(|this, _, cx| {
                    this.show_password = !this.show_password;
                    cx.notify();
                })),
            );
        kit::field("Backup password", false, control, error.as_deref(), None)
    }
}

impl Render for ImportScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.viewer.is_none() {
            return kit::nothing("Import a backup");
        }
        // What is about no field (another import under way, the upload
        // that failed) goes above them; a field's own error, under it.
        let general = Refusal {
            message: self
                .refusal
                .message
                .clone()
                .or_else(|| self.refusal.form.error("import").map(str::to_string)),
            ..Refusal::default()
        };
        let mut fields = div().flex_col().gap(16.);
        if let Some(banner) = kit::form_banner(&general) {
            fields = fields.child(banner);
        }
        fields = fields
            .child(self.file_field(cx))
            .child(self.password_field(cx));
        let busy = self.busy || self.uploading.is_some();
        let content = div()
            .attr("data-section", "import")
            .flex_col()
            .gap(24.)
            .child(fields)
            .child(
                div()
                    .flex_col()
                    .gap(12.)
                    .child(kit::action(
                        kit::block_button(
                            if self.busy {
                                "Importing…"
                            } else {
                                "Import backup"
                            },
                            Look::Primary,
                            None,
                        )
                        .attr("data-action", "import-backup"),
                        busy,
                        cx.listener(|this, _, cx| this.submit(cx)),
                    ))
                    .child(link_to(
                        kit::block_button("Create a new instance instead", Look::Secondary, None),
                        "/onboarding",
                    )),
            );
        kit::auth_screen(
            "import",
            "Import a backup",
            "Import a backup",
            "Restore the users, MCPs, access tokens, call logs and settings of another MyMCPs instance.",
            content,
            "Self-hosted · first run",
            false,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_a_size_as_people_read_it() {
        assert_eq!(size(512), "512 B");
        assert_eq!(size(12_400_000), "12.4 MB");
        assert_eq!(size(4_000_000_000), "4.0 GB");
    }
}
