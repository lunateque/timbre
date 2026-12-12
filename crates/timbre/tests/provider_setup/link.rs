//! Link flows through `/auth/start` and `/auth/complete`: loopback
//! redirects only, and device flow waits answered as `409` with a delay.

use crate::harness::FedStack;
use crate::{call, fixture_entry};
use timbre_edge_api::serde_json::json;
use timbre_edge_runtime::TokioRuntime;
use timbre_kernel::http::Method;

#[test]
fn link_flows_take_loopback_redirects_and_report_device_waits() {
    TokioRuntime::block_on(async {
        let stack = FedStack::with("setup-link", "", &[]).await;
        let alice = stack.alice_key.clone();
        let start = "/api/v1/providers/fixture/auth/start";
        let complete = "/api/v1/providers/fixture/auth/complete";

        for bad in [
            "https://evil.example/callback",
            "http://localhost:53682/callback",
            "http://127.0.0.1.evil.example:80/cb",
        ] {
            let body = json!({"method": "oauth_pkce", "redirect_uri": bad});
            let (status, err, _) = call(&stack, Method::Post, start, &alice, Some(&body)).await;
            assert_eq!(
                (status, &err["error"]["code"]),
                (400, &json!("providers.bad_request")),
                "{bad}"
            );
        }
        let body =
            json!({"method": "oauth_pkce", "redirect_uri": "http://127.0.0.1:53682/callback"});
        let (status, begun, _) = call(&stack, Method::Post, start, &alice, Some(&body)).await;
        assert_eq!(status, 200, "{begun}");
        assert_eq!(begun["kind"], "oauth_url");
        assert!(
            begun["url"]
                .as_str()
                .unwrap()
                .ends_with("&redirect_uri=http://127.0.0.1:53682/callback"),
            "{begun}"
        );

        for (secret, code, wait) in [
            ("fixture-poll-pending", "plugin.auth_pending", 2),
            ("fixture-poll-slow", "plugin.auth_slow_down", 7),
        ] {
            let body = json!({"method": "device_code", "secret": secret});
            let resp = stack
                .send(
                    Method::Post,
                    complete,
                    &[],
                    &[
                        ("x-timbre-key", &alice),
                        ("content-type", "application/json"),
                    ],
                    body.to_string().as_bytes(),
                )
                .await;
            assert_eq!(resp.status, 409, "{secret}");
            let retry = resp
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
                .map(|(_, value)| value.clone());
            assert_eq!(retry.as_deref(), Some(wait.to_string().as_bytes()));
            let err: timbre_edge_api::serde_json::Value =
                timbre_edge_api::serde_json::from_slice(resp.body.as_bytes().unwrap()).unwrap();
            assert_eq!(err["error"]["code"], code);
            assert_eq!(err["error"]["retry_after_secs"], wait);
        }
        assert_eq!(fixture_entry(&stack, &alice).await["account_linked"], false);

        let body = json!({"method": "device_code", "secret": "fixture-poll-1"});
        let (status, linked, _) = call(&stack, Method::Post, complete, &alice, Some(&body)).await;
        assert_eq!(status, 200, "{linked}");
        let entry = fixture_entry(&stack, &alice).await;
        assert_eq!(entry["account_linked"], true);
        assert_eq!(entry["setup_state"], "linked");
    })
    .unwrap();
}
