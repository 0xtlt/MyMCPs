//! `/team`: the team someone works in (its name, its members, its invites
//! and, for an owner, the way to delete it); `/teams/new`, the same screen
//! with the dialog that creates a team open; and `/users`, the accounts of
//! the instance for those who run it, with `/users/{id}/super-admin`,
//! `/protection` and `/delete`, the same screen with the dialog of that
//! account open. Each change goes through the handler of its route: `PATCH
//! /team`, `DELETE /team`, `POST /teams`, `PATCH` and `DELETE
//! /members/{id}`, `POST /invites`, `DELETE /invites/{id}`, `PATCH
//! /users/{id}/super-admin`, `DELETE /users/{id}/protection` and `DELETE
//! /users/{id}`.

use axum::extract::{OriginalUri, Path, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use http::HeaderMap;
use mymcps_core::models::{Invite, Membership, TeamRole, User};
use prism::prelude::*;
use prism::{Alert, Div, InputEvent, Menu, MenuItem, Params};
use serde_json::{Value, json};

use crate::auth::{Auth, CurrentTeam, CurrentUser};
use crate::error::AppError;
use crate::forms::FormState;
use crate::input::Input;
use crate::live::bridge::{Answer, Viewer};
use crate::live::chrome::{
    Look, Tone, app_screen, badge, banner, card, card_header, color, empty_state, icon_button,
    link_pill, page_header, pill, plain_badge, run_handler, show_flashes,
};
use crate::live::kit::{
    self, Need, PASSWORD_HELP, Refusal, Right, action, critical_pill, critical_text_pill,
    detail_row, dialog_frame, dialog_frame_with, field, form_banner, modal, password_field,
    text_box, text_field,
};
use crate::redirect::redirect_to;
use crate::routes::invites::CREATED_INVITE_KEY;
use crate::routes::teams::{
    CREATE_FORM, INVITE_FORM, MemberRow, REFUSED_FORM_KEY, TEAM_FORM, UserDialog, UserRow,
    find_account, mcp_count, members_of, own_account_refusal, user_rows, visible_invites,
};
use crate::session::Session;
use crate::state::AppState;
use crate::views::grouped;

/// What a control that needs the public address says while there is none.
const NO_APP_URL: &str = "Set APP_URL to enable public links";

// --- Shared pieces ---------------------------------------------------------------

fn role_name(role: TeamRole) -> &'static str {
    match role {
        TeamRole::Owner => "Owner",
        TeamRole::Admin => "Admin",
        TeamRole::Member => "Member",
    }
}

fn has_name(user: &User) -> bool {
    user.full_name
        .as_deref()
        .is_some_and(|name| !name.is_empty())
}

/// The title of a column, as the pages write it (`.table th`).
fn heading(title: &str) -> prism::Column {
    column(
        text(title)
            .text_size(12.)
            .line_height(16.)
            .medium()
            .text_color(color::text_secondary()),
    )
}

fn cell_text(value: impl Into<String>) -> prism::Text {
    text(value)
        .w_full()
        .text_size(13.)
        .line_height(20.)
        .truncate()
        .tooltip_when_truncated()
}

/// Someone in a row (`.cell-media`): their initials, their name, their
/// email under it when they have a name.
fn person(user: &User) -> Div {
    div()
        .flex_row()
        .items_center()
        .gap(12.)
        .w_full()
        .min_w(0.)
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .size(32.)
                .rounded(999.)
                .bg(color::chip_active())
                .accessibility_hidden()
                .child(
                    text(user.initials())
                        .text_size(12.)
                        .line_height(16.)
                        .medium()
                        .text_color(color::text_chip_active()),
                ),
        )
        .child(
            div()
                .flex_col()
                .flex_1()
                .min_w(0.)
                .child(
                    cell_text(user.display_name().to_string())
                        .medium()
                        .text_color(color::text()),
                )
                .when(has_name(user), |stack| {
                    stack.child(
                        cell_text(user.email.clone())
                            .text_size(12.)
                            .line_height(16.)
                            .text_color(color::text_secondary()),
                    )
                }),
        )
}

/// The cell of a row that is the viewer's own.
fn you() -> Div {
    div().flex_row().justify_end().child(
        text("You")
            .text_size(13.)
            .line_height(20.)
            .text_color(color::text_tertiary()),
    )
}

fn table_card(name: &str, title: &str, subtitle: String, table: prism::Table) -> Div {
    card()
        .attr("data-section", name.to_string())
        .child(card_header(title, Some(subtitle)))
        .child(
            scroll_x().child(
                div()
                    .attr("data-table", name.to_string())
                    .w_full()
                    .child(table),
            ),
        )
}

// --- `/team` and `/teams/new` ------------------------------------------------------

/// What the Team screen reads of the instance.
#[derive(Clone)]
struct TeamData {
    membership: Membership,
    /// In the order they joined.
    members: Vec<MemberRow>,
    /// Newest first. Empty for a member, who does not invite.
    invites: Vec<Invite>,
    mcps: i64,
}

fn read_team(viewer: &Viewer) -> Result<TeamData, String> {
    let membership = viewer.team().cloned().ok_or("No team")?;
    let current = CurrentTeam(membership.clone());
    viewer.block_on(async {
        let failed = |_| "The team could not be read".to_string();
        Ok(TeamData {
            members: members_of(&viewer.state, current.id())
                .await
                .map_err(failed)?,
            invites: visible_invites(&viewer.state, &current)
                .await
                .map_err(failed)?,
            mcps: mcp_count(&viewer.state, current.id())
                .await
                .map_err(failed)?,
            membership,
        })
    })
}

#[derive(Clone)]
enum TeamDialog {
    CreateInvite,
    /// The link of the invite just made, shown once.
    InviteCreated(Invite, String),
    CreateTeam,
}

impl TeamDialog {
    fn name(&self) -> &'static str {
        match self {
            Self::CreateInvite => "create-invite",
            Self::InviteCreated(..) => "invite-created",
            Self::CreateTeam => "create-team",
        }
    }
}

