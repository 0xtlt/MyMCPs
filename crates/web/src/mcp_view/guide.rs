//! How each MCP that MyMCPs runs itself is set up. The admin gets the
//! credentials from the provider, so the steps track how far that setup
//! has come. What a step says is data: the screen draws it.

use crate::assets::asset_url;
use crate::mcp_view::PublicApp;

/// Part of a sentence of a step: words, or a link to the provider's site,
/// which opens in another tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inline {
    Text(&'static str),
    Link {
        href: &'static str,
        label: &'static str,
    },
}

/// One block of what a step says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuideBlock {
    /// A sentence of the step.
    Paragraph(Vec<Inline>),
    /// A smaller sentence under it.
    Note(&'static str),
    /// A value to enter on the provider's site, with a button that copies it.
    Copy {
        label: &'static str,
        value: String,
        copy_label: &'static str,
    },
    /// An image of the instance to upload to the provider, with its link.
    AppIcon { url: String },
}

fn text(words: &'static str) -> Inline {
    Inline::Text(words)
}

fn link(href: &'static str, label: &'static str) -> Inline {
    Inline::Link { href, label }
}

fn strava_application(public_app: &PublicApp) -> Vec<GuideBlock> {
    vec![
        GuideBlock::Paragraph(vec![
            text("Open "),
            link("https://www.strava.com/settings/api", "Strava API settings"),
            text(
                " and create an application. Strava states that this requires a Strava subscription. Any name and category work. Enter these two values:",
            ),
        ]),
        GuideBlock::Copy {
            label: "Website",
            value: public_app.url.clone(),
            copy_label: "Copy website",
        },
        GuideBlock::Copy {
            label: "Authorization Callback Domain",
            value: public_app.hostname.clone(),
            copy_label: "Copy authorization callback domain",
        },
        GuideBlock::Note(
            "The callback domain has no https:// and no path. Strava then asks for an application icon (JPG or PNG) before it shows the credentials. This one is ready to upload:",
        ),
        // A file of the instance, on an opaque white square: the logo itself
        // is transparent, which a provider that converts uploads to JPG shows on black.
        GuideBlock::AppIcon {
            url: asset_url("brand/mymcps-app-icon.png"),
        },
    ]
}

fn redirect_uri(public_app: &PublicApp) -> GuideBlock {
    GuideBlock::Copy {
        label: "Authorized redirect URI",
        value: format!("{}/mcps/oauth/callback", public_app.url),
        copy_label: "Copy authorized redirect URI",
    }
}

fn google_ads_application(public_app: &PublicApp) -> Vec<GuideBlock> {
    vec![
        GuideBlock::Paragraph(vec![
            text("In a "),
            link(
                "https://console.cloud.google.com/apis/library/googleads.googleapis.com",
                "Google Cloud project",
            ),
            text(
                ", enable the Google Ads API and apply for Explorer access on its Google Ads API Overview page: until then the project only reaches test accounts. Set up the OAuth consent screen, then create an OAuth client of the type Web application with this redirect URI:",
            ),
        ]),
        redirect_uri(public_app),
        GuideBlock::Note(
            "Publish the consent screen to production: while it is in testing, Google ends every authorization after 7 days. Google has retired developer tokens, so there is none to enter.",
        ),
    ]
}

fn google_search_console_application(public_app: &PublicApp) -> Vec<GuideBlock> {
    vec![
        GuideBlock::Paragraph(vec![
            text("Already have a Google Cloud OAuth client for Google Ads? Enable the "),
            link(
                "https://console.cloud.google.com/apis/library/searchconsole.googleapis.com",
                "Google Search Console API",
            ),
            text(
                " in the same project and choose that client in the next step. Otherwise, set up the OAuth consent screen and create an OAuth client of the type Web application with this redirect URI:",
            ),
        ]),
        redirect_uri(public_app),
        GuideBlock::Note(
            "Publish the consent screen to production: while it is in testing, Google ends every authorization after 7 days. The Google account you connect must be a user of the Search Console properties.",
        ),
    ]
}

