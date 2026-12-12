//! Playback fallback end to end: a remote track its own provider refuses as
//! preview only plays from the library or from another provider, and every
//! request of one playback reads the same source.

#![expect(
    clippy::unwrap_used,
    reason = "integration fixture setup failures must fail the test loudly"
)]

mod harness;

use harness::{Extra, Stack, drain, fixture_pattern_byte, header};
use timbre_edge_runtime::TokioRuntime;
use timbre_kernel::http::Method;

const PREVIEW: &str = "/api/v1/stream/fixture~preview1";
const SOURCE: &str = "x-timbre-playback-source";

fn pattern(start: u64, end: u64) -> Vec<u8> {
    (start..=end).map(fixture_pattern_byte).collect()
}

#[test]
fn a_preview_only_track_plays_from_the_next_provider_on_every_request() {
    TokioRuntime::block_on(async {
        let stack = Stack::new(
            "remote",
            r#"fallback_order = ["locked", "decoy", "backup"]"#,
            &[
                Extra {
                    id: "locked",
                    alt: "plays",
                    requires_account: true,
                },
                Extra {
                    id: "decoy",
                    alt: "refuses",
                    requires_account: false,
                },
                Extra {
                    id: "backup",
                    alt: "plays",
                    requires_account: false,
                },
            ],
        )
        .await;

        let decision = stack
            .send(Method::Post, &format!("{PREVIEW}/decision"), &[], b"{}")
            .await;
        assert_eq!(decision.status, 200);
        assert_eq!(header(&decision, SOURCE).as_deref(), Some("backup"));

        let head = stack.send(Method::Head, PREVIEW, &[], b"").await;
        assert_eq!(head.status, 200);
        assert_eq!(header(&head, "content-length").as_deref(), Some("655360"));
        assert_eq!(header(&head, "accept-ranges").as_deref(), Some("bytes"));
        assert_eq!(header(&head, "content-type").as_deref(), Some("audio/ogg"));
        assert_eq!(header(&head, SOURCE).as_deref(), Some("backup"));

        for (start, end) in [(0_u64, 99_u64), (300_000, 300_999), (655_000, 655_359)] {
            let range = format!("bytes={start}-{end}");
            let part = stack
                .send(Method::Get, PREVIEW, &[("range", range.as_str())], b"")
                .await;
            assert_eq!(part.status, 206, "{range}");
            assert_eq!(
                header(&part, "content-range"),
                Some(format!("bytes {start}-{end}/655360"))
            );
            assert_eq!(header(&part, SOURCE).as_deref(), Some("backup"));
            assert_eq!(drain(part.body).await, pattern(start, end), "{range}");
        }

        assert_eq!(stack.searches("backup"), 1);
        assert_eq!(stack.searches("decoy"), 1);
        assert_eq!(stack.searches("locked"), 0);

        let own = stack
            .send(Method::Get, "/api/v1/stream/fixture~t1", &[], b"")
            .await;
        assert_eq!(own.status, 200);
        assert_eq!(header(&own, SOURCE), None);
        assert_eq!(drain(own.body).await, pattern(0, 655_359));
    })
    .unwrap();
}

#[test]
fn a_library_copy_is_chosen_before_any_provider() {
    TokioRuntime::block_on(async {
        let stack = Stack::new(
            "library",
            "",
            &[Extra {
                id: "backup",
                alt: "plays",
                requires_account: false,
            }],
        )
        .await;
        let file = stack
            .add_local(
                "Fixture Artist/Fixture Album/07.flac",
                &[
                    ("TITLE", "Fixture Preview Only Track"),
                    ("ARTIST", "Fixture Artist"),
                    ("ALBUM", "Fixture Album"),
                    ("ISRC", "USFXT2600007"),
                ],
            )
            .await;

        let head = stack.send(Method::Head, PREVIEW, &[], b"").await;
        assert_eq!(head.status, 200);
        assert_eq!(header(&head, SOURCE).as_deref(), Some("library"));
        let full = stack.send(Method::Get, PREVIEW, &[], b"").await;
        assert_eq!(full.status, 200);
        assert_eq!(header(&full, SOURCE).as_deref(), Some("library"));
        assert_eq!(drain(full.body).await, file);
        assert_eq!(stack.searches("backup"), 0);
    })
    .unwrap();
}

#[test]
fn with_fallback_off_the_own_refusal_is_returned() {
    TokioRuntime::block_on(async {
        let stack = Stack::new(
            "off",
            "fallback_enabled = false",
            &[Extra {
                id: "backup",
                alt: "plays",
                requires_account: false,
            }],
        )
        .await;
        let resp = stack.send(Method::Get, PREVIEW, &[], b"").await;
        assert_eq!(resp.status, 409);
        assert_eq!(header(&resp, SOURCE), None);
        let (status, body) = stack.call(Method::Get, PREVIEW, &[], b"").await;
        assert_eq!(status, 409);
        assert_eq!(
            body.pointer("/error/code").unwrap(),
            "providers.track_unavailable"
        );
        assert_eq!(stack.searches("backup"), 0);
    })
    .unwrap();
}
