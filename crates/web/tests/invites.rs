//! Port of `tests/functional/invites.spec.ts`, of the invite and member
//! cases of `vine_route_params.spec.ts`, `hardening_auth_sessions.spec.ts`
//! and `public_url_config.spec.ts`, and of what `tests/browser/` checks of
//! the Team page that the server decides (`public_url_config.spec.ts`,
//! `date_formatting.spec.ts`). The invites here are to the Root Team, by
//! one of its administrators; `teams.rs` has the cases of other teams and
//! of the roles.

use http::StatusCode;
use mymcps_core::Timestamp;
use mymcps_core::models::{AccessToken, Invite, Mcp, Team, TeamRole, User};
use mymcps_web::auth::{REMEMBER_COOKIE, SESSION_STAMP_KEY};
use mymcps_web::testing::factories::{
    create_admin, create_admin_with, create_invite, create_mcp, create_member, create_member_with,
    create_team, join_team,
};
use mymcps_web::testing::screens::{
    attribute, button, element, field_error, find, input, is_live, row, text, toasts,
};
use mymcps_web::testing::{TestApp, TestRequest, TestResponse};
use serde_json::json;

const INVALID_INVITE: &str = "This invite is invalid or has expired";

/// Send the request as the page's script sends an async form.
fn from_script(request: TestRequest<'_>) -> TestRequest<'_> {
    request
        .header("x-requested-with", "fetch")
        .header("accept", "text/html")
}

/// The text of the title of the page.
fn heading(page: &str) -> String {
    text(element(page, "aria-level", "1"))
}

/// The dialog `name`, drawn open above the screen on the first paint.
fn open_dialog<'a>(page: &'a str, name: &str) -> &'a str {
    element(
        element(page, "data-modal", "first-paint"),
        "data-dialog",
        name,
    )
}

async fn invite_by_email(app: &TestApp, email: &str) -> Option<Invite> {
    sqlx::query_as("select * from `invites` where `email` = ?")
        .bind(email)
        .fetch_optional(&*app.core.db)
        .await
        .unwrap()
}

async fn count(app: &TestApp, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(&*app.core.db)
        .await
        .unwrap()
}

async fn create(app: &TestApp, admin: &User, email: &str) -> TestResponse {
    app.post("/invites")
        .login_as(admin)
        .csrf()
        .form(&[("email", email)])
        .send()
        .await
}

async fn accept(app: &TestApp, token: &str, name: &str, password: &str) -> TestResponse {
    app.post(&format!("/invite/{token}"))
        .csrf()
        .form(&[
            ("fullName", name),
            ("password", password),
            ("passwordConfirmation", password),
        ])
        .send()
        .await
}

fn assert_redirect(response: &TestResponse, path: &str) {
    assert_eq!(response.status, StatusCode::FOUND);
    assert_eq!(response.redirect_path().as_deref(), Some(path));
}

// --- invites and member administration ---

#[tokio::test]
async fn restricts_invite_administration_to_admins() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let member = create_member(&app).await;
    let invite = create_invite(&app, admin.id, |_| {}).await;

    // A member sees who is in the team, and nothing of who was invited.
    let page = app.get("/team").login_as(&member).send().await;
    assert_eq!(page.status, StatusCode::OK);
    let page = page.text();
    assert!(page.contains("2 people work in this team"));
    for hidden in [
        invite.email.as_str(),
        invite.token.as_str(),
        "create-invite",
        "/members/",
        "action=\"/team?_method=PATCH\"",
    ] {
        assert!(!page.contains(hidden), "{hidden}");
    }
    // The old address of the page still leads to it.
    assert_redirect(&app.get("/invites").login_as(&member).send().await, "/team");

    // Nor may a member change the team.
    for (method, path) in [
        ("post", "/invites".to_string()),
        ("delete", format!("/invites/{}", invite.id)),
        ("delete", format!("/members/{}", admin.id)),
        ("patch", format!("/members/{}", admin.id)),
        ("patch", "/team".to_string()),
        ("delete", "/team".to_string()),
    ] {
        let request = match method {
            "post" => app.post(&path).form(&[("email", "friend@example.com")]),
            "patch" => app
                .patch(&path)
                .form(&[("role", "member"), ("name", "Mine")]),
            _ => app.delete(&path),
        };
        let response = request.login_as(&member).csrf().send().await;
        assert_redirect(&response, "/");
        assert_eq!(
            response.flashed("error"),
            Some(json!("Admin access required")),
            "{method} {path}"
        );
    }
    assert_eq!(count(&app, "select count(*) from `invites`").await, 1);
    assert_eq!(count(&app, "select count(*) from `team_user`").await, 2);

    // A visitor is sent to sign in.
    assert_redirect(&app.get("/team").send().await, "/login");
}

