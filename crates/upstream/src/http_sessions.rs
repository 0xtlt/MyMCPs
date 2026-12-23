//! The sessions HTTP MCPs open, kept from one tool call to the next.
//!
//! A Streamable HTTP server may answer the handshake with an
//! `Mcp-Session-Id`, and remember what was done in that session: a tool that
//! must be called before another one, a project that was selected. An agent
//! that runs each call in a process of its own, as the CLI does, meets the
//! gateway anew every time. The gateway therefore keeps the session, and the
//! next call of the same access token to the same MCP goes on with it.
//!
//! What is kept is the name of the session, never a connection. It is held in
//! memory only, and it is not a permission: the access token, the MCPs it may
//! use and the approval of a call are checked before any of this is reached.
//!
//! - A session belongs to one grant ([`SessionOwner`]) and one MCP, and to
//!   the exact way that MCP was reached (`HttpTarget::fingerprint`): its
//!   URL, its tailnet and the credentials that were sent. When any of these
//!   changed, a renewed OAuth access token included, the session is dropped.
//! - It ends once unused for [`HttpSessionLimits::idle`], or after
//!   [`HttpSessionLimits::lifetime`]. Over [`HttpSessionLimits::capacity`],
//!   the one that was unused the longest makes room.
//! - The server is asked whether it still knows the session (`ping`) before a
//!   call goes on with it. If not, the call opens another one. The call itself
//!   is sent once, whatever happens to it: it may have had an effect.
//!
//! A server that opens no session is asked nothing more than before.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use mymcps_core::Timestamp;
use mymcps_core::models::{AccessToken, Mcp};
use mymcps_mcp::client::{ClientError, HttpSession};
use mymcps_mcp::error_code;
use tokio::time::Instant;

use crate::Upstream;
use crate::error::UpstreamError;
use crate::http_client::ConnectedHttpUpstream;

/// How long a server may take to say that it still knows a session.
const PING_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the sessions of HTTP MCPs are kept, and how many of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpSessionLimits {
    /// How long a session is kept without a call.
    pub idle: Duration,
    /// How long a session is kept, however much it is used.
    pub lifetime: Duration,
    /// How many sessions are kept at a time, of every access token.
    pub capacity: usize,
}

impl Default for HttpSessionLimits {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(30 * 60),
            lifetime: Duration::from_secs(8 * 60 * 60),
            capacity: 1024,
        }
    }
}

/// Whose calls may share a session: one access token of one person in one
/// team. An OAuth grant keeps its sessions when its tokens are refreshed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionOwner {
    access_token_id: i64,
    /// Tells a grant from another one that has its id after a restore.
    granted_at: Timestamp,
    user_id: i64,
    team_id: i64,
}

impl From<&AccessToken> for SessionOwner {
    fn from(token: &AccessToken) -> Self {
        Self {
            access_token_id: token.id,
            granted_at: token.created_at,
            user_id: token.created_by,
            team_id: token.team_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    owner: SessionOwner,
    mcp_id: i64,
}

#[derive(Debug)]
struct Kept {
    session: HttpSession,
    fingerprint: String,
    opened_at: Instant,
    used_at: Instant,
}

#[derive(Debug, Default)]
pub(crate) struct HttpSessions {
    limits: HttpSessionLimits,
    kept: Mutex<HashMap<Key, Kept>>,
}

impl HttpSessions {
    pub fn new(limits: HttpSessionLimits) -> Self {
        Self {
            limits,
            kept: Mutex::default(),
        }
    }

    /// The sessions that have not expired at `now`.
    fn current(&self, now: Instant) -> MutexGuard<'_, HashMap<Key, Kept>> {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        kept.retain(|_, entry| {
            now.saturating_duration_since(entry.used_at) < self.limits.idle
                && now.saturating_duration_since(entry.opened_at) < self.limits.lifetime
        });
        kept
    }

    /// The session to go on with. One that was opened in another way is dropped.
    fn find(&self, key: &Key, fingerprint: &str, now: Instant) -> Option<HttpSession> {
        let mut kept = self.current(now);
        let entry = kept.get_mut(key)?;
        if entry.fingerprint != fingerprint {
            kept.remove(key);
            return None;
        }
        entry.used_at = now;
        Some(entry.session.clone())
    }

    /// Keep a session that was just opened, and return the one to call in.
    /// It is another one when a call made at the same time was first to open
    /// it: both calls then share that one, whatever the order they end in.
    fn keep(
        &self,
        key: &Key,
        fingerprint: &str,
        session: HttpSession,
        now: Instant,
    ) -> HttpSession {
        let mut kept = self.current(now);
        if let Some(entry) = kept.get_mut(key)
            && entry.fingerprint == fingerprint
        {
            entry.used_at = now;
            return entry.session.clone();
        }
        kept.remove(key);
        if kept.len() >= self.limits.capacity {
            let oldest = kept
                .iter()
                .min_by_key(|(_, entry)| entry.used_at)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                kept.remove(&oldest);
            }
        }
        if self.limits.capacity > 0 {
            kept.insert(
                key.clone(),
                Kept {
                    session: session.clone(),
                    fingerprint: fingerprint.to_owned(),
                    opened_at: now,
                    used_at: now,
                },
            );
        }
        session
    }

    fn mark_used(&self, key: &Key, session: &HttpSession, now: Instant) {
        if let Some(entry) = self.current(now).get_mut(key)
            && entry.session.is(session)
        {
            entry.used_at = now;
        }
    }

    /// Drop a session, unless another one took its place.
    fn forget(&self, key: &Key, session: &HttpSession, now: Instant) {
        let mut kept = self.current(now);
        if kept.get(key).is_some_and(|entry| entry.session.is(session)) {
            kept.remove(key);
        }
    }

    pub fn forget_mcp(&self, mcp_id: i64) {
        self.current(Instant::now())
            .retain(|key, _| key.mcp_id != mcp_id);
    }
}

