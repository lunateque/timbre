//! Convert remote provider snapshots into OpenSubsonic wire structures.

use crate::convert::mime_for_suffix;
use crate::enrich::Enrichment;
use crate::model_media::{ChildWire, ItemGenreWire};
use crate::time::format_rfc3339;
use timbre_kernel::entity::EntitySnapshot;

/// The file suffix a codec is usually served under.
fn suffix_for_codec(codec: &str) -> Option<&'static str> {
    match codec {
        "mp3" => Some("mp3"),
        "flac" => Some("flac"),
        "opus" => Some("opus"),
        "vorbis" | "ogg" => Some("ogg"),
        "aac" | "alac" => Some("m4a"),
        _ => None,
    }
}

/// Render a remote track snapshot as a song under its unprefixed wire id
/// (`<provider>~<native>`).
///
/// Album and artist links are left out: remote albums and artists have no
/// OpenSubsonic browse endpoints, and a link a client cannot open reads as a
/// broken library.
#[must_use]
pub fn remote_track_to_child(
    id: &str,
    snapshot: &EntitySnapshot,
    enrich: &Enrichment,
) -> ChildWire {
    let display_artist = snapshot
        .artists
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<&str>>()
        .join(", ");
    let format = snapshot.meta.formats.first();
    let suffix = format.and_then(|f| suffix_for_codec(&f.codec));
    let rating = enrich.ratings.get(id);
    let stats = enrich.track_stats.get(id);
    ChildWire {
        id: id.to_owned(),
        parent: None,
        is_dir: false,
        title: snapshot.title.clone(),
        album: snapshot.album_name.clone(),
        artist: (!display_artist.is_empty()).then(|| display_artist.clone()),
        track: snapshot.track_number,
        year: snapshot.year,
        genre: snapshot.meta.genres.first().cloned(),
        cover_art: snapshot.art_id.clone(),
        size: None,
        content_type: suffix.map(|s| mime_for_suffix(s).to_owned()),
        suffix: suffix.map(str::to_owned),
        duration: snapshot.duration_ms.map(|ms| ms / 1_000),
        bit_rate: format.and_then(|f| f.bitrate_kbps),
        disc_number: snapshot.disc_number,
        created: None,
        album_id: None,
        artist_id: None,
        item_type: Some("music".to_owned()),
        is_video: Some(false),
        bpm: snapshot.meta.bpm,
        comment: None,
        sort_name: None,
        media_type: Some("song".to_owned()),
        music_brainz_id: snapshot.meta.mbid.clone(),
        isrc: snapshot.isrc.clone().map(|isrc| vec![isrc]),
        genres: Some(
            snapshot
                .meta
                .genres
                .iter()
                .map(|name| ItemGenreWire { name: name.clone() })
                .collect(),
        ),
        artists: None,
        display_artist: (!display_artist.is_empty()).then_some(display_artist),
        album_artists: None,
        display_album_artist: None,
        contributors: None,
        display_composer: None,
        moods: None,
        replay_gain: None,
        channel_count: None,
        sampling_rate: format.and_then(|f| f.sample_rate_hz),
        bit_depth: format.and_then(|f| f.bit_depth),
        explicit_status: Some(
            match snapshot.explicit {
                Some(true) => "explicit",
                Some(false) => "clean",
                None => "",
            }
            .to_owned(),
        ),
        starred: enrich.starred.get(id).copied().map(format_rfc3339),
        user_rating: rating.and_then(|r| r.user_rating),
        average_rating: rating.map(|r| r.average),
        play_count: stats.map(|s| s.play_count),
        played: stats.and_then(|s| s.last_played).map(format_rfc3339),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use timbre_kernel::entity::{ArtistCreditRef, AudioFormat};

    #[test]
    fn remote_song_keeps_its_wire_id_and_omits_links_clients_cannot_open() {
        let mut snapshot = EntitySnapshot {
            title: "Night Drive".to_owned(),
            artists: vec![
                ArtistCreditRef {
                    id: "alpha~ar1".to_owned(),
                    name: "Kestrel".to_owned(),
                    role: None,
                },
                ArtistCreditRef {
                    id: "alpha~ar2".to_owned(),
                    name: "Aurora Fields".to_owned(),
                    role: None,
                },
            ],
            album_ref: Some("alpha~al1".to_owned()),
            album_name: Some("Static".to_owned()),
            duration_ms: Some(181_999),
            art_id: Some("pa~0123456789abcdef0123456789abcdef".to_owned()),
            ..EntitySnapshot::default()
        };
        snapshot.meta.formats.push(AudioFormat {
            codec: "opus".to_owned(),
            bitrate_kbps: Some(160),
            ..AudioFormat::default()
        });
        let wire = serde_json::to_value(remote_track_to_child(
            "alpha~t1",
            &snapshot,
            &Enrichment::default(),
        ))
        .unwrap();
        assert_eq!(wire["id"], "alpha~t1");
        assert_eq!(wire["artist"], "Kestrel, Aurora Fields");
        assert_eq!(wire["album"], "Static");
        assert_eq!(wire["duration"], 181);
        assert_eq!(wire["suffix"], "opus");
        assert_eq!(wire["bitRate"], 160);
        assert_eq!(wire["coverArt"], "pa~0123456789abcdef0123456789abcdef");
        assert!(wire.get("albumId").is_none());
        assert!(wire.get("artistId").is_none());
        assert!(wire.get("parent").is_none());
    }
}