fn gmail_application(public_app: &PublicApp) -> Vec<GuideBlock> {
    vec![
        GuideBlock::Paragraph(vec![
            text("Already have a Google Cloud OAuth client for another Google MCP? Enable the "),
            link(
                "https://console.cloud.google.com/apis/library/gmail.googleapis.com",
                "Gmail API",
            ),
            text(
                " in the same project and choose that client in the next step. Otherwise, set up the OAuth consent screen and create an OAuth client of the type Web application with this redirect URI:",
            ),
        ]),
        redirect_uri(public_app),
        GuideBlock::Note(
            "Publish the consent screen to production, or make it Internal in a Google Workspace organization: while it is in testing, Google ends every authorization after 7 days. Google warns that a published app is not verified: for your own account you can continue past it.",
        ),
    ]
}

fn icloud_password() -> Vec<GuideBlock> {
    vec![
        GuideBlock::Paragraph(vec![
            text("Open "),
            link(
                "https://account.apple.com/account/manage",
                "your Apple Account",
            ),
            text(
                ", select Sign-In and Security, then App-Specific Passwords, and create one named MyMCPs. Apple offers this once two-factor authentication is turned on.",
            ),
        ]),
        GuideBlock::Note(
            "Apple shows the password once, as four groups of letters. You can revoke it from the same page at any time without changing your Apple Account password.",
        ),
    ]
}

/// Something the provider needs beyond the sign-in, such as the account to act through.
pub struct SettingGuide {
    pub key: &'static str,
    pub label: &'static str,
    pub placeholder: Option<&'static str>,
    pub description: &'static str,
    pub optional: bool,
}

/// What the admin can allow. The provider cannot restrict the password itself.
pub struct PermissionGuide {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

/// The admin registers an API application, then approves access on the provider's site.
pub struct OauthGuide {
    /// Names the first step when the provider does not call it an API application.
    pub create_application_label: Option<&'static str>,
    /// What the admin does on the provider's site before coming back here.
    pub create_application: fn(&PublicApp) -> Vec<GuideBlock>,
    /// Names the second step when it asks for more than the two credentials.
    pub credentials_label: Option<&'static str>,
    pub client_id_placeholder: &'static str,
    pub credentials_hint: &'static str,
    /// Asked for with the credentials, in this order.
    pub settings: &'static [SettingGuide],
    /// What every authorization can read.
    pub read_access: &'static str,
    /// What agents can change once write access is allowed.
    pub write_access: &'static str,
    /// The provider has one permission for reading and writing, so allowing
    /// write access needs no new authorization.
    pub write_applies_on_save: bool,
    /// The client is a saved credential of the team, chosen here and shared
    /// with its other MCPs of the provider: what
    /// `BuiltinOauthConfig::credential_provider` says.
    pub shares_credentials: bool,
}

/// The admin creates a password for apps on the provider's site and pastes it here.
pub struct PasswordGuide {
    /// What the admin does on the provider's site before coming back here.
    pub create_password_label: &'static str,
    pub create_password: fn() -> Vec<GuideBlock>,
    pub password_label: &'static str,
    pub username_label: &'static str,
    pub username_placeholder: &'static str,
    pub username_hint: &'static str,
    pub password_placeholder: &'static str,
    /// Other addresses of the same account that agents may act as.
    pub aliases_label: &'static str,
    pub aliases_placeholder: &'static str,
    pub aliases_hint: &'static str,
    /// Why the permissions are chosen here and not on the provider's site.
    pub permissions_hint: &'static str,
    pub permissions: &'static [PermissionGuide],
}

pub enum SignIn {
    Oauth(OauthGuide),
    Password(PasswordGuide),
}

impl SignIn {
    /// How the registry names the sign-in.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Oauth(_) => "oauth",
            Self::Password(_) => "password",
        }
    }
}

pub struct SetupGuide {
    pub provider: &'static str,
    /// How the MCP reaches the provider, shown in the registry.
    pub endpoint: &'static str,
    /// What the admin brings to the setup, shown under the dialog title.
    pub requirement: &'static str,
    pub sign_in: SignIn,
}

