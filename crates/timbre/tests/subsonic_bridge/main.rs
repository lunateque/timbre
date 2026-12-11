//! OpenSubsonic bridge end-to-end tests against the real compiled
//! `provider-fixture` binary, on the federation harness.

#![expect(
    clippy::unwrap_used,
    reason = "integration assertions must fail loudly"
)]

mod bridge;
#[path = "../federation/harness.rs"]
#[expect(
    dead_code,
    reason = "the harness is shared with tests/federation, which reads the fields unused here"
)]
mod harness;
mod mirror;

use harness::FedStack;
use timbre_kernel::http::Method;

/// Link alice's fixture account through the native API.
async fn link_alice(stack: &FedStack, alice: &str) {
    let headers = [
        ("x-timbre-key", alice),
        ("content-type", "application/json"),
    ];
    let begin = stack
        .send(
            Method::Post,
            "/api/v1/providers/fixture/link",
            &[],
            &headers,
            b"{}",
        )
        .await;
    assert_eq!(begin.status, 200);
    let (status, linked) = stack
        .json(
            Method::Post,
            "/api/v1/providers/fixture/link/complete",
            &[],
            &headers,
            br#"{"method":"oauth_pkce","secret":"tok-alice-bridge"}"#,
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(linked.pointer("/account_linked").unwrap(), true);
}
