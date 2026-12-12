//! `HELLO` settings (`config_fields`) and link flows (`auth_hints`), decoded
//! leniently: an entry this host does not understand or that breaks a rule
//! is dropped and the plugin still loads.

use crate::protocol::PluginHello;
use serde::{Deserialize, Serialize};
use timbre_kernel::providers::{
    AuthHint, CaptureKind, ConfigField, ConfigRequirement, is_https_url, is_valid_config_key,
};

const MAX_FIELDS: usize = 32;
const MAX_HINTS: usize = 8;
const MAX_STEPS: usize = 10;
const MAX_LABEL_BYTES: usize = 128;
const MAX_TEXT_BYTES: usize = 1024;

/// Wire form of [`ConfigRequirement`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireRequirement {
    /// Nothing works without it.
    Required,
    /// Playback needs it.
    Playback,
    /// Tuning only; also any label this host does not know.
    #[default]
    #[serde(other)]
    Optional,
}

/// Wire form of one declared setting.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireConfigField {
    /// Environment variable name.
    pub key: String,
    /// Form label.
    #[serde(default)]
    pub label: String,
    /// Never returned once stored.
    #[serde(default)]
    pub secret: bool,
    /// How much the plugin needs it.
    #[serde(default)]
    pub requirement: WireRequirement,
    /// Example input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    /// Value used when none is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
    /// Guidance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help_text: Option<String>,
    /// `https://` page where the value is obtained.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help_url: Option<String>,
    /// Steps to obtain the value.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup_steps: Vec<String>,
}

/// Wire form of [`CaptureKind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireCaptureKind {
    /// Named cookie values.
    CookieValue,
    /// The whole `Cookie` header.
    CookieHeader,
    /// One request header.
    NetworkHeader,
    /// A kind this host does not know; the hint is dropped.
    #[serde(other)]
    Unknown,
}

/// Wire form of [`AuthHint`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireAuthHint {
    /// Loopback authorization code flow.
    OauthLoopback {
        /// Path the client listens on.
        #[serde(default)]
        default_redirect_path: Option<String>,
        /// Any loopback port works.
        #[serde(default)]
        accepts_redirect_uri: bool,
    },
    /// Device authorization flow.
    DeviceCode {
        /// Seconds between polls.
        #[serde(default)]
        poll_interval_secs: u64,
    },
    /// Login on the provider's site, captured by the client.
    BrowserSession {
        /// Login page.
        #[serde(default)]
        login_url: String,
        /// Cookie domain.
        #[serde(default)]
        cookie_domain: String,
        /// What to capture.
        capture_kind: WireCaptureKind,
        /// Cookie names.
        #[serde(default)]
        cookie_names: Vec<String>,
        /// Header to capture.
        #[serde(default)]
        header_name: Option<String>,
        /// Request URL prefix.
        #[serde(default)]
        url_prefix: Option<String>,
        /// Works inside an embedded web view.
        #[serde(default = "default_true")]
        allow_embedded_webview: bool,
        /// Guidance.
        #[serde(default)]
        instructions: String,
    },
    /// Manual paste.
    PasteSecret {
        /// Guidance.
        #[serde(default)]
        instructions: Option<String>,
    },
    /// A flow this host does not know; dropped.
    #[serde(other)]
    Unknown,
}

const fn default_true() -> bool {
    true
}

impl PluginHello {
    /// The valid declared settings, first declaration of a key winning.
    pub fn config_fields(&self) -> Vec<ConfigField> {
        config_fields(&self.config_fields)
    }

    /// The usable declared link flows, in the plugin's order.
    pub fn auth_hints(&self) -> Vec<AuthHint> {
        auth_hints(&self.auth_hints)
    }
}

fn bounded(text: Option<&String>, max: usize) -> Option<String> {
    text.filter(|t| !t.trim().is_empty() && t.len() <= max && !t.chars().any(char::is_control))
        .cloned()
}

/// The valid settings of `fields`, first declaration of a key winning.
fn config_fields(fields: &[WireConfigField]) -> Vec<ConfigField> {
    let mut out: Vec<ConfigField> = Vec::new();
    for raw in fields.iter().take(MAX_FIELDS) {
        if !is_valid_config_key(&raw.key) || out.iter().any(|f| f.key == raw.key) {
            continue;
        }
        let label = bounded(Some(&raw.label), MAX_LABEL_BYTES).unwrap_or_else(|| raw.key.clone());
        out.push(ConfigField {
            key: raw.key.clone(),
            label,
            secret: raw.secret,
            requirement: match raw.requirement {
                WireRequirement::Required => ConfigRequirement::Required,
                WireRequirement::Playback => ConfigRequirement::Playback,
                WireRequirement::Optional => ConfigRequirement::Optional,
            },
            placeholder: bounded(raw.placeholder.as_ref(), MAX_TEXT_BYTES),
            default_value: if raw.secret {
                None
            } else {
                bounded(raw.default_value.as_ref(), MAX_TEXT_BYTES)
            },
            help_text: bounded(raw.help_text.as_ref(), MAX_TEXT_BYTES),
            help_url: raw.help_url.clone().filter(|url| is_https_url(url)),
            setup_steps: raw
                .setup_steps
                .iter()
                .take(MAX_STEPS)
                .filter_map(|step| bounded(Some(step), MAX_TEXT_BYTES))
                .collect(),
        });
    }
    out
}