static STRAVA: SetupGuide = SetupGuide {
    provider: "Strava",
    endpoint: "Strava API",
    requirement: "Runs inside MyMCPs with your own API application",
    sign_in: SignIn::Oauth(OauthGuide {
        create_application_label: None,
        create_application: strava_application,
        credentials_label: None,
        client_id_placeholder: "123456",
        credentials_hint: "Both are shown on the My API Application page once the application exists.",
        settings: &[],
        read_access: "MyMCPs reads your profile, activities, routes, and segments, including private ones. Permissions you uncheck on Strava hide the matching tools.",
        write_access: "Lets agents create manual activities, edit activity details, star segments, and update your weight.",
        write_applies_on_save: false,
        shares_credentials: false,
    }),
};

static GOOGLE_ADS: SetupGuide = SetupGuide {
    provider: "Google Ads",
    endpoint: "Google Ads API",
    requirement: "Runs inside MyMCPs with an OAuth client from your own Google Cloud project",
    sign_in: SignIn::Oauth(OauthGuide {
        create_application_label: Some("Create a Google Cloud OAuth client"),
        create_application: google_ads_application,
        credentials_label: Some("Paste its Client ID and Client Secret, and choose the accounts"),
        client_id_placeholder: "1234567890-abc123.apps.googleusercontent.com",
        credentials_hint: "Google shows both when the OAuth client is created. The Client Secret can only be copied then.",
        settings: &[
            SettingGuide {
                key: "loginCustomerId",
                label: "Manager account ID",
                placeholder: Some("123-456-7890"),
                description: "Only when your sign-in reaches the advertiser accounts through a manager account: the ID of that manager.",
                optional: true,
            },
            SettingGuide {
                key: "customerIds",
                label: "Accounts agents may use",
                placeholder: Some("123-456-7890, 234-567-8901"),
                description: "Limits every tool to these Google Ads accounts. Left blank, agents reach every account your sign-in does.",
                optional: true,
            },
        ],
        read_access: "MyMCPs reads the accounts, campaigns, ads, keywords, and statistics that your Google sign-in can open.",
        write_access: "Lets agents create and change campaigns, budgets, ad groups, keywords, ads, and image assets. The tools that commit money or put a campaign live ask for your approval first, which you can change under Tool approvals.",
        write_applies_on_save: true,
        shares_credentials: true,
    }),
};

static GOOGLE_SEARCH_CONSOLE: SetupGuide = SetupGuide {
    provider: "Google Search Console",
    endpoint: "Google Search Console API",
    requirement: "Runs inside MyMCPs with an OAuth client from your own Google Cloud project",
    sign_in: SignIn::Oauth(OauthGuide {
        create_application_label: Some("Enable the API in a Google Cloud project"),
        create_application: google_search_console_application,
        credentials_label: Some("Choose the OAuth client and the properties"),
        client_id_placeholder: "1234567890-abc123.apps.googleusercontent.com",
        credentials_hint: "Google shows both when the OAuth client is created. The Client Secret can only be copied then.",
        settings: &[SettingGuide {
            key: "siteUrls",
            label: "Properties agents may use",
            placeholder: Some("sc-domain:example.com, https://www.example.com/"),
            description: "Limits every tool to these Search Console properties. Left blank, agents reach every property your Google account can open.",
            optional: true,
        }],
        read_access: "MyMCPs reads the properties, search performance, URL inspections, and sitemaps that your Google account can open.",
        write_access: "Lets agents submit and delete sitemaps.",
        write_applies_on_save: false,
        shares_credentials: true,
    }),
};

static GMAIL: SetupGuide = SetupGuide {
    provider: "Gmail",
    endpoint: "Gmail API",
    requirement: "Runs inside MyMCPs with an OAuth client from your own Google Cloud project",
    sign_in: SignIn::Oauth(OauthGuide {
        create_application_label: Some("Enable the API in a Google Cloud project"),
        create_application: gmail_application,
        credentials_label: Some("Choose the OAuth client"),
        client_id_placeholder: "1234567890-abc123.apps.googleusercontent.com",
        credentials_hint: "Google shows both when the OAuth client is created. The Client Secret can only be copied then.",
        settings: &[],
        read_access: "MyMCPs reads the messages, threads, and labels of the Gmail account you connect.",
        write_access: "Lets agents write drafts, change labels, move messages to the Trash, and send mail. Permissions you uncheck on Google hide the matching tools, and Tool approvals can hold a send until you approve it.",
        write_applies_on_save: false,
        shares_credentials: true,
    }),
};