pub struct TeamScreen {
    viewer: Option<Viewer>,
    data: Option<TeamData>,
    error: Option<String>,
    path: &'static str,
    /// The General form.
    name: String,
    description: String,
    general: Refusal,
    general_busy: bool,
    open: Option<TeamDialog>,
    /// The fields of the open dialog.
    value: String,
    detail: String,
    role: TeamRole,
    refusal: Refusal,
    busy: bool,
}

pub fn team(cx: &mut App, _: &Params) -> Entity<TeamScreen> {
    build_team(cx, "/team", false)
}

pub fn new_team(cx: &mut App, _: &Params) -> Entity<TeamScreen> {
    build_team(cx, "/teams/new", true)
}

fn build_team(cx: &mut App, path: &'static str, creating: bool) -> Entity<TeamScreen> {
    let viewer = kit::admit(cx, Need::SignedIn);
    let (data, error) = match viewer.as_ref().map(read_team) {
        Some(Ok(data)) => (Some(data), None),
        Some(Err(error)) => (None, Some(error)),
        None => (None, None),
    };
    let flashed = kit::page_flashed(cx);
    let form = |name: &str| kit::page_form(&flashed, REFUSED_FORM_KEY, name);
    let general_form = form(TEAM_FORM);
    let invite_form = form(INVITE_FORM);
    let create_form = form(CREATE_FORM);
    let admin = data
        .as_ref()
        .is_some_and(|data| data.membership.role.is_admin());
    let created = flashed
        .get(CREATED_INVITE_KEY)
        .and_then(Value::as_i64)
        .and_then(|id| {
            let data = data.as_ref()?;
            let invite = data.invites.iter().find(|invite| invite.id == id)?;
            let url = invite_url(viewer.as_ref()?, invite)?;
            invite.is_usable().then(|| (invite.clone(), url))
        });
    let (open, refusal) = if creating || create_form.has_errors() {
        (Some(TeamDialog::CreateTeam), create_form)
    } else if admin && invite_form.has_errors() {
        (Some(TeamDialog::CreateInvite), invite_form)
    } else if let Some((invite, url)) = created.clone() {
        (
            Some(TeamDialog::InviteCreated(invite, url)),
            FormState::default(),
        )
    } else {
        (None, FormState::default())
    };
    let (value, detail, role) = match &open {
        Some(TeamDialog::CreateTeam) => (
            refusal.old("name"),
            refusal.old("description"),
            TeamRole::Member,
        ),
        Some(TeamDialog::CreateInvite) => (
            refusal.old("email"),
            String::new(),
            role_of(&refusal.old("role")),
        ),
        _ => (String::new(), String::new(), TeamRole::Member),
    };
    let (name, description) = match &data {
        Some(_) if general_form.has_errors() => {
            (general_form.old("name"), general_form.old("description"))
        }
        Some(data) => (
            data.membership.team.name.clone(),
            data.membership.team.description.clone().unwrap_or_default(),
        ),
        None => (String::new(), String::new()),
    };
    // What a dialog of the screen already says is not said again in a toast.
    if !refusal.has_errors() && !general_form.has_errors() && created.is_none() {
        show_flashes(cx);
    }
    cx.new_entity(|_| TeamScreen {
        viewer,
        data,
        error,
        path,
        name,
        description,
        general: Refusal {
            form: general_form,
            message: None,
        },
        general_busy: false,
        open,
        value,
        detail,
        role,
        refusal: Refusal {
            form: refusal,
            message: None,
        },
        busy: false,
    })
}

fn role_of(value: &str) -> TeamRole {
    TeamRole::ALL
        .iter()
        .copied()
        .find(|role| role.as_str() == value)
        .unwrap_or_default()
}

/// The address of an invite link, when `APP_URL` is set.
fn invite_url(viewer: &Viewer, invite: &Invite) -> Option<String> {
    viewer
        .page
        .app_url
        .as_ref()
        .map(|app_url| format!("{app_url}/invite/{}", invite.token))
}

impl TeamScreen {
    fn open(&mut self, dialog: TeamDialog) {
        self.open = Some(dialog);
        self.value.clear();
        self.detail.clear();
        self.role = TeamRole::Member;
        self.refusal = Refusal::default();
        self.busy = false;
    }

    fn close(&mut self) {
        if !self.busy {
            self.open = None;
        }
    }

    fn refused(&mut self, refusal: Refusal) {
        self.busy = false;
        self.refusal = refusal;
    }

    /// The roles the viewer may give, the lowest first.
    fn grantable(&self) -> Vec<TeamRole> {
        let actor = self
            .data
            .as_ref()
            .map_or(TeamRole::Member, |data| data.membership.role);
        TeamRole::ALL
            .iter()
            .copied()
            .filter(|role| actor.may_grant(*role))
            .collect()
    }

    fn save_general(&mut self, cx: &mut Context<Self>) {
        let (Some(viewer), Some(data)) = (self.viewer.clone(), self.data.clone()) else {
            return;
        };
        if self.general_busy || !data.membership.role.is_admin() {
            return;
        }
        self.general_busy = true;
        self.general = Refusal::default();
        let input = kit::input([
            ("name", json!(self.name)),
            ("description", json!(self.description)),
        ]);
        kit::submit(
            cx,
            viewer,
            move |viewer, browser| async move {
                let membership = match kit::team_right(&viewer, &browser, Right::TeamAdmin).await {
                    Ok(membership) => membership,
                    Err(refused) => return *refused,
                };
                crate::routes::teams::update(
                    State(viewer.state.clone()),
                    browser.session,
                    CurrentTeam(membership),
                    HeaderMap::new(),
                    Input(input),
                )
                .await
                .into_response()
            },
            |screen: &mut Self, refusal| {
                screen.general_busy = false;
                screen.general = refusal;
            },
        );
    }

