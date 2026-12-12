//! A burst of thumbnail requests from one client queues behind the cover-art
//! concurrency cap and every request is served.

mod support;

use std::time::Duration;
use support::catalog::ART_HASH_ID;
use support::{Features, Harness};
use timbre_kernel::http::Method;

const CAP: usize = 8;
const BURST: usize = 12;

#[test]
fn a_thumbnail_burst_past_the_cap_waits_and_every_request_succeeds() {
    let h = Harness::new(Features::default(), "");
    let path = format!("/api/v1/artwork/{ART_HASH_ID}");
    h.artwork.gate.close();

    let statuses: Vec<u16> = std::thread::scope(|scope| {
        let requests: Vec<_> = (0..BURST)
            .map(|_| {
                scope.spawn(|| {
                    h.send(
                        Method::Get,
                        &path,
                        &[("size", "96")],
                        &[("x-timbre-key", "alice_key")],
                        &[],
                        false,
                    )
                    .status
                })
            })
            .collect();

        assert_eq!(
            h.artwork.gate.wait_parked(CAP, Duration::from_secs(10)),
            Some(CAP)
        );
        // Give the rest of the burst time to reach the cap while it is full.
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(h.artwork.gate.parked(), CAP, "the cap still bounds reads");
        h.artwork.gate.open();

        requests
            .into_iter()
            .map(|request| request.join().unwrap_or(0))
            .collect()
    });

    assert_eq!(statuses, vec![200; BURST]);
}