static ICLOUD_MAIL: SetupGuide = SetupGuide {
    provider: "iCloud Mail",
    endpoint: "iCloud Mail over IMAP and SMTP",
    requirement: "Runs inside MyMCPs with an app-specific password",
    sign_in: SignIn::Password(PasswordGuide {
        create_password_label: "Create an app-specific password",
        create_password: icloud_password,
        password_label: "App-specific password",
        username_label: "iCloud Mail address",
        username_placeholder: "name@icloud.com",
        username_hint: "The address ending in @icloud.com, @me.com, or @mac.com, even if you sign in to Apple with another one.",
        password_placeholder: "abcd-efgh-ijkl-mnop",
        aliases_label: "Other sender addresses",
        aliases_placeholder: "alias@icloud.com, me@example.com",
        aliases_hint: "Aliases, custom domain addresses, or Hide My Email addresses of this account that agents may also send from, separated by commas. They must already be set up in iCloud Mail.",
        permissions_hint: "Apple cannot limit what an app-specific password reaches, so MyMCPs enforces these permissions itself. Agents only get the tools of the permissions you allow.",
        permissions: &[
            PermissionGuide {
                key: "read",
                label: "Read mail",
                description: "List mailboxes, search, read messages, and get temporary links to download their attachments. Reading does not mark a message as read.",
            },
            PermissionGuide {
                key: "draft",
                label: "Save drafts",
                description: "Write messages, with the files agents attach, to your Drafts mailbox for you to review and send yourself.",
            },
            PermissionGuide {
                key: "send",
                label: "Send mail",
                description: "Send messages from your address, with the files agents attach. A sent message cannot be recalled.",
            },
            PermissionGuide {
                key: "organize",
                label: "Organize mail",
                description: "Mark messages as read or flagged and move them between mailboxes, including to the Trash.",
            },
        ],
    }),
};

/// How to set up a built-in MCP, or `None` for a key this version does not know.
pub fn builtin_setup_guide(builtin_key: Option<&str>) -> Option<&'static SetupGuide> {
    match builtin_key? {
        "strava" => Some(&STRAVA),
        "google-ads" => Some(&GOOGLE_ADS),
        "google-search-console" => Some(&GOOGLE_SEARCH_CONSOLE),
        "gmail" => Some(&GMAIL),
        "icloud-mail" => Some(&ICLOUD_MAIL),
        _ => None,
    }
}

pub fn builtin_provider_name(builtin_key: Option<&str>) -> &'static str {
    builtin_setup_guide(builtin_key).map_or("Built-in", |guide| guide.provider)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_built_in_mcps_of_this_version() {
        for key in mymcps_builtin::keys::BUILTIN_MCP_KEYS {
            assert!(builtin_setup_guide(Some(key)).is_some(), "{key}");
        }
        assert!(builtin_setup_guide(Some("garmin")).is_none());
        assert!(builtin_setup_guide(None).is_none());
        assert_eq!(builtin_provider_name(Some("icloud-mail")), "iCloud Mail");
        assert_eq!(builtin_provider_name(Some("garmin")), "Built-in");
        assert_eq!(
            builtin_setup_guide(Some("strava")).unwrap().sign_in.label(),
            "oauth"
        );
        assert_eq!(
            builtin_setup_guide(Some("icloud-mail"))
                .unwrap()
                .sign_in
                .label(),
            "password"
        );
    }

    #[test]
    fn offers_saved_clients_exactly_for_the_providers_that_share_them() {
        for definition in crate::state::builtins().keys() {
            let registry = crate::state::builtins();
            let definition = registry.get(Some(definition)).unwrap();
            let shares = match &builtin_setup_guide(Some(definition.key())).unwrap().sign_in {
                SignIn::Oauth(oauth) => oauth.shares_credentials,
                SignIn::Password(_) => false,
            };
            let provider = definition
                .oauth()
                .and_then(|oauth| oauth.credential_provider);
            assert_eq!(shares, provider.is_some(), "{}", definition.key());
        }
    }
}