    /// Sends the form of the open dialog.
    fn send(&mut self, cx: &mut Context<Self>) {
        let (Some(viewer), Some(data), Some(dialog)) =
            (self.viewer.clone(), self.data.clone(), self.open.clone())
        else {
            return;
        };
        if viewer.user().is_none() {
            return;
        }
        if self.busy {
            return;
        }
        self.busy = true;
        self.refusal = Refusal::default();
        match dialog {
            TeamDialog::CreateTeam => {
                let input = kit::input([
                    ("name", json!(self.value)),
                    ("description", json!(self.detail)),
                ]);
                kit::submit(
                    cx,
                    viewer,
                    move |viewer, browser| async move {
                        let Some(user) = viewer.user().cloned() else {
                            return kit::signed_out();
                        };
                        crate::routes::teams::store(
                            State(viewer.state.clone()),
                            browser.session,
                            CurrentUser(user),
                            HeaderMap::new(),
                            Input(input),
                        )
                        .await
                        .into_response()
                    },
                    Self::refused,
                );
            }
            TeamDialog::CreateInvite if !data.membership.role.is_admin() => {
                self.busy = false;
            }
            TeamDialog::CreateInvite => {
                let input = kit::input([
                    ("email", json!(self.value.trim())),
                    ("role", json!(self.role.as_str())),
                ]);
                kit::submit(
                    cx,
                    viewer,
                    move |viewer, browser| async move {
                        let Some(user) = viewer.user().cloned() else {
                            return kit::signed_out();
                        };
                        let membership =
                            match kit::team_right(&viewer, &browser, Right::TeamAdmin).await {
                                Ok(membership) => membership,
                                Err(refused) => return *refused,
                            };
                        crate::routes::invites::store(
                            State(viewer.state.clone()),
                            browser.session,
                            CurrentUser(user),
                            CurrentTeam(membership),
                            OriginalUri("/invites".parse().unwrap_or_default()),
                            HeaderMap::new(),
                            Input(input),
                        )
                        .await
                        .into_response()
                    },
                    Self::refused,
                );
            }
            TeamDialog::InviteCreated(..) => {
                self.busy = false;
                self.open = None;
            }
        }
    }

    /// Gives a member another role: `PATCH /members/{id}`.
    fn set_role(&self, member: &User, role: TeamRole) -> prism::Handler<prism::ClickEvent> {
        let viewer = self
            .viewer
            .clone()
            .expect("a screen with data has a viewer");
        let id = member.id.to_string();
        run_handler(viewer, move |viewer, browser| {
            let id = id.clone();
            async move {
                let user = viewer.user()?.clone();
                let membership = match kit::team_right(&viewer, &browser, Right::TeamAdmin).await {
                    Ok(membership) => membership,
                    Err(refused) => return Some(Answer::read(*refused).await),
                };
                let response = crate::routes::teams::update_member(
                    State(viewer.state.clone()),
                    browser.session,
                    Auth {
                        user: Some(user),
                        teams: Vec::new(),
                        team: Some(membership),
                    },
                    OriginalUri(format!("/members/{id}").parse().unwrap_or_default()),
                    HeaderMap::new(),
                    Path(id),
                    Input(kit::input([("role", json!(role.as_str()))])),
                )
                .await
                .into_response();
                Some(Answer::read(response).await)
            }
        })
    }

    /// The viewer of a screen that shows its data, and their role as the
    /// screen was drawn, when it gives `right`: the action checks it again
    /// when it runs.
    fn acting(&self, right: Right) -> Option<Viewer> {
        let data = self.data.as_ref()?;
        let allowed = match right {
            Right::TeamAdmin => data.membership.role.is_admin(),
            Right::TeamOwner => data.membership.role.is_owner(),
        };
        allowed.then(|| self.viewer.clone()).flatten()
    }

    /// Asks, then takes a member out of the team: `DELETE /members/{id}`.
    fn confirm_remove_member(&mut self, member: User, cx: &mut Context<Self>) {
        let (Some(data), Some(viewer)) = (self.data.clone(), self.acting(Right::TeamAdmin)) else {
            return;
        };
        let name = member.display_name().to_string();
        let id = member.id.to_string();
        let remove = run_handler(viewer, move |viewer, browser| {
            let id = id.clone();
            async move {
                let user = viewer.user()?.clone();
                let membership = match kit::team_right(&viewer, &browser, Right::TeamAdmin).await {
                    Ok(membership) => membership,
                    Err(refused) => return Some(Answer::read(*refused).await),
                };
                let response = crate::routes::teams::destroy_member(
                    State(viewer.state.clone()),
                    browser.session,
                    CurrentUser(user),
                    CurrentTeam(membership),
                    OriginalUri(format!("/members/{id}").parse().unwrap_or_default()),
                    HeaderMap::new(),
                    Path(id),
                )
                .await
                .into_response();
                Some(Answer::read(response).await)
            }
        });
        cx.show_alert(
            Alert::new(format!("Remove {name}?"))
                .message(format!(
                    "{name} loses access to {}. The access tokens they made in this team are revoked. Their account and their other teams are not affected.",
                    data.membership.team.name
                ))
                .destructive("Remove", remove)
                .cancel("Cancel"),
        );
    }

    /// Asks, then removes an invite: `DELETE /invites/{id}`.
    fn confirm_remove_invite(&mut self, invite: Invite, cx: &mut Context<Self>) {
        let Some(viewer) = self.acting(Right::TeamAdmin) else {
            return;
        };
        let message = if invite.is_accepted() {
            "The invite leaves this list. The account created with it is not affected.".to_string()
        } else if invite.is_usable() {
            format!("The join link sent to {} stops working.", invite.email)
        } else {
            "The invite leaves this list. Its join link has already expired.".to_string()
        };
        let id = invite.id.to_string();
        let remove = run_handler(viewer, move |viewer, browser| {
            let id = id.clone();
            async move {
                let membership = match kit::team_right(&viewer, &browser, Right::TeamAdmin).await {
                    Ok(membership) => membership,
                    Err(refused) => return Some(Answer::read(*refused).await),
                };
                let response = crate::routes::invites::destroy(
                    State(viewer.state.clone()),
                    browser.session,
                    CurrentTeam(membership),
                    OriginalUri(format!("/invites/{id}").parse().unwrap_or_default()),
                    HeaderMap::new(),
                    Path(id),
                )
                .await
                .into_response();
                Some(Answer::read(response).await)
            }
        });
        cx.show_alert(
            Alert::new("Remove this invite?")
                .message(message)
                .destructive("Remove", remove)
                .cancel("Cancel"),
        );
    }

