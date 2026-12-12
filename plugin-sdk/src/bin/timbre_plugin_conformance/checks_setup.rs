//! Checks of the settings and link flows a plugin declares in `HELLO`.

use crate::args::CheckResult;
use crate::checks_ops::{fail, pass, skip};
use std::collections::BTreeSet;
use timbre_provider_sdk::{AuthHint, CaptureKind, PluginHello, is_valid_config_key};

/// `https://` with a non-empty host and no userinfo or whitespace.
fn is_https_url(url: &str) -> bool {
    url.strip_prefix("https://")
        .and_then(|rest| rest.split(['/', '?', '#']).next())
        .is_some_and(|host| !host.is_empty() && !host.contains('@'))
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn field_problems(hello: &PluginHello) -> Vec<String> {
    let mut problems = Vec::new();
    let mut seen = BTreeSet::new();
    for field in &hello.config_fields {
        if !is_valid_config_key(&field.key) {
            problems.push(format!("{}: key must be TIMBRE_[A-Z0-9_]+", field.key));
        }
        if !seen.insert(field.key.as_str()) {
            problems.push(format!("{}: declared twice", field.key));
        }
        if field.label.trim().is_empty() {
            problems.push(format!("{}: empty label", field.key));
        }
        if field
            .help_url
            .as_deref()
            .is_some_and(|url| !is_https_url(url))
        {
            problems.push(format!("{}: help_url must be https://", field.key));
        }
        if field.secret && field.default_value.is_some() {
            problems.push(format!("{}: a secret cannot have a default", field.key));
        }
    }
    problems
}

fn hint_problems(hello: &PluginHello) -> Vec<String> {
    let mut problems = Vec::new();
    for hint in &hello.auth_hints {
        match hint {
            AuthHint::OauthLoopback {
                default_redirect_path: Some(path),
                ..
            } if !path.starts_with('/') => {
                problems.push("oauth_loopback: default_redirect_path must start with /".into());
            }
            AuthHint::DeviceCode { poll_interval_secs } if *poll_interval_secs == 0 => {
                problems.push("device_code: poll_interval_secs must be positive".into());
            }
            AuthHint::BrowserSession {
                login_url,
                cookie_domain,
                capture_kind,
                cookie_names,
                header_name,
                url_prefix,
                ..
            } => {
                if !is_https_url(login_url) {
                    problems.push("browser_session: login_url must be https://".into());
                }
                if cookie_domain.trim().is_empty() {
                    problems.push("browser_session: empty cookie_domain".into());
                }
                match capture_kind {
                    CaptureKind::CookieValue if cookie_names.is_empty() => {
                        problems.push("browser_session: cookie_value needs cookie_names".into());
                    }
                    CaptureKind::NetworkHeader
                        if header_name.is_none()
                            || !url_prefix.as_deref().is_some_and(is_https_url) =>
                    {
                        problems.push(
                            "browser_session: network_header needs header_name and an https url_prefix"
                                .into(),
                        );
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    problems
}

/// `setup.config_fields` and `setup.auth_hints`.
pub(crate) fn run(hello: &PluginHello) -> [CheckResult; 2] {
    let fields = if hello.config_fields.is_empty() {
        skip("setup.config_fields", "no settings declared")
    } else {
        let problems = field_problems(hello);
        if problems.is_empty() {
            pass(
                "setup.config_fields",
                format!("{} settings", hello.config_fields.len()),
            )
        } else {
            fail("setup.config_fields", problems.join("; "))
        }
    };
    let hints = if hello.auth_hints.is_empty() {
        skip("setup.auth_hints", "no link flows declared")
    } else {
        let problems = hint_problems(hello);
        if problems.is_empty() {
            pass(
                "setup.auth_hints",
                format!("{} link flows", hello.auth_hints.len()),
            )
        } else {
            fail("setup.auth_hints", problems.join("; "))
        }
    };
    [fields, hints]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::CheckStatus;
    use timbre_provider_sdk::{AuthKind, ConfigFieldSpec, PROTOCOL_VERSION};

    fn hello(fields: Vec<ConfigFieldSpec>, hints: Vec<AuthHint>) -> PluginHello {
        PluginHello {
            protocol: PROTOCOL_VERSION,
            provider_id: "demo".to_owned(),
            display_name: "Demo".to_owned(),
            plugin_version: "1".to_owned(),
            auth_kind: AuthKind::TokenPaste,
            deliveries: Vec::new(),
            capabilities: Vec::new(),
            fetch_hosts: Vec::new(),
            account_optional: false,
            config_fields: fields,
            auth_hints: hints,
        }
    }

    #[test]
    fn bad_settings_and_flows_fail_with_every_problem_named() {
        let report = run(&hello(
            vec![
                ConfigFieldSpec::new("PATH", "Path"),
                ConfigFieldSpec::new("TIMBRE_KEY", "Key").help_url("http://plain.example/"),
                ConfigFieldSpec::new("TIMBRE_KEY", "Again"),
            ],
            vec![
                AuthHint::DeviceCode {
                    poll_interval_secs: 0,
                },
                AuthHint::BrowserSession {
                    login_url: "http://login.example/".to_owned(),
                    cookie_domain: ".example".to_owned(),
                    capture_kind: CaptureKind::CookieValue,
                    cookie_names: Vec::new(),
                    header_name: None,
                    url_prefix: None,
                    allow_embedded_webview: true,
                    instructions: String::new(),
                },
            ],
        ));
        let [fields, hints] = report;
        assert_eq!(fields.status, CheckStatus::Fail);
        assert_eq!(
            fields.detail,
            "PATH: key must be TIMBRE_[A-Z0-9_]+; TIMBRE_KEY: help_url must be https://; TIMBRE_KEY: declared twice"
        );
        assert_eq!(hints.status, CheckStatus::Fail);
        assert_eq!(
            hints.detail,
            "device_code: poll_interval_secs must be positive; browser_session: login_url must be https://; browser_session: cookie_value needs cookie_names"
        );
    }

    #[test]
    fn valid_declarations_pass_and_absent_ones_skip() {
        let [fields, hints] = run(&hello(
            vec![ConfigFieldSpec::new("TIMBRE_APP_ID", "App id").help_url("https://dev.example/")],
            vec![AuthHint::PasteSecret { instructions: None }],
        ));
        assert_eq!(fields.status, CheckStatus::Pass);
        assert_eq!(hints.status, CheckStatus::Pass);
        let [fields, hints] = run(&hello(Vec::new(), Vec::new()));
        assert_eq!(fields.status, CheckStatus::Skip);
        assert_eq!(hints.status, CheckStatus::Skip);
    }
}