/// A connection for one tool call, and the kept session it is in.
pub(crate) struct CallConnection {
    pub connected: ConnectedHttpUpstream,
    lease: Option<Lease>,
}

struct Lease {
    sessions: Arc<HttpSessions>,
    key: Key,
    session: HttpSession,
    /// The session was opened by another call.
    resumed: bool,
}

impl CallConnection {
    /// Decide from how the call went whether the next one may go on with the
    /// session. An answer of the server, even an error, says the session
    /// works. Without one, nothing is known of it any more.
    pub fn settle<T>(&self, result: &Result<T, ClientError>, timeout: Duration) {
        let Some(lease) = &self.lease else {
            return;
        };
        let answered = match result {
            Ok(_) | Err(ClientError::InvalidResult(_)) => true,
            Err(ClientError::Mcp(error)) => {
                !error.is_timeout_after(timeout) && error.code != error_code::CONNECTION_CLOSED
            }
            Err(_) => false,
        };
        let now = Instant::now();
        if answered && self.connected.transport.is_in(&lease.session) {
            lease.sessions.mark_used(&lease.key, &lease.session, now);
        } else {
            lease.sessions.forget(&lease.key, &lease.session, now);
        }
    }

    /// The failure of the call, for a call that failed otherwise than with a
    /// timeout or HTTP 401.
    pub fn failure(&self, error: ClientError) -> UpstreamError {
        // What the protocol answers for a session that is over.
        if self.lease.as_ref().is_some_and(|lease| lease.resumed)
            && error.http_status() == Some(404)
        {
            return UpstreamError::SessionEnded;
        }
        self.connected.failure(error)
    }
}

impl Upstream {
    /// Connect to an HTTP MCP for one tool call: in the session the calls of
    /// `owner` left open, when the server still knows it, or else in one that
    /// is kept for the next call. Without an owner, no session is kept.
    pub(crate) async fn connect_for_call(
        &self,
        mcp: &mut Mcp,
        owner: Option<&SessionOwner>,
    ) -> Result<CallConnection, UpstreamError> {
        let target = self.http_target(mcp).await?;
        let Some(owner) = owner else {
            return Ok(CallConnection {
                connected: self.open_http_session(&target, mcp).await?,
                lease: None,
            });
        };
        let key = Key {
            owner: owner.clone(),
            mcp_id: mcp.id,
        };
        let sessions = &self.http_sessions;
        let in_session = |connected, session, resumed| CallConnection {
            connected,
            lease: Some(Lease {
                sessions: Arc::clone(sessions),
                key: key.clone(),
                session,
                resumed,
            }),
        };

        if let Some(session) = sessions.find(&key, target.fingerprint(), Instant::now()) {
            let connected = target.resume(&session).await?;
            if still_knows(&connected, &session).await {
                return Ok(in_session(connected, session, true));
            }
            connected.close().await;
            sessions.forget(&key, &session, Instant::now());
            tracing::debug!(
                mcp_id = mcp.id,
                "The MCP server no longer knows the session of an earlier call: opening another one"
            );
        }

        let connected = self.open_http_session(&target, mcp).await?;
        let Some(opened) = connected.client.session(&connected.transport) else {
            return Ok(CallConnection {
                connected,
                lease: None,
            });
        };
        let session = sessions.keep(&key, target.fingerprint(), opened.clone(), Instant::now());
        if session.is(&opened) {
            return Ok(in_session(connected, session, false));
        }
        connected.close().await;
        Ok(in_session(target.resume(&session).await?, session, true))
    }
}

/// Whether the server of a resumed session still knows it. The question has
/// no effect there. A server that does not know `ping` knows the session: it
/// refuses one it does not know before it reads the message.
async fn still_knows(connected: &ConnectedHttpUpstream, session: &HttpSession) -> bool {
    let known = match connected.client.ping_within(PING_TIMEOUT).await {
        Ok(()) => true,
        Err(error) => error.mcp_code() == Some(error_code::METHOD_NOT_FOUND),
    };
    known && connected.transport.is_in(session)
}
