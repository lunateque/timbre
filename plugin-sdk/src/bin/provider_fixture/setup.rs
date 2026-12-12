//! Settings, link flows and the config gate of the fixture plugin.

use crate::catalog::param_str;
use serde_json::{Value, json};
use timbre_provider_sdk::{
    AuthHint, ConfigFieldSpec, ConfigRequirement, PluginError, ResponseOutcome,
};

/// Token the fixture accepts when `TIMBRE_FIXTURE_REQUIRE_TOKEN` is set.
const FIXTURE_TOKEN: &str = "fixture-token";

fn token_required() -> bool {
    std::env::var_os("TIMBRE_FIXTURE_REQUIRE_TOKEN").is_some()
}

pub(crate) fn config_fields() -> Vec<ConfigFieldSpec> {
    let token_need = if token_required() {
        ConfigRequirement::Required
    } else {
        ConfigRequirement::Optional
    };
    vec![
        ConfigFieldSpec::new("TIMBRE_FIXTURE_TOKEN", "Fixture token")
            .secret()
            .requirement(token_need)
            .help("Any search answers config_missing until this is set.")
            .help_url("https://fixture.invalid/keys")
            .steps(["Open the key page", "Copy the token"]),
        ConfigFieldSpec {
            placeholder: Some("zz".to_owned()),
            default_value: Some("zz".to_owned()),
            ..ConfigFieldSpec::new("TIMBRE_FIXTURE_REGION", "Region")
        },
    ]
}

pub(crate) fn auth_hints() -> Vec<AuthHint> {
    vec![
        AuthHint::OauthLoopback {
            default_redirect_path: Some("/callback".to_owned()),
            accepts_redirect_uri: true,
        },
        AuthHint::DeviceCode {
            poll_interval_secs: 2,
        },
        AuthHint::PasteSecret {
            instructions: Some("Paste a fixture token".to_owned()),
        },
    ]
}

/// With `TIMBRE_FIXTURE_REQUIRE_TOKEN` set, refuse until the operator has
/// stored [`FIXTURE_TOKEN`].
pub(crate) fn require_token() -> Result<(), PluginError> {
    if token_required()
        && std::env::var("TIMBRE_FIXTURE_TOKEN").ok().as_deref() != Some(FIXTURE_TOKEN)
    {
        return Err(PluginError::config_missing("TIMBRE_FIXTURE_TOKEN"));
    }
    Ok(())
}

pub(crate) fn begin_link(params: &Value) -> ResponseOutcome {
    match param_str(params, &["method"]).unwrap_or("oauth_pkce") {
        "device_code" => ResponseOutcome::json(json!({
            "kind": "device_code", "verification_url": "https://fixture.invalid/device",
            "user_code": "FIXT-1234", "expires_in_secs": 300, "poll_token": "fixture-poll-1"
        })),
        "token" => ResponseOutcome::json(json!({
            "kind": "token_prompt", "instructions": "Paste a fixture token"
        })),
        _ => {
            let mut url = "https://fixture.invalid/oauth?state=fixture-state-1".to_owned();
            if let Some(redirect) = param_str(params, &["redirect_uri"]) {
                url.push_str("&redirect_uri=");
                url.push_str(redirect);
            }
            ResponseOutcome::json(json!({
                "kind": "oauth_url", "url": url, "state": "fixture-state-1"
            }))
        }
    }
}

pub(crate) fn complete_link(params: &Value) -> Result<ResponseOutcome, PluginError> {
    let secret = param_str(params, &["secret"])
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::invalid_request("missing link secret"))?;
    match secret {
        "fixture-poll-pending" => return Err(PluginError::auth_pending()),
        "fixture-poll-slow" => return Err(PluginError::auth_slow_down()),
        _ => {}
    }
    Ok(ResponseOutcome::json(json!({
        "account_id": "fixture-acct-1", "display": "Fixture User",
        "generation": 1, "credential": format!("cred:{secret}")
    })))
}
