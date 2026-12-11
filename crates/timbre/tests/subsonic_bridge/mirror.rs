//! The bounded library mirror over the real provider fixture: liked tracks
//! and saved playlists reach OpenSubsonic, within the configured caps, and
//! leave again when the account is unlinked.

use crate::bridge::{at, ids, pause, rest};
use crate::harness::FedStack;
use crate::link_alice;
use timbre_edge_api::serde_json::Value;
use timbre_edge_runtime::TokioRuntime;
use timbre_kernel::http::Method;

const MIRROR: &str = "[subsonic]\nfederated = true\n\n[mirror]\nenabled = true\n\
users = [\"alice\"]\npoll_secs = 1\nmax_playlist_tracks = 2\n";

fn mirrored_playlist(lists: &Value) -> Option<String> {
    at(lists, "/playlists/playlist")
        .as_array()?
        .iter()
        .find(|p| at(p, "/name") == "Fixture Playlist")
        .and_then(|p| at(p, "/id").as_str())
        .map(str::to_owned)
}

#[test]
fn mirror_stores_liked_tracks_and_playlists_within_caps_until_unlinked() {
    TokioRuntime::block_on(async {
        let stack = FedStack::with("bridge-mirror", MIRROR, &[]).await;
        let alice = stack.alice_key.as_str();
        link_alice(&stack, alice).await;

        let mut playlist = None;
        for _ in 0..150 {
            let lists = rest(&stack, alice, "/rest/getPlaylists", &[]).await;
            let starred = rest(&stack, alice, "/rest/getStarred2", &[]).await;
            playlist = mirrored_playlist(&lists);
            if playlist.is_some() && !ids(at(&starred, "/starred2/song")).is_empty() {
                break;
            }
            pause(&stack, 200).await;
        }
        let playlist = playlist.expect("the mirror never stored the fixture playlist");
        let starred = rest(&stack, alice, "/rest/getStarred2", &[]).await;
        assert_eq!(ids(at(&starred, "/starred2/song")), ["fixture~t1"]);
        assert_eq!(at(&starred, "/starred2/song/0/title"), "Fixture Track One");

        // The fixture playlist holds three tracks; `max_playlist_tracks = 2`.
        let detail = rest(&stack, alice, "/rest/getPlaylist", &[("id", &playlist)]).await;
        assert_eq!(at(&detail, "/playlist/songCount"), 2);
        assert_eq!(
            ids(at(&detail, "/playlist/entry")),
            ["fixture~t1", "fixture~t2"]
        );

        let unlinked = stack
            .send(
                Method::Delete,
                "/api/v1/providers/fixture",
                &[],
                &[("x-timbre-key", alice)],
                &[],
            )
            .await;
        assert_eq!(unlinked.status, 204);
        let lists = rest(&stack, alice, "/rest/getPlaylists", &[]).await;
        assert_eq!(mirrored_playlist(&lists), None);
        let starred = rest(&stack, alice, "/rest/getStarred2", &[]).await;
        assert_eq!(ids(at(&starred, "/starred2/song")), [] as [&str; 0]);
    })
    .unwrap();
}