#[tokio::test]
async fn creates_an_invite_and_rejects_duplicate_emails() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    let created = create(&app, &admin, "new-member@example.com").await;
    assert_redirect(&created, "/team");
    assert_eq!(created.flashed("success"), Some(json!("Invite created")));

    let invite = invite_by_email(&app, "new-member@example.com")
        .await
        .unwrap();
    assert_eq!(invite.created_by, admin.id);
    assert!(invite.is_usable());
    assert_eq!(invite.role.as_str(), "member");
    assert_eq!(invite.token.len(), 64);
    let valid_for = invite.expires_at - Timestamp::now();
    assert!((valid_for - chrono::Duration::days(7)).num_seconds().abs() < 5);

    let duplicate = create(&app, &admin, "new-member@example.com").await;
    assert_redirect(&duplicate, "/team");
    assert_eq!(
        duplicate.flashed("error"),
        Some(json!("A pending invite already exists for that email"))
    );
    assert_eq!(count(&app, "select count(*) from `invites`").await, 1);
}

#[tokio::test]
async fn refuses_an_invite_for_someone_who_is_already_in_the_team() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    create_member_with(&app, "member@example.com").await;

    // Whatever the case the address is typed in.
    for email in ["member@example.com", "Member@Example.com"] {
        let response = create(&app, &admin, email).await;
        assert_redirect(&response, "/team");
        assert_eq!(
            response.flashed("error"),
            Some(json!("That person is already a member of this team")),
            "{email}"
        );
    }
    assert_eq!(count(&app, "select count(*) from `invites`").await, 0);
}

#[tokio::test]
async fn invites_again_once_the_earlier_invite_expired_or_was_accepted() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    create_invite(&app, admin.id, |invite| {
        invite.email = "late@example.com".into();
        invite.expires_at = Timestamp::now() - chrono::Duration::minutes(1);
    })
    .await;
    create_invite(&app, admin.id, |invite| {
        invite.email = "gone@example.com".into();
        invite.accepted_at = Some(Timestamp::now());
    })
    .await;

    for email in ["late@example.com", "gone@example.com"] {
        let response = create(&app, &admin, email).await;
        assert_eq!(
            response.flashed("success"),
            Some(json!("Invite created")),
            "{email}"
        );
    }
    assert_eq!(count(&app, "select count(*) from `invites`").await, 4);
}

#[tokio::test]
async fn shows_the_link_of_a_new_invite_once() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let created = create(&app, &admin, "new-member@example.com").await;
    let invite = invite_by_email(&app, "new-member@example.com")
        .await
        .unwrap();
    let link = format!("http://localhost:3333/invite/{}", invite.token);

    let page = app
        .get("/team")
        .session(created.session())
        .send()
        .await
        .text();
    let dialog = open_dialog(&page, "invite-created");
    assert!(text(dialog).contains("Send this one-time join link to new-member@example.com"));
    assert_eq!(
        text(element(dialog, "data-copy-field", "invite-link")),
        link
    );
    assert!(button(dialog, "Copy link").is_some());
    // The dialog says it: no toast besides.
    assert_eq!(toasts(&page), "");

    let later = app.get("/team").login_as(&admin).send().await.text();
    assert!(find(&later, "data-dialog", "invite-created").is_none());
    assert!(
        later.contains(&format!("data-copy=\"{link}\"")),
        "the link stays in the list"
    );
}

#[tokio::test]
async fn answers_the_create_invite_dialog_of_the_page_script() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    let refused = from_script(app.post("/invites"))
        .login_as(&admin)
        .csrf()
        .form(&[("email", "not an email")])
        .send()
        .await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(refused.header("cache-control"), Some("no-store"));
    assert_eq!(
        refused.json(),
        json!({
            "message": "The email field must be a valid email address",
            "errors": { "email": "The email field must be a valid email address" },
        })
    );
    // Nothing is left for the next page: the script shows what was refused.
    assert!(refused.flashed("errors").is_none() && refused.flashed("error").is_none());

    let created = from_script(app.post("/invites"))
        .login_as(&admin)
        .csrf()
        .form(&[("email", "new-member@example.com")])
        .send()
        .await;
    assert_eq!(created.status, StatusCode::NO_CONTENT);
    assert_eq!(created.header("x-location"), Some("/team"));
    assert_eq!(created.flashed("success"), Some(json!("Invite created")));
    assert!(
        invite_by_email(&app, "new-member@example.com")
            .await
            .is_some()
    );
}

