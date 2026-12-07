//! The built-in Gmail MCP.
//!
//! It reads, drafts, files, and sends the mail of one Google account through
//! the [Gmail API](https://developers.google.com/workspace/gmail/api/reference/rest).
//! It signs in like the other Google MCPs, through an OAuth client the admin
//! creates in their own Google Cloud project, so one client can serve them
//! all.
//!
//! [`definition`] is what the gateway registers. `docs/gmail.md` is the guide
//! for whoever sets the MCP up.

use std::sync::Arc;

use mymcps_builtin::{
    BuiltinMcpDefinition, BuiltinOauthConfig, BuiltinProvider, BuiltinToolContext,
};
use mymcps_vine as vine;

pub mod api;
pub mod message;
pub mod mime;
#[cfg(feature = "test-util")]
pub mod testing;
pub mod tools;
pub mod validators;

/// The key of the MCP: the `builtin_key` of its rows.
pub const KEY: &str = "gmail";

/// The scope that reads messages, threads, and labels.
pub const READ_SCOPE: &str = "https://www.googleapis.com/auth/gmail.readonly";
/// The scope that manages drafts.
pub const COMPOSE_SCOPE: &str = "https://www.googleapis.com/auth/gmail.compose";
/// The scope that changes labels and moves messages to and from the Trash.
/// Google also lets it read.
pub const MODIFY_SCOPE: &str = "https://www.googleapis.com/auth/gmail.modify";
/// The scope that sends.
pub const SEND_SCOPE: &str = "https://www.googleapis.com/auth/gmail.send";

/// The built-in Gmail MCP: its sign-in and its tools.
pub fn definition() -> BuiltinMcpDefinition {
    let provider = BuiltinProvider::new(
        KEY,
        "Gmail",
        tools::gmail_tools(),
        |context: Arc<BuiltinToolContext>| async move {
            tools::read_profile(&context).await?;
            Ok(())
        },
    )
    .download(
        |reference: serde_json::Value, context: Arc<BuiltinToolContext>| async move {
            tools::download_attachment(reference, &context).await
        },
    )
    .upload(
        |reference: serde_json::Value, context: Arc<BuiltinToolContext>| async move {
            tools::attachment_upload(&reference, &context)
        },
    );

    BuiltinMcpDefinition::Oauth {
        provider,
        oauth: BuiltinOauthConfig {
            issuer: "https://accounts.google.com",
            authorize_url: "https://accounts.google.com/o/oauth2/v2/auth",
            token_url: "https://oauth2.googleapis.com/token",
            scopes: vec![READ_SCOPE],
            // Asked for one by one, so that each can be unchecked on Google's
            // consent screen, which hides the tools that need it.
            write_scopes: vec![COMPOSE_SCOPE, MODIFY_SCOPE, SEND_SCOPE],
            scope_separator: " ",
            // Google only issues a refresh token for offline access, and only issues
            // one again to an account that already consented when asked to consent.
            authorize_params: vec![("access_type", "offline"), ("prompt", "consent")],
            sends_redirect_uri_with_code: true,
            client_id_pattern: Some(
                vine::js::regex(r"^[\w-]+\.apps\.googleusercontent\.com$", "")
                    .expect("static regex")
                    .as_regex()
                    .clone(),
            ),
            client_id_hint: Some("The Google Client ID ends in .apps.googleusercontent.com"),
            // The same Google Cloud OAuth client as Google Ads, saved once on the
            // Credentials page and shared with the other Google MCPs of the team.
            credential_provider: Some("google"),
        },
    }
}