    /// Asks, then deletes the team: `DELETE /team`.
    fn confirm_delete_team(&mut self, cx: &mut Context<Self>) {
        let (Some(data), Some(viewer)) = (self.data.clone(), self.acting(Right::TeamOwner)) else {
            return;
        };
        let name = data.membership.team.name.clone();
        let delete = run_handler(viewer, move |viewer, browser| async move {
            let membership = match kit::team_right(&viewer, &browser, Right::TeamOwner).await {
                Ok(membership) => membership,
                Err(refused) => return Some(Answer::read(*refused).await),
            };
            let response = crate::routes::teams::destroy(
                State(viewer.state.clone()),
                browser.session,
                CurrentTeam(membership),
                HeaderMap::new(),
            )
            .await
            .into_response();
            Some(Answer::read(response).await)
        });
        cx.show_alert(
            Alert::new(format!("Delete {name}?"))
                .message(format!(
                    "{name} is deleted with its access tokens, call logs and invites. This cannot be undone."
                ))
                .destructive("Delete team", delete)
                .cancel("Cancel"),
        );
    }
}

/// The name of the team and what it is for: a form for those who may
/// change them, plain rows for a member.
fn general_section(screen: &TeamScreen, data: &TeamData, cx: &mut Context<TeamScreen>) -> Div {
    let header = card_header(
        "General",
        Some("MCPs, access tokens, approvals and call logs belong to a team. Only its members see them.".into()),
    );
    let section = card().attr("data-section", "general").child(header);
    let current = &data.membership.team;
    if !data.membership.role.is_admin() {
        let mut rows = div()
            .flex_col()
            .child(detail_row("Name", current.name.clone(), None));
        if let Some(description) = current.description.clone().filter(|d| !d.is_empty()) {
            rows = rows.child(detail_row("Description", description, None));
        }
        return section.child(rows);
    }
    let form = &screen.general.form;
    let mut body = div().flex_col().gap(16.).p(20.);
    if let Some(message) = screen.general.message.clone() {
        body = body
            .child(banner(Tone::Critical, message, None).accessibility_role(prism::Role::Alert));
    }
    body = body.child(
        div()
            .flex_row()
            .flex_wrap()
            .gap(16.)
            .child(
                text_field(
                    "Name",
                    &screen.name,
                    form.error("name"),
                    None,
                    cx.listener(|this, e: &InputEvent, _| this.name = e.value.clone()),
                )
                .flex_1()
                .min_w(240.),
            )
            .child(
                field(
                    "Description",
                    true,
                    text_box(
                        screen.description.clone(),
                        form.error("description").is_some(),
                    )
                    .accessibility_label("Description")
                    .on_input(
                        cx.listener(|this, e: &InputEvent, _| this.description = e.value.clone()),
                    ),
                    form.error("description"),
                    None,
                )
                .flex_1()
                .min_w(240.),
            ),
    );
    let busy = screen.general_busy;
    section.child(body).child(
        div()
            .flex_row()
            .justify_end()
            .px(20.)
            .py(14.)
            .border_top(1., color::border_secondary())
            .child(action(
                pill(
                    if busy { "Saving…" } else { "Save team" },
                    Look::Primary,
                    None,
                )
                .attr("data-action", "save-team"),
                busy,
                cx.listener(|this, _, cx| this.save_general(cx)),
            )),
    )
}

fn members_section(
    screen: &TeamScreen,
    viewer: &Viewer,
    data: &TeamData,
    cx: &mut Context<TeamScreen>,
) -> Div {
    let subtitle = match data.members.len() {
        1 => "1 person works in this team".to_string(),
        count => format!("{} people work in this team", grouped(count)),
    };
    let actor = data.membership.role;
    let me = viewer.user().map_or(0, |user| user.id);
    let mut table = table()
        .w_full()
        .min_w(560.)
        .cell_padding(10., 8.)
        .separators()
        .separator_color(color::border_secondary())
        .column(heading("Name"))
        .column(heading("Role").width(120.))
        .column(heading("Joined").width(180.))
        .column(heading("Actions").width(96.).align_end());
    for member in &data.members {
        let actions =
            if member.user.id == me {
                you()
            } else if actor.may_manage(member.role) {
                let mut menu = Menu::titled("Role");
                let roles: Vec<TeamRole> = TeamRole::ALL
                    .iter()
                    .copied()
                    .rev()
                    .filter(|role| actor.may_grant(*role))
                    .collect();
                let offered = roles
                    .iter()
                    .map(|role| role.as_str())
                    .collect::<Vec<_>>()
                    .join(",");
                for role in roles {
                    menu = menu.item(
                        MenuItem::new(role_name(role))
                            .checked(role == member.role)
                            .on_select(screen.set_role(&member.user, role)),
                    );
                }
                let removed = member.user.clone();
                menu = menu.separator().item(
                    MenuItem::new("Remove from team")
                        .destructive()
                        .on_select(cx.listener(move |this, _, cx| {
                            this.confirm_remove_member(removed.clone(), cx)
                        })),
                );
                div().flex_row().justify_end().child(
                    icon_button(
                        "ellipsis",
                        format!("Actions for {}", member.user.display_name()),
                    )
                    .attr("data-action", "member-menu")
                    // The roles its menu offers.
                    .attr("data-roles", offered)
                    .on_click_menu(menu),
                )
            } else {
                div()
            };
        table = table.row(
            prism::row()
                .key(member.user.id.to_string())
                .child(cell(
                    person(&member.user).attr("data-member", member.user.email.clone()),
                ))
                .child(cell(plain_badge(role_name(member.role), Tone::Neutral)))
                .child(cell(
                    cell_text(kit::time_minute(viewer, member.joined_at))
                        .text_color(color::text_secondary()),
                ))
                .child(cell(actions)),
        );
    }
    table_card("members", "Members", subtitle, table)
}