#[tokio::test]
async fn reopens_the_create_invite_dialog_after_a_refused_plain_post() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    let refused = app
        .post("/invites")
        .login_as(&admin)
        .header("host", "localhost:3333")
        .header("referer", "http://localhost:3333/team")
        .csrf()
        .form(&[("email", "")])
        .send()
        .await;
    assert_redirect(&refused, "/team");
    assert_eq!(
        refused.flashed("errors"),
        Some(json!({ "email": "The email field must be defined" }))
    );
    assert_eq!(count(&app, "select count(*) from `invites`").await, 0);

    let page = app
        .get("/team")
        .session(refused.session())
        .send()
        .await
        .text();
    let dialog = open_dialog(&page, "create-invite");
    assert_eq!(
        field_error(dialog, "Email").as_deref(),
        Some("The email field must be defined")
    );
    assert!(input(dialog, "Email").contains("value=\"\""));
    // Said once, under the field.
    assert_eq!(toasts(&page), "");
    assert_eq!(page.matches("The email field must be defined").count(), 1);

    let untouched = app.get("/team").login_as(&admin).send().await.text();
    assert!(find(&untouched, "data-dialog", "create-invite").is_none());
    assert!(find(&untouched, "data-action", "create-invite").is_some());
    assert!(find(&untouched, "data-field-error", "").is_none());
}

#[tokio::test]
async fn lists_members_and_invites() {
    let app = TestApp::new().await;
    let admin = create_admin_with(&app, "admin@example.com").await;
    let member = create_member_with(&app, "member@example.com").await;
    sqlx::query("update `users` set `full_name` = null where `id` = ?")
        .bind(member.id)
        .execute(&*app.core.db)
        .await
        .unwrap();
    let pending = create_invite(&app, admin.id, |invite| {
        invite.email = "pending@example.com".into()
    })
    .await;
    let accepted = create_invite(&app, admin.id, |invite| {
        invite.email = "accepted@example.com".into();
        invite.accepted_at = Some(Timestamp::now());
    })
    .await;
    let expired = create_invite(&app, admin.id, |invite| {
        invite.email = "expired@example.com".into();
        invite.expires_at = Timestamp::now() - chrono::Duration::minutes(1);
    })
    .await;

    let response = app.get("/team").login_as(&admin).send().await;
    assert_eq!(response.status, StatusCode::OK);
    let page = response.text();
    assert!(is_live(&page));
    assert!(page.contains("<title>Team · MyMCPs</title>"));
    assert_eq!(heading(&page), "Root Team");
    assert!(page.contains("You are an admin of this team: you manage its MCPs and its members."));
    assert_eq!(
        attribute(element(&page, "data-nav", "team"), "aria-current"),
        Some("page")
    );
    assert!(page.contains("2 people work in this team"));

    // The administrator, with their name; they cannot remove themselves.
    let members = element(&page, "data-section", "members");
    let own = row(members, "data-member", "admin@example.com");
    assert!(
        text(own).starts_with("TU Test User admin@example.com Admin "),
        "{}",
        text(own)
    );
    assert!(text(own).ends_with(" You"));
    assert!(find(own, "data-action", "member-menu").is_none());
    // A member without a name goes by their email, said once.
    let theirs = row(members, "data-member", "member@example.com");
    assert_eq!(text(theirs).matches("member@example.com").count(), 1);
    assert!(text(theirs).contains("member@example.com Member "));
    // An administrator gives the roles up to their own, and not the one
    // above, or takes the member out of the team: the menu of the row,
    // which the client opens.
    let menu = element(theirs, "data-action", "member-menu");
    assert_eq!(attribute(menu, "data-roles"), Some("admin,member"));
    assert_eq!(
        attribute(menu, "aria-label"),
        Some("Actions for member@example.com")
    );
    // The form that renames the team, and no way to delete it: that is for an owner.
    let general = element(&page, "data-section", "general");
    assert!(input(general, "Name").contains("value=\"Root Team\""));
    assert!(find(general, "data-action", "save-team").is_some());
    assert!(!page.contains("Danger zone"));
    assert!(find(&page, "data-action", "delete-team").is_none());

    // Each invite with its status; only a pending one has a link to copy.
    let invites = element(&page, "data-section", "invites");
    for (email, status) in [
        ("pending@example.com", "Pending"),
        ("accepted@example.com", "Accepted"),
        ("expired@example.com", "Expired"),
    ] {
        let row = row(invites, "data-invite", email);
        assert!(text(row).contains(&format!(" {status}")), "{email}");
        assert_eq!(
            attribute(element(row, "data-action", "invite-menu"), "aria-label"),
            Some(format!("More actions for {email}").as_str())
        );
        assert_eq!(
            button(row, "Copy link").is_some(),
            status == "Pending",
            "{email}"
        );
    }
    assert!(page.contains(&format!(
        "data-copy=\"http://localhost:3333/invite/{}\"",
        pending.token
    )));
    for other in [&accepted, &expired] {
        assert!(!page.contains(&other.token));
    }

    // No form posts anywhere: every change goes over the socket.
    assert!(!page.contains("<form "));
    assert!(!page.contains("name=\"_csrf\""));
}