fn browser_session(raw: &WireAuthHint) -> Option<AuthHint> {
    let WireAuthHint::BrowserSession {
        login_url,
        cookie_domain,
        capture_kind,
        cookie_names,
        header_name,
        url_prefix,
        allow_embedded_webview,
        instructions,
    } = raw
    else {
        return None;
    };
    let capture_kind = match capture_kind {
        WireCaptureKind::CookieValue => CaptureKind::CookieValue,
        WireCaptureKind::CookieHeader => CaptureKind::CookieHeader,
        WireCaptureKind::NetworkHeader => CaptureKind::NetworkHeader,
        WireCaptureKind::Unknown => return None,
    };
    let cookie_names: Vec<String> = cookie_names
        .iter()
        .take(16)
        .filter_map(|name| bounded(Some(name), MAX_LABEL_BYTES))
        .collect();
    let cookie_domain = bounded(Some(cookie_domain), MAX_LABEL_BYTES)?;
    let url_prefix = url_prefix.clone().filter(|url| is_https_url(url));
    let header_name = bounded(header_name.as_ref(), MAX_LABEL_BYTES);
    let usable = match capture_kind {
        CaptureKind::CookieValue => !cookie_names.is_empty(),
        CaptureKind::CookieHeader => true,
        CaptureKind::NetworkHeader => header_name.is_some() && url_prefix.is_some(),
    };
    (is_https_url(login_url) && usable).then(|| AuthHint::BrowserSession {
        login_url: login_url.clone(),
        cookie_domain,
        capture_kind,
        cookie_names,
        header_name,
        url_prefix,
        allow_embedded_webview: *allow_embedded_webview,
        instructions: bounded(Some(instructions), MAX_TEXT_BYTES).unwrap_or_default(),
    })
}

/// The usable link flows of `hints`, in the plugin's order.
fn auth_hints(hints: &[WireAuthHint]) -> Vec<AuthHint> {
    hints
        .iter()
        .take(MAX_HINTS)
        .filter_map(|raw| match raw {
            WireAuthHint::OauthLoopback {
                default_redirect_path,
                accepts_redirect_uri,
            } => Some(AuthHint::OAuthLoopback {
                default_redirect_path: bounded(default_redirect_path.as_ref(), MAX_LABEL_BYTES)
                    .filter(|path| path.starts_with('/')),
                accepts_redirect_uri: *accepts_redirect_uri,
            }),
            WireAuthHint::DeviceCode { poll_interval_secs } => Some(AuthHint::DeviceCode {
                poll_interval_secs: (*poll_interval_secs).clamp(1, 60),
            }),
            WireAuthHint::BrowserSession { .. } => browser_session(raw),
            WireAuthHint::PasteSecret { instructions } => Some(AuthHint::PasteSecret {
                instructions: bounded(instructions.as_ref(), MAX_TEXT_BYTES),
            }),
            WireAuthHint::Unknown => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode<T: serde::de::DeserializeOwned>(json: &str) -> T {
        serde_json::from_str(json).unwrap_or_else(|e| panic!("{json}: {e}"))
    }

    #[test]
    fn fields_breaking_a_rule_are_dropped_or_trimmed() {
        let raw: Vec<WireConfigField> = decode(
            r#"[
              {"key":"PATH","label":"Path"},
              {"key":"TIMBRE_PROXY_URL","label":"Proxy"},
              {"key":"TIMBRE_ID","label":"","requirement":"someday","help_url":"http://x.example/"},
              {"key":"TIMBRE_ID","label":"Twice"},
              {"key":"TIMBRE_SECRET","label":"Secret","secret":true,"default_value":"leak","requirement":"playback"}
            ]"#,
        );
        let fields = config_fields(&raw);
        let keys: Vec<&str> = fields.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(keys, ["TIMBRE_ID", "TIMBRE_SECRET"]);
        let [id, secret] = fields.as_slice() else {
            panic!("two fields");
        };
        assert_eq!(id.label, "TIMBRE_ID");
        assert_eq!(id.requirement, ConfigRequirement::Optional);
        assert_eq!(id.help_url, None);
        assert_eq!(secret.default_value, None);
        assert_eq!(secret.requirement, ConfigRequirement::Playback);
    }

    #[test]
    fn unknown_or_unusable_flows_are_dropped_and_the_rest_keep_their_order() {
        let raw: Vec<WireAuthHint> = decode(
            r#"[
              {"kind":"passkey"},
              {"kind":"browser_session","login_url":"https://login.example/","cookie_domain":".example","capture_kind":"cookie_value"},
              {"kind":"browser_session","login_url":"https://login.example/","cookie_domain":".example","capture_kind":"telepathy","cookie_names":["a"]},
              {"kind":"device_code","poll_interval_secs":0},
              {"kind":"oauth_loopback","default_redirect_path":"callback","accepts_redirect_uri":true},
              {"kind":"browser_session","login_url":"https://login.example/","cookie_domain":".example","capture_kind":"cookie_header","allow_embedded_webview":false},
              {"kind":"paste_secret"}
            ]"#,
        );
        assert_eq!(
            auth_hints(&raw),
            vec![
                AuthHint::DeviceCode {
                    poll_interval_secs: 1
                },
                AuthHint::OAuthLoopback {
                    default_redirect_path: None,
                    accepts_redirect_uri: true
                },
                AuthHint::BrowserSession {
                    login_url: "https://login.example/".to_owned(),
                    cookie_domain: ".example".to_owned(),
                    capture_kind: CaptureKind::CookieHeader,
                    cookie_names: Vec::new(),
                    header_name: None,
                    url_prefix: None,
                    allow_embedded_webview: false,
                    instructions: String::new(),
                },
                AuthHint::PasteSecret { instructions: None },
            ]
        );
    }
}