fn invite_status(invite: &Invite) -> Div {
    if invite.is_accepted() {
        badge("Accepted", Tone::Success)
    } else if invite.is_usable() {
        badge("Pending", Tone::Info)
    } else {
        badge("Expired", Tone::Neutral)
    }
}

fn invites_section(viewer: &Viewer, data: &TeamData, cx: &mut Context<TeamScreen>) -> Div {
    const SUBTITLE: &str = "One-time join links to this team, valid for 7 days";
    if data.invites.is_empty() {
        return card()
            .attr("data-section", "invites")
            .child(card_header("Invites", Some(SUBTITLE.into())))
            .child(empty_state(
                "user-plus",
                "No invites yet",
                "Create an invite link to add someone to this team.",
            ));
    }
    let mut table = table()
        .w_full()
        .min_w(680.)
        .cell_padding(10., 8.)
        .separators()
        .separator_color(color::border_secondary())
        .column(heading("Email"))
        .column(heading("Role").width(120.))
        .column(heading("Expires").width(180.))
        .column(heading("Status").width(120.))
        .column(heading("Actions").width(176.).align_end());
    for invite in &data.invites {
        let mut actions = div().flex_row().items_center().justify_end().gap(2.);
        if invite.is_usable() && !invite.is_accepted() {
            actions = actions.child(match invite_url(viewer, invite) {
                Some(url) => pill("Copy link", Look::Tertiary, Some("copy"))
                    .attr("data-copy", url.clone())
                    .copy_on_click(url),
                None => kit::inert(pill("Copy link", Look::Tertiary, Some("copy")), true)
                    .tooltip(NO_APP_URL),
            });
        }
        let removed = invite.clone();
        actions = actions.child(
            icon_button("ellipsis", format!("More actions for {}", invite.email))
                .attr("data-action", "invite-menu")
                .on_click_menu(
                    Menu::new().item(MenuItem::new("Remove invite").destructive().on_select(
                        cx.listener(move |this, _, cx| {
                            this.confirm_remove_invite(removed.clone(), cx)
                        }),
                    )),
                ),
        );
        table = table.row(
            prism::row()
                .key(invite.id.to_string())
                .child(cell(
                    cell_text(invite.email.clone())
                        .medium()
                        .text_color(color::text())
                        .attr("data-invite", invite.email.clone()),
                ))
                .child(cell(plain_badge(role_name(invite.role), Tone::Neutral)))
                .child(cell(
                    cell_text(kit::time_minute(viewer, invite.expires_at))
                        .text_color(color::text_secondary()),
                ))
                .child(cell(invite_status(invite)))
                .child(cell(actions)),
        );
    }
    table_card("invites", "Invites", SUBTITLE.into(), table)
}

/// Deleting the team, for an owner. The Root Team and a personal team stay.
fn danger_section(data: &TeamData, cx: &mut Context<TeamScreen>) -> Div {
    let current = &data.membership.team;
    let reason = if current.is_root() {
        Some("The Root Team is the first team of this instance and cannot be deleted.")
    } else if current.personal_team {
        Some("This is your personal team. It stays as long as your account does.")
    } else if data.mcps > 0 {
        Some("Delete the MCPs of this team before you delete it.")
    } else {
        None
    };
    let button =
        critical_text_pill("Delete team", reason.is_none()).attr("data-action", "delete-team");
    let button = if reason.is_none() {
        button.on_click(cx.listener(|this, _, cx| this.confirm_delete_team(cx)))
    } else {
        button
    };
    card()
        .attr("data-section", "danger")
        .child(card_header(
            "Danger zone",
            Some(
                "Deleting a team removes its access tokens, call logs and invites for good.".into(),
            ),
        ))
        .child(detail_row(
            "Delete this team",
            reason.unwrap_or("Its members keep their accounts and their other teams."),
            Some(button),
        ))
}