#[tokio::test]
async fn renders_dates_day_first() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let displayed_at = Timestamp::parse_sql("2035-09-06 11:13:52").unwrap();
    let member = create_member(&app).await;
    sqlx::query("update `users` set `full_name` = 'Date Member', `created_at` = ? where `id` = ?")
        .bind(displayed_at)
        .bind(member.id)
        .execute(&*app.core.db)
        .await
        .unwrap();
    create_invite(&app, admin.id, |invite| {
        invite.email = "day-first@example.com".into();
        invite.expires_at = displayed_at;
    })
    .await;

    // The Team page says when someone joined the team.
    sqlx::query("update `team_user` set `created_at` = ? where `user_id` = ?")
        .bind(displayed_at)
        .bind(member.id)
        .execute(&*app.core.db)
        .await
        .unwrap();

    let page = app.get("/team").login_as(&admin).send().await.text();
    // To the minute in the tables, in the viewer's time zone (UTC until
    // their browser says which).
    let members = element(&page, "data-section", "members");
    assert!(text(row(members, "data-member", &member.email)).contains(" 06/09/2035, 11:13"));
    let invites = element(&page, "data-section", "invites");
    assert!(
        text(row(invites, "data-invite", "day-first@example.com")).contains(" 06/09/2035, 11:13")
    );
    assert_eq!(text(&page).matches("06/09/2035, 11:13").count(), 2);
}

#[tokio::test]
async fn says_so_when_there_is_no_invite() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let page = app.get("/team").login_as(&admin).send().await.text();

    assert!(page.contains("1 person works in this team"));
    let invites = text(element(&page, "data-section", "invites"));
    assert_eq!(
        invites,
        "Invites One-time join links to this team, valid for 7 days No invites yet Create an invite link to add someone to this team."
    );
    assert_eq!(
        text(element(&page, "data-action", "create-invite")),
        "Create invite"
    );
}

#[tokio::test]
async fn removes_an_invite() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let invite = create_invite(&app, admin.id, |_| {}).await;

    // As a browser sends it: a POST that names the method.
    let response = app
        .post(&format!("/invites/{}?_method=DELETE", invite.id))
        .login_as(&admin)
        .csrf()
        .send()
        .await;
    assert_eq!(response.status, StatusCode::FOUND);
    assert_eq!(response.location(), Some("/team"));
    assert_eq!(response.flashed("success"), Some(json!("Invite removed")));
    assert!(
        Invite::find(&*app.core.db, invite.id)
            .await
            .unwrap()
            .is_none()
    );

    let again = app
        .delete(&format!("/invites/{}", invite.id))
        .login_as(&admin)
        .csrf()
        .send()
        .await;
    assert_redirect(&again, "/team");
    assert_eq!(again.flashed("error"), Some(json!("Invite not found")));
}

#[tokio::test]
async fn accepts_a_usable_invite_and_signs_in_the_new_member() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let invite = create_invite(&app, admin.id, |invite| {
        invite.email = "invited@example.com".into()
    })
    .await;

    let response = accept(&app, &invite.token, " Invited Member ", "password123").await;
    assert_redirect(&response, "/");
    assert_eq!(
        response.flashed("success"),
        Some(json!("Welcome to MyMCPs"))
    );

    let member = User::find_by_email(&*app.core.db, "invited@example.com")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(member.full_name.as_deref(), Some("Invited Member"));
    assert_eq!(
        Team::role_of(&*app.core.db, Team::ROOT_ID, member.id)
            .await
            .unwrap(),
        Some(TeamRole::Member)
    );
    assert!(member.verify_password("password123").await.unwrap());
    assert!(response.cookie(REMEMBER_COOKIE).is_some());
    let remembered: i64 =
        sqlx::query_scalar("select count(*) from `remember_me_tokens` where `tokenable_id` = ?")
            .bind(member.id)
            .fetch_one(&*app.core.db)
            .await
            .unwrap();
    assert_eq!(remembered, 1);
    let accepted = Invite::find(&*app.core.db, invite.id)
        .await
        .unwrap()
        .unwrap();
    assert!(accepted.is_accepted());

    // The link worked once.
    let again = accept(&app, &invite.token, "Someone Else", "password123").await;
    assert_redirect(&again, "/");
    assert_eq!(again.flashed("error"), Some(json!(INVALID_INVITE)));
    assert_eq!(count(&app, "select count(*) from `users`").await, 2);
}

#[tokio::test]
async fn stamps_the_session_created_by_accepting_an_invite() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let invite = create_invite(&app, admin.id, |invite| {
        invite.email = "invited@example.com".into()
    })
    .await;

    let response = accept(&app, &invite.token, "Invited Member", "password123").await;
    assert_eq!(response.status, StatusCode::FOUND);
    assert!(response.session().contains_key(SESSION_STAMP_KEY));

    let home = app.get("/").session(response.session()).send().await;
    assert_eq!(home.status, StatusCode::OK);
    assert!(home.text().contains("Welcome to MyMCPs"));
}

