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
//!   call goes on with it. If it does not, the call opens another one. If it
//!   is too busy to say, the call is not sent and the session is kept: another
//!   one would have lost what the agent did in it, without a word.
//! - The call itself is sent once, whatever happens to it: it may have had an
//!   effect. One that failed keeps the session, unless the server said the
//!   session is over or refused the access.
//!
//! A server that opens no session is asked nothing more than before.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use mymcps_core::Timestamp;
use mymcps_core::crypto::Encryption;
use mymcps_core::models::{AccessToken, Mcp};
use mymcps_mcp::client::{ClientError, HttpSession, TransportError};
use mymcps_mcp::error_code;
use tokio::time::Instant;

use crate::Upstream;
use crate::error::UpstreamError;
use crate::http_client::ConnectedHttpUpstream;

/// How long a server may take to say that it still knows a session.
///
/// Long enough for one that finishes another request first, or wakes up: a
/// call that is given up here has already used its approval. Short enough for
/// the agent to be told: by default its client waits 60 seconds for a call
/// with the MCP SDKs, and 120 with `mymcp`. It comes before the tool call
/// timeout of the MCP, and is not taken from it.
const PING_TIMEOUT: Duration = Duration::from_secs(30);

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

    fn all(&self) -> MutexGuard<'_, HashMap<Key, Kept>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The sessions that have not expired at `now`.
    fn current(&self, now: Instant) -> MutexGuard<'_, HashMap<Key, Kept>> {
        let mut kept = self.all();
        kept.retain(|_, entry| {
            now.saturating_duration_since(entry.used_at) < self.limits.idle
                && now.saturating_duration_since(entry.opened_at) < self.limits.lifetime
        });
        kept
    }

    /// The session to go on with. One that was opened in another way is
    /// dropped. Finding it is not using it: a session the server never
    /// confirms again expires like one nobody asks for.
    fn find(&self, key: &Key, fingerprint: &str, now: Instant) -> Option<HttpSession> {
        let mut kept = self.current(now);
        let entry = kept.get(key)?;
        if entry.fingerprint != fingerprint {
            kept.remove(key);
            return None;
        }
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

    /// The server answered in the session, which was not over when it was
    /// asked, even if the answer came after the session would have expired.
    fn mark_used(&self, key: &Key, session: &HttpSession, now: Instant) {
        if let Some(entry) = self.all().get_mut(key)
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
    /// session. A call that failed, or got no answer, does not say that the
    /// session is over: it is kept, and the next call asks the server first.
    /// It is dropped when the server said it is over, named another one, or
    /// refused the access.
    pub fn settle<T>(&self, result: &Result<T, ClientError>) {
        let Some(lease) = &self.lease else {
            return;
        };
        let status = result.as_ref().err().and_then(ClientError::http_status);
        let dropped = matches!(status, Some(401 | 403 | 404))
            || !self.connected.transport.is_in(&lease.session);
        let now = Instant::now();
        if dropped {
            lease.sessions.forget(&lease.key, &lease.session, now);
        } else {
            lease.sessions.mark_used(&lease.key, &lease.session, now);
        }
    }

    /// The failure of the call, for a call that failed otherwise than with a
    /// timeout or HTTP 401.
    pub fn failure(&self, encryption: &Encryption, mcp: &Mcp, error: ClientError) -> UpstreamError {
        // What the protocol answers for a session that is over.
        if self.lease.as_ref().is_some_and(|lease| lease.resumed)
            && error.http_status() == Some(404)
        {
            return UpstreamError::SessionEnded;
        }
        self.connected.failure(encryption, mcp, error)
    }
}

impl Upstream {
    /// Connect to an HTTP MCP for one tool call: in the session the calls of
    /// `owner` left open, when the server still knows it, or else in one that
    /// is kept for the next call. Without an owner, no session is kept.
    ///
    /// Fails with [`UpstreamError::SessionUnconfirmed`] when the server does
    /// not say whether it knows the session.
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
            let answer = connected.client.ping_within(PING_TIMEOUT).await;
            let standing = standing(&answer, connected.transport.is_in(&session));
            if standing == Standing::Known {
                sessions.mark_used(&key, &session, Instant::now());
                return Ok(in_session(connected, session, true));
            }
            connected.close().await;
            if let (Standing::Unconfirmed(reason), Err(error)) = (standing, answer) {
                let failure = connected.failure(&self.core.encryption, mcp, error);
                return Err(UpstreamError::SessionUnconfirmed {
                    reason,
                    failure: Arc::new(failure),
                });
            }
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

/// What the server of a resumed session says of it.
#[derive(Debug, PartialEq, Eq)]
enum Standing {
    Known,
    Over,
    /// It did not say, and why, in words that quote nothing it said.
    Unconfirmed(String),
}

/// Read the answer to the `ping` sent in a resumed session. `named`: the
/// server named no other session in it.
///
/// A ping carries nothing that can be wrong but the session. So an HTTP 400
/// refuses the session, as 404 does: servers written after the examples of
/// the SDKs answer 400 for one they do not know. One that does not know
/// `ping` knows the session: it refuses one it does not know before it reads
/// the message. An access that is refused is over too, and the handshake that
/// follows says so.
fn standing(answer: &Result<(), ClientError>, named: bool) -> Standing {
    let error = match answer {
        Ok(()) if named => return Standing::Known,
        Ok(()) => return Standing::Over,
        Err(error) => error,
    };
    let reason = match error {
        ClientError::Mcp(error) if error.is_timeout_after(PING_TIMEOUT) => {
            format!("no answer within {} seconds", PING_TIMEOUT.as_secs())
        }
        ClientError::Mcp(error) => match error.code {
            error_code::METHOD_NOT_FOUND if named => return Standing::Known,
            // From a server, what the SDKs say of a session they do not find.
            error_code::REQUEST_TIMEOUT => return Standing::Over,
            // The failures a server defines itself, and its internal error.
            code @ (-32099..=-32000 | error_code::INTERNAL_ERROR) => {
                format!("JSON-RPC error {code}")
            }
            _ => return Standing::Over,
        },
        ClientError::Transport(TransportError::Http(_)) => "the request failed".to_owned(),
        error => match error.http_status() {
            Some(status @ (408 | 425 | 429 | 500..=599)) => format!("HTTP {status}"),
            _ => return Standing::Over,
        },
    };
    Standing::Unconfirmed(reason)
}

#[cfg(test)]
mod tests {
    use mymcps_mcp::McpError;

    use super::*;

    #[test]
    fn a_session_is_over_only_when_the_server_says_so() {
        let http = |code| {
            ClientError::from(TransportError::StreamableHttp {
                code,
                message: String::new(),
            })
        };
        let rpc = |code| ClientError::from(McpError::new(code, "said"));
        let unconfirmed = |reason: &str| Standing::Unconfirmed(reason.to_owned());
        for (error, expected) in [
            (http(400), Standing::Over),
            (http(401), Standing::Over),
            (http(403), Standing::Over),
            (http(404), Standing::Over),
            (http(408), unconfirmed("HTTP 408")),
            (http(429), unconfirmed("HTTP 429")),
            (http(500), unconfirmed("HTTP 500")),
            (http(599), unconfirmed("HTTP 599")),
            (rpc(-32601), Standing::Known),
            (rpc(-32001), Standing::Over),
            (rpc(-32000), unconfirmed("JSON-RPC error -32000")),
            (rpc(-32603), unconfirmed("JSON-RPC error -32603")),
            (
                TransportError::Http("connect ECONNREFUSED".into()).into(),
                unconfirmed("the request failed"),
            ),
        ] {
            let said = error.to_string();
            assert_eq!(standing(&Err(error), true), expected, "{said}");
        }
        assert_eq!(standing(&Ok(()), true), Standing::Known);
        // The server named another session.
        assert_eq!(standing(&Ok(()), false), Standing::Over);
        assert_eq!(standing(&Err(rpc(-32601)), false), Standing::Over);
    }
}