fn team_dialog(
    screen: &TeamScreen,
    dialog: &TeamDialog,
    viewer: &Viewer,
    cx: &mut Context<TeamScreen>,
) -> Div {
    let form = &screen.refusal.form;
    let busy = screen.busy;
    let close = cx.listener(|this, _, _| this.close());
    let mut body = div().flex_col().gap(16.);
    if let Some(message) = screen.refusal.message.clone() {
        body = body
            .child(banner(Tone::Critical, message, None).accessibility_role(prism::Role::Alert));
    }
    let submit = |label: &str, working: &str, cx: &mut Context<TeamScreen>| {
        action(
            pill(if busy { working } else { label }, Look::Primary, None)
                .attr("data-action", "submit"),
            busy,
            cx.listener(|this, _, cx| this.send(cx)),
        )
    };
    match dialog {
        TeamDialog::CreateTeam => {
            body = body
                .child(field(
                    "Name",
                    false,
                    text_box(screen.value.clone(), form.error("name").is_some())
                        .accessibility_label("Name")
                        .autofocus()
                        .on_input(
                            cx.listener(|this, e: &InputEvent, _| this.value = e.value.clone()),
                        )
                        .on_submit(cx.listener(|this, _, cx| this.send(cx))),
                    form.error("name"),
                    None,
                ))
                .child(field(
                    "Description",
                    true,
                    text_box(screen.detail.clone(), form.error("description").is_some())
                        .accessibility_label("Description")
                        .on_input(
                            cx.listener(|this, e: &InputEvent, _| this.detail = e.value.clone()),
                        ),
                    form.error("description"),
                    None,
                ));
            dialog_frame(
                dialog.name(),
                "Create team",
                "A team has its own MCPs, access tokens and members",
                body,
                submit("Create team", "Creating…", cx),
                close,
            )
        }
        TeamDialog::CreateInvite => {
            let roles = screen.grantable();
            let selected = roles.iter().position(|role| *role == screen.role);
            let picker_roles = roles.clone();
            body = body
                .child(field(
                    "Email",
                    false,
                    text_box(screen.value.clone(), form.error("email").is_some())
                        .keyboard(prism::Keyboard::Email)
                        .placeholder("teammate@example.com")
                        .accessibility_label("Email")
                        .autofocus()
                        .on_input(cx.listener(|this, e: &InputEvent, _| this.value = e.value.clone()))
                        .on_submit(cx.listener(|this, _, cx| this.send(cx))),
                    form.error("email"),
                    None,
                ))
                .child(field(
                    "Role",
                    false,
                    picker(roles.iter().map(|role| role_name(*role)), selected)
                        .attr("data-field", "role")
                        .accessibility_label("Role")
                        .w_full()
                        .px(12.)
                        .py(7.)
                        .line_height(20.)
                        .text_size(14.)
                        .rounded(8.)
                        .border(1.)
                        .border_color(if form.error("role").is_some() {
                            color::critical()
                        } else {
                            color::border_control()
                        })
                        .bg(color::input())
                        .text_color(color::text())
                        .on_change(cx.listener(move |this, e: &prism::ChangeEvent, _| {
                            if let Some(role) = picker_roles.get(e.index()) {
                                this.role = *role;
                            }
                        })),
                    form.error("role"),
                    Some("A member uses the MCPs of the team. An admin also manages them and the members."),
                ));
            dialog_frame(
                dialog.name(),
                "Create invite",
                "Send a one-time join link to this team",
                body,
                submit("Create invite", "Creating…", cx),
                close,
            )
        }
        TeamDialog::InviteCreated(invite, url) => {
            body = body.child(field(
                "Join link",
                false,
                div()
                    .attr("data-copy-field", "invite-link")
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .min_w(0.)
                    .pl(12.)
                    .pr(4.)
                    .py(4.)
                    .rounded(8.)
                    .border(1.)
                    .border_color(color::border())
                    .bg(color::surface_secondary())
                    .child(
                        text(url.clone())
                            .flex_1()
                            .min_w(0.)
                            .text_size(13.)
                            .line_height(20.)
                            .font_mono()
                            .truncate()
                            .tooltip_when_truncated()
                            .text_color(color::text()),
                    )
                    .child(kit::copy_button("Copy link", url.clone())),
                None,
                Some(&format!(
                    "Valid for 7 days, until {}. You can copy it again from the Invites list.",
                    kit::date(viewer, invite.expires_at)
                )),
            ));
            dialog_frame_with(
                dialog.name(),
                "Invite created",
                format!("Send this one-time join link to {}", invite.email),
                body,
                pill("Done", Look::Primary, None)
                    .attr("data-action", "done")
                    .on_click(cx.listener(|this, _, _| this.close())),
                close,
            )
        }
    }
}

impl Render for TeamScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return kit::nothing("Team");
        };
        let Some(data) = self.data.clone() else {
            let error = self.error.clone().unwrap_or_default();
            return app_screen(
                &viewer,
                self.path,
                "Team",
                div().child(banner(Tone::Critical, error, None)),
                cx,
            );
        };
        let role = data.membership.role;
        let mut header = page_header(
            data.membership.team.name.clone(),
            match role {
                TeamRole::Owner => {
                    "You own this team: you manage its MCPs, its members and the team itself."
                }
                TeamRole::Admin => {
                    "You are an admin of this team: you manage its MCPs and its members."
                }
                TeamRole::Member => {
                    "You are a member of this team: you use its MCPs with access tokens of your own."
                }
            },
        );
        if role.is_admin() {
            header = header.child(
                pill("Create invite", Look::Primary, Some("plus"))
                    .attr("data-action", "create-invite")
                    // The roles its dialog offers.
                    .attr(
                        "data-roles",
                        self.grantable()
                            .iter()
                            .map(|role| role.as_str())
                            .collect::<Vec<_>>()
                            .join(","),
                    )
                    .on_click(cx.listener(|this, _, _| this.open(TeamDialog::CreateInvite))),
            );
        }
        let mut content = div()
            .flex_col()
            .gap(24.)
            .child(header)
            .child(general_section(self, &data, cx))
            .child(members_section(self, &viewer, &data, cx));
        if role.is_admin() {
            content = content.child(invites_section(&viewer, &data, cx));
        }
        if role.is_owner() {
            content = content.child(danger_section(&data, cx));
        }
        let overlay = self
            .open
            .clone()
            .map(|dialog| team_dialog(self, &dialog, &viewer, cx));
        let open = overlay.is_some();
        let close = cx.listener(|this, _, _| this.close());
        content = content.child(modal(cx, overlay.unwrap_or_else(div), open, close));
        app_screen(&viewer, self.path, "Team", content, cx)
    }
}

// --- `/users` ----------------------------------------------------------------

/// `/users/{id}/super-admin`, `/protection` and `/delete` name an account
/// that is not the viewer's own, or the browser goes back to Users and is
/// told why.
pub async fn find_user(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let path = request.uri().path().to_string();
    let Some((id, dialog)) = dialog_of_path(&path) else {
        return next.run(request).await;
    };
    let user = request
        .extensions()
        .get::<Auth>()
        .and_then(|auth| auth.user.clone());
    let session = request.extensions().get::<Session>().cloned();
    if let (Some(user), Some(session)) = (user, session) {
        match find_account(&state, id).await {
            Ok(Some(account)) if account.id == user.id => {
                session.flash("error", own_account_refusal(dialog));
                return redirect_to("/users");
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                session.flash("error", "User not found");
                return redirect_to("/users");
            }
            Err(error) => return AppError::from(error).into_response(),
        }
    }
    next.run(request).await
}