#[tokio::test]
async fn rejects_expired_invites() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let invite = create_invite(&app, admin.id, |invite| {
        invite.expires_at = Timestamp::now() - chrono::Duration::minutes(1);
    })
    .await;

    let response = app.get(&format!("/invite/{}", invite.token)).send().await;
    assert_redirect(&response, "/");
    assert_eq!(response.flashed("error"), Some(json!(INVALID_INVITE)));

    let posted = accept(&app, &invite.token, "Late Comer", "password123").await;
    assert_redirect(&posted, "/");
    assert_eq!(posted.flashed("error"), Some(json!(INVALID_INVITE)));
    assert_eq!(count(&app, "select count(*) from `users`").await, 1);
}

#[tokio::test]
async fn shows_the_form_behind_an_invite_link() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let invite = create_invite(&app, admin.id, |invite| {
        invite.email = "invited@example.com".into()
    })
    .await;
    let path = format!("/invite/{}", invite.token);

    let response = app.get(&path).send().await;
    assert_eq!(response.status, StatusCode::OK);
    let page = response.text();
    assert!(is_live(&page));
    assert!(page.contains("<title>Join MyMCPs · MyMCPs</title>"));
    let screen = element(&page, "data-screen", "invite");
    assert_eq!(heading(screen), "Join Root Team");
    assert!(text(screen).contains("You were invited as invited@example.com"));
    let fields = element(screen, "data-form", "account");
    for label in ["Full name", "Password", "Confirm password"] {
        assert!(input(fields, label).contains("value=\"\""), "{label}");
    }
    assert!(input(fields, "Password").contains("autocomplete=\"new-password\""));
    assert_eq!(
        text(element(screen, "data-action", "submit")),
        "Create account"
    );
    // The email comes from the invite.
    assert!(!page.contains("aria-label=\"Email\""));
    assert!(!page.contains("<form "));

    // The invite is for one address: someone signed in with another is
    // told so, and does not join.
    let other = app.get(&path).login_as(&admin).send().await;
    assert_redirect(&other, "/");
    assert_eq!(
        other.flashed("error"),
        Some(json!(
            "This invite is for invited@example.com. Sign in with that address to accept it."
        ))
    );
    let posted = app.post(&path).login_as(&admin).csrf().send().await;
    assert_redirect(&posted, "/");
    assert!(posted.flashed("error").is_some());
    assert!(
        Invite::find(&*app.core.db, invite.id)
            .await
            .unwrap()
            .unwrap()
            .is_usable()
    );
}

#[tokio::test]
async fn sends_an_invite_form_back_with_what_is_wrong() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let invite = create_invite(&app, admin.id, |invite| {
        invite.email = "invited@example.com".into()
    })
    .await;
    let path = format!("/invite/{}", invite.token);

    let response = app
        .post(&path)
        .csrf()
        .form(&[
            ("fullName", "Invited Member"),
            ("password", "short"),
            ("passwordConfirmation", "different"),
        ])
        .send()
        .await;
    assert_redirect(&response, &path);
    assert!(response.cookie(REMEMBER_COOKIE).is_none());

    let page = app
        .get(&path)
        .session(response.session())
        .send()
        .await
        .text();
    let fields = element(&page, "data-form", "account");
    assert!(
        text(element(fields, "role", "alert"))
            .contains("The password field must have at least 8 characters")
    );
    assert_eq!(
        field_error(fields, "Password").as_deref(),
        Some("The password field must have at least 8 characters")
    );
    assert!(input(fields, "Full name").contains("value=\"Invited Member\""));
    for label in ["Password", "Confirm password"] {
        assert!(input(fields, label).contains("value=\"\""), "{label}");
    }
    assert!(!page.contains("short") && !page.contains("different"));
    assert_eq!(count(&app, "select count(*) from `users`").await, 1);
    let untouched = Invite::find(&*app.core.db, invite.id)
        .await
        .unwrap()
        .unwrap();
    assert!(untouched.is_usable());
}

