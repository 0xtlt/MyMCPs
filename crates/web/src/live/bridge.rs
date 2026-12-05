//! What joins a screen to the rest of the server: who is looking, the
//! runtime the server's async code runs on, and the session and cookies a
//! handler writes, which the socket then gives to the browser.

use std::future::Future;
use std::time::Duration;

use axum::body::to_bytes;
use axum::response::Response;
use http::StatusCode;
use http::header::LOCATION;
use mymcps_core::models::{Membership, User};
use prism::{AsyncApp, Cookie};
use serde_json::{Map, Value};

use crate::cookies::Cookies;
use crate::forms::FormState;
use crate::session::Session;
use crate::state::AppState;
use crate::views::shell::PageContext;

/// Who looks at a screen, as the layers of the request saw them: the page
/// request during the first paint, the socket handshake in the live session.
#[derive(Clone)]
pub struct Viewer {
    pub state: AppState,
    /// The runtime of the server. Screens run on threads of their own (the
    /// page on the blocking pool, the session on its thread, work on
    /// Prism's background pool), where they wait on it.
    pub runtime: tokio::runtime::Handle,
    /// What every page needs: the user, their team, the flashed messages,
    /// the count of approvals that wait.
    pub page: PageContext,
    /// The form the previous request sent back with its errors, flashed.
    pub form: FormState,
    /// Everything the previous request flashed: which dialog a refused form
    /// belongs to, the invite just created, recovery codes or a token shown
    /// once. Read once, by the page request: the handshake no longer carries
    /// it.
    pub flashed: Map<String, Value>,
    /// The browser's session as the request carried it.
    pub session: Map<String, Value>,
    pub cookie_header: Option<String>,
    pub client_ip: String,
    /// Whether the cookies the server sets are `Secure`.
    pub secure_cookies: bool,
}

impl Viewer {
    pub fn user(&self) -> Option<&User> {
        self.page.user.as_ref()
    }

    pub fn team(&self) -> Option<&Membership> {
        self.page.team.as_ref()
    }

    pub fn is_admin(&self) -> bool {
        self.page.is_team_admin()
    }

    /// The team, only when someone is signed in and administers it. The
    /// socket serves every screen, so the screens an administrator alone
    /// may see check this, not [`team`](Self::team).
    pub fn admin_team(&self) -> Option<&Membership> {
        self.user()?;
        self.team().filter(|membership| membership.role.is_admin())
    }

    /// The id of [`admin_team`](Self::admin_team).
    pub fn admin_team_id(&self) -> Option<i64> {
        self.admin_team().map(|membership| membership.team.id)
    }

    /// [`admin_team`](Self::admin_team), read again from the database: the
    /// handshake may be older than a change of role. For what writes.
    pub fn admin_team_now(&self) -> Option<Membership> {
        self.current()?.admin_team().cloned()
    }

    /// The viewer as the database has them now. The socket handshake is
    /// read once, and a socket may stay open for hours: a screen built or
    /// an action run later reads the account again.
    ///
    /// `None` once the snapshot no longer holds: the account is gone, its
    /// sessions were ended (a sign-out elsewhere, a new password: the
    /// `session_version` moved on), or it left the team it works in. The
    /// page of the path then answers through its guards. A visitor has
    /// nothing to read again.
    pub fn current(&self) -> Option<Viewer> {
        let Some(snapshot) = self.user() else {
            return Some(self.clone());
        };
        let db = &*self.state.core.db;
        let (user, teams) = self.block_on(async {
            let user = User::find(db, snapshot.id).await.ok().flatten()?;
            let teams = mymcps_core::models::Team::memberships(db, user.id)
                .await
                .ok()?;
            Some((user, teams))
        })?;
        if user.session_version != snapshot.session_version {
            return None;
        }
        let team = match self.team() {
            Some(working_in) => Some(
                teams
                    .iter()
                    .find(|membership| membership.team.id == working_in.team.id)?
                    .clone(),
            ),
            None => None,
        };
        let mut fresh = self.clone();
        fresh.page.super_admin = user.is_super_admin;
        fresh.page.user = Some(user);
        fresh.page.teams = teams;
        fresh.page.team = team;
        Some(fresh)
    }

    /// The person's membership of the team they work in, as
    /// [`current`](Self::current) reads it: `None` once the account is gone,
    /// its sessions were ended, or it left the team. The handshake may be
    /// older than any of these, or than a change of role. For what reads or
    /// writes what a member may see.
    pub fn team_now(&self) -> Option<Membership> {
        self.current()?.team().cloned()
    }

    /// [`page`](Self::page) as [`current`](Self::current) reads it: what a
    /// handler the screen calls checks the user and the role against.
    /// `None` once the snapshot no longer holds or the person works in no
    /// team.
    pub fn page_now(&self) -> Option<PageContext> {
        let now = self.current()?;
        now.team()?;
        Some(now.page)
    }