/// The account and the dialog of `/users/{id}/<dialog>`.
fn dialog_of_path(path: &str) -> Option<(&str, UserDialog)> {
    let rest = path.strip_prefix("/users/")?;
    let (id, tail) = rest.split_once('/')?;
    let dialog = match tail {
        "super-admin" => UserDialog::SuperAdmin,
        "protection" => UserDialog::Protection,
        "delete" => UserDialog::Delete,
        _ => return None,
    };
    Some((id, dialog))
}

pub struct UsersScreen {
    viewer: Option<Viewer>,
    rows: Option<Vec<UserRow>>,
    error: Option<String>,
    open: Option<(UserDialog, User)>,
    password: String,
    refusal: Refusal,
    busy: bool,
}

pub fn users(cx: &mut App, params: &Params) -> Entity<UsersScreen> {
    let viewer = kit::admit(cx, Need::SuperAdmin);
    let (rows, error) = match viewer.as_ref().map(|viewer| {
        viewer
            .block_on(user_rows(&viewer.state))
            .map_err(|_| "The accounts could not be read".to_string())
    }) {
        Some(Ok(rows)) => (Some(rows), None),
        Some(Err(error)) => (None, Some(error)),
        None => (None, None),
    };
    let me = viewer
        .as_ref()
        .and_then(Viewer::user)
        .map_or(0, |user| user.id);
    // `/users/{id}/<dialog>`: the dialog of that account, never one's own.
    let open = kit::screen_path(cx).and_then(|path| {
        let (_, dialog) = dialog_of_path(&path)?;
        let id = params.parse::<i64>("id")?;
        let row = rows
            .as_ref()?
            .iter()
            .find(|row| row.user.id == id && id != me)?;
        Some((dialog, row.user.clone()))
    });
    let flashed = kit::page_flashed(cx);
    let form = open
        .as_ref()
        .map(|(dialog, _)| kit::page_form(&flashed, REFUSED_FORM_KEY, dialog.id()))
        .unwrap_or_default();
    if !form.has_errors() {
        show_flashes(cx);
    }
    cx.new_entity(|_| UsersScreen {
        viewer,
        rows,
        error,
        open,
        password: String::new(),
        refusal: Refusal {
            form,
            message: None,
        },
        busy: false,
    })
}

impl UsersScreen {
    fn open(&mut self, dialog: UserDialog, account: User) {
        self.open = Some((dialog, account));
        self.password.clear();
        self.refusal = Refusal::default();
        self.busy = false;
    }

    fn close(&mut self) {
        if !self.busy {
            self.open = None;
            self.password.clear();
        }
    }

    fn refused(&mut self, refusal: Refusal) {
        self.busy = false;
        self.password.clear();
        self.refusal = refusal;
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let (Some(viewer), Some((dialog, account))) = (self.viewer.clone(), self.open.clone())
        else {
            return;
        };
        if viewer.user().is_none() {
            return;
        }
        if self.busy || !viewer.page.super_admin {
            return;
        }
        self.busy = true;
        self.refusal = Refusal::default();
        let password = json!(self.password);
        let id = account.id.to_string();
        kit::submit(
            cx,
            viewer,
            move |viewer, browser| async move {
                let Some(user) = viewer.user().cloned() else {
                    return kit::signed_out();
                };
                if let Err(refused) = kit::super_admin_right(&viewer, &browser).await {
                    return *refused;
                }
                let state = State(viewer.state.clone());
                let (session, actor, headers) =
                    (browser.session, CurrentUser(user), HeaderMap::new());
                match dialog {
                    UserDialog::SuperAdmin => crate::routes::teams::update_super_admin(
                        state,
                        session,
                        actor,
                        headers,
                        Path(id),
                        Input(kit::input([
                            (
                                "superAdmin",
                                json!(if account.is_super_admin {
                                    "false"
                                } else {
                                    "true"
                                }),
                            ),
                            ("currentPassword", password),
                        ])),
                    )
                    .await
                    .into_response(),
                    UserDialog::Protection => crate::routes::teams::reset_protection(
                        state,
                        session,
                        actor,
                        headers,
                        Path(id),
                        Input(kit::input([("currentPassword", password)])),
                    )
                    .await
                    .into_response(),
                    UserDialog::Delete => crate::routes::teams::destroy_user(
                        state,
                        session,
                        actor,
                        headers,
                        Path(id),
                        Input(kit::input([("currentPassword", password)])),
                    )
                    .await
                    .into_response(),
                }
            },
            Self::refused,
        );
    }
}