#[tokio::test]
async fn an_invite_for_an_address_that_has_an_account_is_accepted_by_signing_in() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let team = create_team(&app, "Research").await;
    join_team(&app, team.id, &admin, TeamRole::Owner).await;
    let invite = create_invite(&app, admin.id, |invite| {
        invite.email = "taken@example.com".into();
        invite.team_id = team.id;
        invite.role = TeamRole::Admin;
    })
    .await;
    let existing = create_member_with(&app, "taken@example.com").await;
    let path = format!("/invite/{}", invite.token);

    // Nobody makes a second account for the address, with the link or not:
    // the visitor is sent to sign in, and back to the invite afterwards.
    for response in [
        app.get(&path).send().await,
        accept(&app, &invite.token, "Second Account", "another-password").await,
    ] {
        assert_redirect(&response, "/login");
        assert_eq!(
            response.flashed("success"),
            Some(json!("Sign in as taken@example.com to join the team"))
        );
        assert_eq!(response.session().get("inviteReturnTo"), Some(&json!(path)));
        assert!(response.cookie(REMEMBER_COOKIE).is_none());
        assert!(!response.session().contains_key("auth_web"));
    }
    assert_eq!(count(&app, "select count(*) from `users`").await, 2);
    let stored = User::find(&*app.core.db, existing.id)
        .await
        .unwrap()
        .unwrap();
    assert!(stored.verify_password("password123").await.unwrap());
    let waiting = Invite::find(&*app.core.db, invite.id)
        .await
        .unwrap()
        .unwrap();
    assert!(waiting.is_usable());

    let sent = app.get(&path).send().await;
    let signed_in = app
        .post("/login")
        .session(sent.session())
        .csrf()
        .form(&[("email", "taken@example.com"), ("password", "password123")])
        .send()
        .await;
    assert_redirect(&signed_in, &path);

    // Signed in with the invited address: one button joins the team.
    let page = app.get(&path).session(signed_in.session()).send().await;
    assert_eq!(page.status, StatusCode::OK);
    let page = page.text();
    assert_eq!(heading(&page), "Join Research");
    assert!(page.contains("You were invited as taken@example.com, to join this team as admin."));
    let join = element(&page, "data-form", "join");
    assert_eq!(text(element(join, "data-action", "join")), "Join team");
    assert_eq!(
        attribute(element(join, "href", "/"), "aria-label"),
        Some("Not now")
    );
    assert!(!page.contains("aria-label=\"Password\""));

    let joined = app
        .post(&path)
        .session(signed_in.session())
        .csrf()
        .send()
        .await;
    assert_redirect(&joined, "/");
    assert_eq!(
        joined.flashed("success"),
        Some(json!("You joined the team"))
    );
    assert_eq!(
        Team::role_of(&*app.core.db, team.id, existing.id)
            .await
            .unwrap(),
        Some(TeamRole::Admin)
    );
    // They work in the team they joined, here and when they come back.
    assert_eq!(joined.session().get("currentTeam"), Some(&json!(team.id)));
    let stored = User::find(&*app.core.db, existing.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.current_team_id, Some(team.id));
    let used = Invite::find(&*app.core.db, invite.id)
        .await
        .unwrap()
        .unwrap();
    assert!(used.is_accepted());

    // The link worked once.
    let again = app
        .post(&path)
        .session(joined.session())
        .csrf()
        .send()
        .await;
    assert_eq!(again.flashed("error"), Some(json!(INVALID_INVITE)));
    assert_eq!(count(&app, "select count(*) from `users`").await, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_people_accepting_the_same_link_at_once_do_not_both_get_an_account() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let invite = create_invite(&app, admin.id, |invite| {
        invite.email = "invited@example.com".into()
    })
    .await;

    let responses = futures::future::join_all(
        (0..6).map(|_| accept(&app, &invite.token, "Invited Member", "password123")),
    )
    .await;

    let welcomed = responses
        .iter()
        .filter(|response| response.flashed("success") == Some(json!("Welcome to MyMCPs")))
        .count();
    let refused = responses
        .iter()
        .filter(|response| response.flashed("error") == Some(json!(INVALID_INVITE)))
        .count();
    assert_eq!((welcomed, refused), (1, 5));
    assert!(
        responses
            .iter()
            .all(|response| response.status == StatusCode::FOUND)
    );
    assert_eq!(
        responses
            .iter()
            .filter(|response| response.cookie(REMEMBER_COOKIE).is_some())
            .count(),
        1
    );
    assert_eq!(count(&app, "select count(*) from `users`").await, 2);
}

