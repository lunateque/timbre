//! Provider setup end to end against the real `provider-fixture` binary:
//! settings stored from the API reach the restarted plugin, secrets never
//! come back, plugins turn off and on, and link flows pass loopback
//! redirects and device flow waits through.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "integration assertions must fail loudly"
)]

#[path = "../federation/harness.rs"]
#[expect(
    dead_code,
    reason = "the harness is shared with tests/federation, which reads the fields unused here"
)]
mod harness;
mod link;

use harness::FedStack;
use timbre_edge_api::serde_json::{Value, json};
use timbre_edge_runtime::TokioRuntime;
use timbre_kernel::http::Method;

/// Lines appended to the fixture's `[providers.plugins.fixture.env]` table,
/// which the harness leaves open at the end of its `timbre.toml`.
const REQUIRE_TOKEN: &str = "TIMBRE_FIXTURE_REQUIRE_TOKEN = \"1\"";

pub(crate) async fn call(
    stack: &FedStack,
    method: Method,
    path: &str,
    key: &str,
    body: Option<&Value>,
) -> (u16, Value, String) {
    let bytes = body.map_or_else(Vec::new, |b| b.to_string().into_bytes());
    let mut headers = vec![("x-timbre-key", key)];
    if body.is_some() {
        headers.push(("content-type", "application/json"));
    }
    let resp = stack.send(method, path, &[], &headers, &bytes).await;
    let raw = resp
        .body
        .as_bytes()
        .map_or_else(String::new, |b| String::from_utf8_lossy(b).into_owned());
    let value = timbre_edge_api::serde_json::from_str(&raw).unwrap_or(Value::Null);
    (resp.status, value, raw)
}

pub(crate) async fn fixture_entry(stack: &FedStack, key: &str) -> Value {
    let (status, body, _) = call(stack, Method::Get, "/api/v1/providers", key, None).await;
    assert_eq!(status, 200, "{body}");
    body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "fixture")
        .cloned()
        .unwrap()
}

/// Link alice by pasting a token, so searches reach the plugin.
async fn link_alice(stack: &FedStack) {
    let body = json!({"method": "token", "secret": "pasted"});
    let (status, linked, _) = call(
        stack,
        Method::Post,
        "/api/v1/providers/fixture/link/complete",
        &stack.alice_key,
        Some(&body),
    )
    .await;
    assert_eq!(status, 200, "{linked}");
}

async fn search_status(stack: &FedStack) -> (u16, Value) {
    let resp = stack
        .send(
            Method::Get,
            "/api/v1/providers/fixture/search",
            &[("q", "hello")],
            &[("x-timbre-key", &stack.alice_key)],
            &[],
        )
        .await;
    let body = timbre_edge_api::serde_json::from_slice(resp.body.as_bytes().unwrap_or(&[]))
        .unwrap_or(Value::Null);
    (resp.status, body)
}

fn field<'a>(entry: &'a Value, key: &str) -> &'a Value {
    entry["config_fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == key)
        .unwrap()
}

#[test]
fn stored_settings_restart_only_the_plugin_and_secrets_never_come_back() {
    TokioRuntime::block_on(stored_settings_flow()).unwrap();
}