    /// The UTC offset of the browser (`+02:00`), from the cookie Prism's
    /// client keeps: the zone times are shown in until a page names one.
    pub fn browser_zone(&self) -> Option<String> {
        crate::live::home::browser_offset(self.cookie_header.as_deref())
    }

    /// The zone of [`browser_zone`](Self::browser_zone), UTC when unknown.
    pub fn zone(&self) -> crate::routes::analytics::Zone {
        crate::routes::analytics::resolve_time_zone(self.browser_zone().as_deref()).1
    }

    /// Runs the server's async code from a screen's thread. Never from a
    /// thread of the runtime itself: screens are not.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    /// The browser's session and cookies, for a handler to read and write.
    /// What it writes reaches the browser through [`set_cookies`].
    pub fn browser(&self) -> Browser {
        Browser {
            session: Session::from_values(self.session.clone()),
            cookies: Cookies::parse(self.cookie_header.as_deref(), self.secure_cookies),
            secure: self.secure_cookies,
        }
    }
}

/// A browser's session and cookies, written by a handler outside of a request.
#[derive(Clone)]
pub struct Browser {
    pub session: Session,
    pub cookies: Cookies,
    secure: bool,
}

impl Browser {
    /// The cookies to give the browser: the session, sealed as the session
    /// layer seals it, and every cookie the handler set.
    pub fn outgoing(&self, state: &AppState) -> Vec<Cookie> {
        self.session.write(&state.core, &self.cookies);
        self.cookies
            .take_outgoing()
            .iter()
            .filter_map(|header| set_cookie_to_prism(header, self.secure))
            .collect()
    }
}

/// `name=value; Max-Age=…; Path=/; HttpOnly; SameSite=Lax[; Secure]`, as
/// [`Cookies::set`] writes it, as a Prism cookie. The value is already
/// percent-encoded.
fn set_cookie_to_prism(header: &str, secure: bool) -> Option<Cookie> {
    let mut parts = header.split(';').map(str::trim);
    let (name, value) = parts.next()?.split_once('=')?;
    let max_age = parts
        .find_map(|attribute| attribute.strip_prefix("Max-Age="))
        .and_then(|seconds| seconds.parse::<u64>().ok());
    let cookie = match max_age {
        Some(0) => Cookie::remove(name),
        Some(seconds) => Cookie::new(name, value).max_age(Duration::from_secs(seconds)),
        None => Cookie::new(name, value),
    };
    Some(cookie.path("/").http_only(true).secure(secure))
}

/// Gives the browser `cookies`, one after the other, then loads `path` as a
/// page: the pages drawn by the server read the new session at once.
pub async fn set_cookies_and_open(
    cx: &AsyncApp,
    cookies: Vec<Cookie>,
    path: String,
) -> Result<(), String> {
    for cookie in cookies {
        cx.set_cookie(cookie)
            .await
            .map_err(|error| error.to_string())?;
    }
    cx.update(|cx| cx.open_url(path));
    Ok(())
}

/// What a handler answered, read back by a screen.
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: StatusCode,
    /// Where it sends the browser: its redirect, or the `X-Location` the
    /// page script follows.
    pub location: Option<String>,
    pub body: String,
}

impl Answer {
    pub async fn read(response: Response) -> Self {
        let status = response.status();
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        };
        let location = header(LOCATION.as_str()).or_else(|| header("x-location"));
        let body = to_bytes(response.into_body(), 1 << 20)
            .await
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default();
        Self {
            status,
            location,
            body,
        }
    }

    /// The `message` of a JSON answer.
    pub fn message(&self) -> Option<String> {
        serde_json::from_str::<Value>(&self.body)
            .ok()?
            .get("message")?
            .as_str()
            .map(str::to_string)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_cookies_the_server_sets() {
        let session = set_cookie_to_prism(
            "mymcps_session=e%3Agcm.v1%3Aabc; Max-Age=7200; Path=/; HttpOnly; SameSite=Lax; Secure",
            true,
        )
        .unwrap();
        assert_eq!(session.name(), "mymcps_session");
        assert!(session.check().is_ok());
        let header = session.to_header();
        assert!(
            header.starts_with("mymcps_session=e%3Agcm.v1%3Aabc"),
            "{header}"
        );
        assert!(header.contains("Max-Age=7200"), "{header}");

        let cleared = set_cookie_to_prism(
            "remember_web=; Max-Age=0; Path=/; HttpOnly; SameSite=Lax",
            false,
        )
        .unwrap();
        assert!(cleared.check().is_ok());
        assert!(
            cleared.to_header().contains("Max-Age=0"),
            "{}",
            cleared.to_header()
        );
        assert!(!cleared.to_header().contains("Secure"));
    }
}