#[tokio::test]
async fn removing_a_member_revokes_their_tokens_and_keeps_their_account() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let member = create_member(&app).await;
    let mcp = create_mcp(&app, member.id, |_| {}).await;
    let mut token = AccessToken {
        name: "Member token".into(),
        token_prefix: "mmcp_test".into(),
        token_hash: mymcps_core::crypto::sha256_hex("member token"),
        created_by: member.id,
        team_id: Team::ROOT_ID,
        ..Default::default()
    };
    token.insert(&*app.core.db).await.unwrap();
    let mut revoked_earlier = AccessToken {
        name: "Revoked earlier".into(),
        token_prefix: "mmcp_old".into(),
        token_hash: mymcps_core::crypto::sha256_hex("revoked earlier"),
        created_by: member.id,
        revoked_at: Some(Timestamp::now() - chrono::Duration::days(3)),
        team_id: Team::ROOT_ID,
        ..Default::default()
    };
    revoked_earlier.insert(&*app.core.db).await.unwrap();
    // A token of theirs in another team is none of this team's business.
    let other_team = create_team(&app, "Elsewhere").await;
    join_team(&app, other_team.id, &member, TeamRole::Member).await;
    let mut elsewhere = AccessToken {
        name: "Elsewhere".into(),
        token_prefix: "mmcp_else".into(),
        token_hash: mymcps_core::crypto::sha256_hex("elsewhere"),
        created_by: member.id,
        team_id: other_team.id,
        ..Default::default()
    };
    elsewhere.insert(&*app.core.db).await.unwrap();

    let response = app
        .delete(&format!("/members/{}", member.id))
        .login_as(&admin)
        .csrf()
        .send()
        .await;
    assert_redirect(&response, "/team");
    assert_eq!(response.flashed("success"), Some(json!("Member removed")));

    let db = &*app.core.db;
    // Out of the team, with their account and their other team.
    assert!(User::find(db, member.id).await.unwrap().is_some());
    assert_eq!(
        Team::role_of(db, Team::ROOT_ID, member.id).await.unwrap(),
        None
    );
    assert_eq!(
        Team::role_of(db, other_team.id, member.id).await.unwrap(),
        Some(TeamRole::Member)
    );
    // What they made in the team stays in it, and their tokens stop working.
    let kept = Mcp::find(db, mcp.id).await.unwrap().unwrap();
    assert_eq!((kept.team_id, kept.created_by), (Team::ROOT_ID, member.id));
    assert!(
        AccessToken::find(db, token.id)
            .await
            .unwrap()
            .unwrap()
            .is_revoked()
    );
    assert!(
        !AccessToken::find(db, elsewhere.id)
            .await
            .unwrap()
            .unwrap()
            .is_revoked()
    );
    // A token revoked before keeps the date it was revoked on.
    let earlier = AccessToken::find(db, revoked_earlier.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(earlier.revoked_at, revoked_earlier.revoked_at);

    // They are still signed in, and no longer see the team.
    let home = app.get("/team").login_as(&member).send().await.text();
    assert_eq!(heading(&home), "Elsewhere");
    assert!(!home.contains("Root Team"));
}

#[tokio::test]
async fn nobody_removes_themselves_from_a_team() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    let response = app
        .delete(&format!("/members/{}", admin.id))
        .login_as(&admin)
        .csrf()
        .send()
        .await;
    assert_redirect(&response, "/team");
    assert_eq!(
        response.flashed("error"),
        Some(json!("You cannot remove yourself from a team"))
    );
    assert_eq!(
        Team::role_of(&*app.core.db, Team::ROOT_ID, admin.id)
            .await
            .unwrap(),
        Some(TeamRole::Admin)
    );
}

#[tokio::test]
async fn an_admin_can_remove_another_admin() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let other = create_admin(&app).await;

    let response = app
        .post(&format!("/members/{}?_method=DELETE", other.id))
        .login_as(&admin)
        .csrf()
        .send()
        .await;
    assert_eq!(response.location(), Some("/team"));
    assert_eq!(response.flashed("success"), Some(json!("Member removed")));
    assert_eq!(
        Team::role_of(&*app.core.db, Team::ROOT_ID, other.id)
            .await
            .unwrap(),
        None
    );

    // The account they keep had no other team: it gets its personal one.
    let page = app.get("/team").login_as(&other).send().await;
    assert_eq!(page.status, StatusCode::OK);
    assert_eq!(heading(&page.text()), "Test User's Team");
}

// --- route params: lookups ---

#[tokio::test]
async fn an_id_that_is_not_a_number_is_answered_like_a_missing_record() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    for (path, message) in [
        ("/invites/abc", "Invite not found"),
        ("/invites/1.5", "Invite not found"),
        ("/invites/999999", "Invite not found"),
        ("/members/abc", "Member not found"),
        ("/members/-3", "Member not found"),
        ("/members/999999", "Member not found"),
    ] {
        let response = app.delete(path).login_as(&admin).csrf().send().await;
        assert_redirect(&response, "/team");
        assert_eq!(response.flashed("error"), Some(json!(message)), "{path}");
    }
}

#[tokio::test]
async fn an_invite_link_with_a_malformed_token_is_refused_like_an_unknown_one() {
    let app = TestApp::new().await;
    create_admin(&app).await;
    let unknown = Invite::generate_token();
    for token in ["not-a-token", unknown.as_str()] {
        let response = app.get(&format!("/invite/{token}")).send().await;
        assert_redirect(&response, "/");
        assert_eq!(
            response.flashed("error"),
            Some(json!(INVALID_INVITE)),
            "{token}"
        );

        let posted = accept(&app, token, "Nobody", "password123").await;
        assert_redirect(&posted, "/");
        assert_eq!(posted.flashed("error"), Some(json!(INVALID_INVITE)));
    }
    assert_eq!(count(&app, "select count(*) from `users`").await, 1);
}

#[tokio::test]
async fn an_invite_link_with_its_token_still_opens() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let invite = create_invite(&app, admin.id, |_| {}).await;

    let response = app.get(&format!("/invite/{}", invite.token)).send().await;
    assert_eq!(response.status, StatusCode::OK);
}