async fn stored_settings_flow() {
    let stack = FedStack::with("setup-config", REQUIRE_TOKEN, &[]).await;
    link_alice(&stack).await;
    let (alice, bob) = (stack.alice_key.clone(), stack.bob_key.clone());

    let entry = fixture_entry(&stack, &alice).await;
    assert_eq!(entry["enabled"], true);
    assert_eq!(entry["setup_state"], "needs_config", "{entry}");
    assert_eq!(
        entry["missing_required_config"],
        json!(["TIMBRE_FIXTURE_TOKEN"])
    );
    let token = field(&entry, "TIMBRE_FIXTURE_TOKEN");
    assert_eq!(token["secret"], true);
    assert_eq!(token["requirement"], "required");
    assert_eq!(token["help_url"], "https://fixture.invalid/keys");
    assert_eq!(token["is_set"], false);
    assert_eq!(
        field(&entry, "TIMBRE_FIXTURE_REGION")["default_value"],
        "zz"
    );
    let kinds: Vec<&str> = entry["auth_hints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["oauth_loopback", "device_code", "paste_secret"]);
    assert_eq!(search_status(&stack).await.0, 503);

    let put =
        json!({"values": {"TIMBRE_FIXTURE_TOKEN": "fixture-token", "TIMBRE_FIXTURE_REGION": "kz"}});
    let path = "/api/v1/providers/fixture/config";
    let (status, denied, _) = call(&stack, Method::Put, path, &bob, Some(&put)).await;
    assert_eq!(
        (status, &denied["error"]["code"]),
        (403, &json!("providers.forbidden"))
    );
    let (status, _, _) = call(&stack, Method::Get, path, &bob, None).await;
    assert_eq!(status, 403);
    assert_eq!(
        search_status(&stack).await.0,
        503,
        "a refused change must not apply"
    );

    let (status, body, raw) = call(&stack, Method::Put, path, &alice, Some(&put)).await;
    assert_eq!(status, 200, "{raw}");
    assert!(!raw.contains("fixture-token"), "secret echoed: {raw}");
    assert_eq!(body["id"], "fixture");
    assert_eq!(body["setup_state"], "linked");
    assert_eq!(body["missing_required_config"], json!([]));
    let token = field(&body, "TIMBRE_FIXTURE_TOKEN");
    assert_eq!(token["is_set"], true);
    assert!(token.get("value").is_none());
    assert_eq!(field(&body, "TIMBRE_FIXTURE_REGION")["value"], "kz");

    let (status, results) = search_status(&stack).await;
    assert_eq!(status, 200, "{results}");
    assert_eq!(results["items"].as_array().unwrap().len(), 4, "{results}");

    let (_, _, raw) = call(&stack, Method::Get, path, &alice, None).await;
    assert!(
        !raw.contains("fixture-token"),
        "secret in GET config: {raw}"
    );
    let (_, _, raw) = call(&stack, Method::Get, "/api/v1/providers", &alice, None).await;
    assert!(
        !raw.contains("fixture-token"),
        "secret in provider list: {raw}"
    );
    let listener_view = fixture_entry(&stack, &bob).await;
    let region = field(&listener_view, "TIMBRE_FIXTURE_REGION");
    assert_eq!(region["is_set"], true);
    assert!(region.get("value").is_none(), "non-managers see no values");

    for bad in [
        json!({"values": {"TIMBRE_NOT_DECLARED": "x"}}),
        json!({"values": {"PATH": "C:/evil"}}),
        json!({"values": {"TIMBRE_FIXTURE_REGION": "a\nb"}}),
    ] {
        let (status, body, _) = call(&stack, Method::Put, path, &alice, Some(&bad)).await;
        assert_eq!(
            (status, &body["error"]["code"]),
            (400, &json!("providers.bad_request")),
            "{bad}"
        );
    }

    let (status, body, _) = call(
        &stack,
        Method::Delete,
        "/api/v1/providers/fixture/config/TIMBRE_FIXTURE_TOKEN",
        &alice,
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["setup_state"], "needs_config");
    assert_eq!(search_status(&stack).await.0, 503);
}

#[test]
fn a_plugin_turns_off_and_on_without_restarting_the_server() {
    TokioRuntime::block_on(toggle_flow()).unwrap();
}

async fn toggle_flow() {
    let stack = FedStack::with("setup-toggle", "", &[]).await;
    link_alice(&stack).await;
    let (alice, bob) = (stack.alice_key.clone(), stack.bob_key.clone());
    let path = "/api/v1/providers/fixture/enabled";

    let (status, _, _) = call(
        &stack,
        Method::Post,
        path,
        &bob,
        Some(&json!({"enabled": false})),
    )
    .await;
    assert_eq!(status, 403);
    assert_eq!(search_status(&stack).await.0, 200);

    let (status, body, _) = call(
        &stack,
        Method::Post,
        path,
        &alice,
        Some(&json!({"enabled": false})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        (&body["enabled"], &body["setup_state"]),
        (&json!(false), &json!("disabled"))
    );
    let entry = fixture_entry(&stack, &alice).await;
    assert_eq!(entry["health"], "disabled");
    let keys: Vec<&str> = entry["config_fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        ["TIMBRE_FIXTURE_TOKEN", "TIMBRE_FIXTURE_REGION"],
        "a stopped plugin keeps showing its settings"
    );
    let (status, body) = search_status(&stack).await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (503, &json!("providers.unavailable"))
    );

    let (status, body, _) = call(
        &stack,
        Method::Post,
        path,
        &alice,
        Some(&json!({"enabled": true})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["setup_state"], "linked");
    assert_eq!(fixture_entry(&stack, &alice).await["health"], "ready");
    assert_eq!(search_status(&stack).await.0, 200);
}