fn team_names(row: &UserRow) -> String {
    row.teams
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn user_dialog(
    screen: &UsersScreen,
    dialog: UserDialog,
    account: &User,
    cx: &mut Context<UsersScreen>,
) -> Div {
    let name = account.display_name().to_string();
    let busy = screen.busy;
    let grant = !account.is_super_admin;
    let (title, explanation, idle, working, critical) = match dialog {
        UserDialog::SuperAdmin if grant => (
            format!("Make {name} a super admin?"),
            format!("{name} will run this instance as you do: change its settings, export backups of what every team stores, delete accounts, and decide who else is a super admin. Their teams stay as they are."),
            "Make super admin",
            "Saving…",
            false,
        ),
        UserDialog::SuperAdmin => (
            format!("Remove {name} from the super admins?"),
            format!("{name} keeps their account and their teams, and no longer changes the instance settings, exports backups, or manages accounts."),
            "Remove super admin",
            "Saving…",
            true,
        ),
        UserDialog::Protection => (
            format!("Remove the sign-in protection of {name}?"),
            "Their authenticator app, their passkeys and their recovery codes are removed: their password signs in alone, until they set a protection up again. Do it only once you are sure it is them who asks.".to_string(),
            "Remove protection",
            "Removing…",
            true,
        ),
        UserDialog::Delete => (
            format!("Delete {name}?"),
            format!("{name} can no longer sign in. Their access tokens are revoked, and the teams they were alone in are deleted with their MCPs. This cannot be undone."),
            "Delete user",
            "Deleting…",
            true,
        ),
    };
    let mut body = div().flex_col().gap(16.);
    if let Some(banner) = form_banner(&Refusal {
        form: FormState::default(),
        message: screen.refusal.message.clone(),
    }) {
        body = body.child(banner);
    }
    body = body
        .child(
            text(explanation)
                .text_size(14.)
                .line_height(20.)
                .text_color(color::text_secondary()),
        )
        .child(password_field(
            "Your password",
            &screen.password,
            screen.refusal.form.error("currentPassword"),
            Some(PASSWORD_HELP),
            cx.listener(|this, e: &InputEvent, _| this.password = e.value.clone()),
        ));
    let label = if busy { working } else { idle };
    let button = if critical {
        critical_pill(label)
    } else {
        pill(label, Look::Primary, None)
    };
    dialog_frame(
        dialog.id(),
        title,
        account.email.clone(),
        body,
        action(
            button.attr("data-action", "submit"),
            busy,
            cx.listener(|this, _, cx| this.send(cx)),
        ),
        cx.listener(|this, _, _| this.close()),
    )
}

impl Render for UsersScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return kit::nothing("Users");
        };
        let Some(rows) = self.rows.clone() else {
            let error = self.error.clone().unwrap_or_default();
            return app_screen(
                &viewer,
                "/users",
                "Users",
                div().child(banner(Tone::Critical, error, None)),
                cx,
            );
        };
        let me = viewer.user().map_or(0, |user| user.id);
        let header = page_header(
            "Users",
            "Every account of this instance, whichever team it works in. Super admins run the instance: its settings, its backups, and its accounts.",
        )
        .child(link_pill("Registration settings", "/settings", Look::Secondary, None));
        let subtitle = match rows.len() {
            1 => "1 account can sign in to this instance".to_string(),
            count => format!("{} accounts can sign in to this instance", grouped(count)),
        };
        let mut table = table()
            .w_full()
            .min_w(760.)
            .cell_padding(10., 8.)
            .separators()
            .separator_color(color::border_secondary())
            .column(heading("Name"))
            .column(heading("Teams"))
            .column(heading("Instance").width(140.))
            .column(heading("Joined").width(180.))
            .column(heading("Actions").width(96.).align_end());
        for row in &rows {
            let account = row.user.clone();
            let actions =
                if account.id == me {
                    you()
                } else {
                    let mut menu = Menu::new();
                    let target = account.clone();
                    menu = menu.item(
                        MenuItem::new(if account.is_super_admin {
                            "Remove super admin"
                        } else {
                            "Make super admin"
                        })
                        .on_select(cx.listener(move |this, _, _| {
                            this.open(UserDialog::SuperAdmin, target.clone())
                        })),
                    );
                    if row.protected {
                        let target = account.clone();
                        menu = menu.item(MenuItem::new("Remove sign-in protection").on_select(
                            cx.listener(move |this, _, _| {
                                this.open(UserDialog::Protection, target.clone())
                            }),
                        ));
                    }
                    let target = account.clone();
                    menu = menu.separator().item(
                        MenuItem::new("Delete user")
                            .destructive()
                            .on_select(cx.listener(move |this, _, _| {
                                this.open(UserDialog::Delete, target.clone())
                            })),
                    );
                    div().flex_row().justify_end().child(
                        icon_button(
                            "ellipsis",
                            format!("Actions for {}", account.display_name()),
                        )
                        .attr("data-action", "user-menu")
                        // Whether its menu offers to remove the sign-in protection.
                        .attr("data-protection", if row.protected { "on" } else { "off" })
                        // Whether its menu makes the account a super admin or
                        // takes it from them.
                        .attr(
                            "data-super-admin",
                            if account.is_super_admin {
                                "revoke"
                            } else {
                                "grant"
                            },
                        )
                        .on_click_menu(menu),
                    )
                };
            table = table.row(
                prism::row()
                    .key(account.id.to_string())
                    .child(cell(
                        person(&account).attr("data-user", account.email.clone()),
                    ))
                    .child(cell(
                        cell_text(team_names(row)).text_color(color::text_secondary()),
                    ))
                    .child(cell(
                        plain_badge(
                            if account.is_super_admin {
                                "Super admin"
                            } else {
                                "User"
                            },
                            Tone::Neutral,
                        )
                        .attr(
                            "data-instance",
                            if account.is_super_admin {
                                "super-admin"
                            } else {
                                "user"
                            },
                        ),
                    ))
                    .child(cell(
                        cell_text(kit::time_minute(&viewer, account.created_at))
                            .text_color(color::text_secondary()),
                    ))
                    .child(cell(actions)),
            );
        }
        let overlay = self
            .open
            .clone()
            .map(|(dialog, account)| user_dialog(self, dialog, &account, cx));
        let open = overlay.is_some();
        let close = cx.listener(|this, _, _| this.close());
        let content = div()
            .flex_col()
            .gap(24.)
            .child(header)
            .child(table_card("users", "Accounts", subtitle, table))
            .child(modal(cx, overlay.unwrap_or_else(div), open, close));
        app_screen(&viewer, "/users", "Users", content, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_dialog_of_a_users_path() {
        assert_eq!(
            dialog_of_path("/users/7/super-admin"),
            Some(("7", UserDialog::SuperAdmin))
        );
        assert_eq!(
            dialog_of_path("/users/7/protection"),
            Some(("7", UserDialog::Protection))
        );
        assert_eq!(
            dialog_of_path("/users/x/delete"),
            Some(("x", UserDialog::Delete))
        );
        assert_eq!(dialog_of_path("/users/7"), None);
        assert_eq!(dialog_of_path("/users/7/other"), None);
        assert_eq!(dialog_of_path("/users"), None);
    }

    #[test]
    fn reads_a_role_or_member() {
        assert_eq!(role_of("admin"), TeamRole::Admin);
        assert_eq!(role_of("owner"), TeamRole::Owner);
        assert_eq!(role_of("anything"), TeamRole::default());
    }
}