// --- missing public app URL ---

#[tokio::test]
async fn shows_the_warning_and_omits_invite_links_without_a_public_url() {
    let app = TestApp::with_config(|config| config.app_url = None).await;
    let admin = create_admin(&app).await;
    let invite = create_invite(&app, admin.id, |_| {}).await;

    let response = app.get("/team").login_as(&admin).send().await;
    assert_eq!(response.status, StatusCode::OK);
    let page = response.text();
    assert!(text(&page).contains(
        "Set APP_URL to enable public links Define APP_URL as this instance’s public HTTPS origin, then redeploy."
    ));
    let copy = button(element(&page, "data-section", "invites"), "Copy link").unwrap();
    assert!(copy.contains("aria-disabled=\"true\""));
    assert!(copy.contains("Set APP_URL to enable public links"));
    assert!(!page.contains("data-copy="));
    assert!(!page.contains(&invite.token));

    // A new invite has no link to show either: the toast says it exists.
    let created = create(&app, &admin, "new-member@example.com").await;
    assert_eq!(created.flashed("success"), Some(json!("Invite created")));
    let page = app
        .get("/team")
        .session(created.session())
        .send()
        .await
        .text();
    assert!(find(&page, "data-dialog", "invite-created").is_none());
    assert!(toasts(&page).contains("Invite created"));
}

#[tokio::test]
async fn builds_invite_links_from_the_public_url_without_its_trailing_slash() {
    let app =
        TestApp::with_config(|config| config.app_url = Some("https://mcp.example.com/".into()))
            .await;
    let admin = create_admin(&app).await;
    let invite = create_invite(&app, admin.id, |_| {}).await;

    let page = app.get("/team").login_as(&admin).send().await.text();
    assert!(page.contains(&format!(
        "data-copy=\"https://mcp.example.com/invite/{}\"",
        invite.token
    )));
}

#[tokio::test]
async fn two_invites_for_the_same_address_at_once_make_one() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    let (first, second) = tokio::join!(
        create(&app, &admin, "twice@example.com"),
        create(&app, &admin, "twice@example.com"),
    );
    assert_redirect(&first, "/team");
    assert_redirect(&second, "/team");
    assert_eq!(count(&app, "select count(*) from `invites`").await, 1);
}

#[tokio::test]
async fn an_invite_of_someone_removed_from_the_team_lets_nobody_in() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let sent = create_invite(&app, admin.id, |invite| {
        invite.email = "kept@example.com".into();
        invite.role = TeamRole::Admin;
    })
    .await;
    let accepted = create_invite(&app, admin.id, |invite| {
        invite.email = "joined@example.com".into();
        invite.accepted_at = Some(Timestamp::now());
    })
    .await;
    // Removing them took their pending invite.
    let mut transaction = app.core.db.begin().await.unwrap();
    Team::detach(&mut transaction, Team::ROOT_ID, admin.id)
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    assert!(
        Invite::find(&*app.core.db, sent.id)
            .await
            .unwrap()
            .is_none()
    );
    // What was accepted is history, and stays.
    assert!(
        Invite::find(&*app.core.db, accepted.id)
            .await
            .unwrap()
            .is_some()
    );

    // An invite of theirs that is somehow still there is refused too.
    let stray = create_invite(&app, admin.id, |invite| {
        invite.email = "stray@example.com".into();
        invite.role = TeamRole::Admin;
    })
    .await;
    let response = accept(&app, &stray.token, "Stray", "password123").await;
    assert_redirect(&response, "/");
    assert_eq!(response.flashed("error"), Some(json!(INVALID_INVITE)));
    assert!(
        User::find_by_email(&*app.core.db, "stray@example.com")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn an_invite_for_a_role_its_sender_no_longer_has_lets_nobody_in() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let invite = create_invite(&app, admin.id, |invite| {
        invite.email = "climber@example.com".into();
        invite.role = TeamRole::Admin;
    })
    .await;
    // Demoted to a member, who may give no role.
    sqlx::query("update `team_user` set `role` = ? where `team_id` = ? and `user_id` = ?")
        .bind(TeamRole::Member)
        .bind(Team::ROOT_ID)
        .bind(admin.id)
        .execute(&*app.core.db)
        .await
        .unwrap();

    let shown = app.get(&format!("/invite/{}", invite.token)).send().await;
    assert_redirect(&shown, "/");
    let response = accept(&app, &invite.token, "Climber", "password123").await;
    assert_redirect(&response, "/");
    assert_eq!(response.flashed("error"), Some(json!(INVALID_INVITE)));
    assert!(
        User::find_by_email(&*app.core.db, "climber@example.com")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !Invite::find(&*app.core.db, invite.id)
            .await
            .unwrap()
            .unwrap()
            .is_accepted()
    );
}
