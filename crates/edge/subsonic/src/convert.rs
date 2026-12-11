//! Convert kernel domain entities into OpenSubsonic wire structures.

use crate::enrich::Enrichment;
use crate::ids;
use crate::model::{IndexArtistWire, PlaylistSummaryWire};
use crate::model_media::{
    AlbumId3Wire, ArtistId3Wire, ArtistRefWire, ChildWire, ContributorWire, DiscTitleWire,
    ItemDateWire, ItemGenreWire, LyricsLineWire, RecordLabelWire, ReplayGainWire,
    StructuredLyricsWire,
};
use crate::time::format_rfc3339;
use timbre_kernel::catalog::{Album, Artist, Credit, ExplicitStatus, ItemDate, Lyrics, Track};
use timbre_kernel::playlists::PlaylistSummary;

/// Map a track filename extension to its wire audio MIME type.
#[must_use]
pub fn mime_for_suffix(suffix: &str) -> &'static str {
    if suffix.eq_ignore_ascii_case("flac") {
        "audio/flac"
    } else if suffix.eq_ignore_ascii_case("mp3") {
        "audio/mpeg"
    } else if suffix.eq_ignore_ascii_case("ogg")
        || suffix.eq_ignore_ascii_case("oga")
        || suffix.eq_ignore_ascii_case("opus")
    {
        "audio/ogg"
    } else if suffix.eq_ignore_ascii_case("m4a") || suffix.eq_ignore_ascii_case("mp4") {
        "audio/mp4"
    } else if suffix.eq_ignore_ascii_case("aac") {
        "audio/aac"
    } else if suffix.eq_ignore_ascii_case("wav") {
        "audio/wav"
    } else if suffix.eq_ignore_ascii_case("aiff") || suffix.eq_ignore_ascii_case("aif") {
        "audio/aiff"
    } else if suffix.eq_ignore_ascii_case("wv") {
        "audio/x-wavpack"
    } else if suffix.eq_ignore_ascii_case("ape") {
        "audio/ape"
    } else {
        "application/octet-stream"
    }
}

fn explicit_str(status: Option<ExplicitStatus>) -> String {
    match status {
        Some(ExplicitStatus::Explicit) => "explicit".to_owned(),
        Some(ExplicitStatus::Clean) => "clean".to_owned(),
        Some(ExplicitStatus::None) | None => String::new(),
    }
}

fn item_date_wire(date: ItemDate) -> ItemDateWire {
    ItemDateWire {
        year: date.year,
        month: date.month,
        day: date.day,
    }
}

fn split_credits(
    credits: &[Credit],
) -> (Vec<ArtistRefWire>, Vec<ArtistRefWire>, Vec<ContributorWire>) {
    let mut artists = Vec::new();
    let mut album_artists = Vec::new();
    let mut contributors = Vec::new();
    for c in credits {
        let aref = ArtistRefWire {
            id: ids::artist(&c.artist.id),
            name: c.artist.name.clone(),
        };
        match c.role.as_str() {
            "artist" => artists.push(aref),
            "albumartist" => album_artists.push(aref),
            _ => contributors.push(ContributorWire {
                role: c.role.clone(),
                sub_role: c.sub_role.clone(),
                artist: aref,
            }),
        }
    }
    (artists, album_artists, contributors)
}

/// Convert a kernel [`Artist`] to `ArtistID3`.
#[must_use]
pub fn artist_to_id3(artist: &Artist, enrich: &Enrichment) -> ArtistId3Wire {
    let starred = enrich.starred.get(&artist.id).copied().map(format_rfc3339);
    let rating = enrich.ratings.get(&artist.id);
    ArtistId3Wire {
        id: ids::artist(&artist.id),
        name: artist.name.clone(),
        cover_art: artist.cover_art.clone(),
        album_count: artist.album_count,
        starred,
        music_brainz_id: artist.musicbrainz_id.clone(),
        sort_name: artist.sort_name.clone(),
        roles: artist.roles.clone(),
        user_rating: rating.and_then(|r| r.user_rating),
        average_rating: rating.map(|r| r.average),
    }
}

/// Convert a kernel [`Artist`] to legacy `IndexArtistWire` (used by `search2`/`getStarred`).
#[must_use]
pub fn artist_to_legacy(artist: &Artist, enrich: &Enrichment) -> IndexArtistWire {
    let starred = enrich.starred.get(&artist.id).copied().map(format_rfc3339);
    let rating = enrich.ratings.get(&artist.id);
    IndexArtistWire {
        id: ids::artist(&artist.id),
        name: artist.name.clone(),
        starred,
        user_rating: rating.and_then(|r| r.user_rating),
        average_rating: rating.map(|r| r.average),
    }
}

/// Display title of an album, optionally appending ` (version)` when configured.
#[must_use]
pub fn album_display_name(album: &Album, append_version: bool) -> String {
    if append_version
        && let Some(version) = album.version.as_deref()
        && !version.is_empty()
    {
        return format!("{} ({version})", album.name);
    }
    album.name.clone()
}

/// Convert a kernel [`Album`] to `AlbumID3`.
#[must_use]
pub fn album_to_id3(album: &Album, enrich: &Enrichment, append_version: bool) -> AlbumId3Wire {
    let (track_artists, album_artists, _) = split_credits(&album.credits);
    let artists = if album_artists.is_empty() {
        track_artists
    } else {
        album_artists
    };
    let artist_id = artists.first().map(|a| a.id.clone());
    let starred = enrich.starred.get(&album.id).copied().map(format_rfc3339);
    let rating = enrich.ratings.get(&album.id);
    let stats = enrich.album_stats.get(&album.id);
    AlbumId3Wire {
        id: ids::album(&album.id),
        name: album_display_name(album, append_version),
        artist: album.display_artist.clone(),
        artist_id,
        cover_art: album.cover_art.clone(),
        song_count: album.song_count,
        duration: album.duration.as_secs(),
        play_count: stats.map(|s| s.play_count),
        created: format_rfc3339(album.created),
        starred,
        year: album.year,
        genre: album.genres.first().cloned(),
        played: stats.and_then(|s| s.last_played).map(format_rfc3339),
        user_rating: rating.and_then(|r| r.user_rating),
        average_rating: rating.map(|r| r.average),
        music_brainz_id: album.musicbrainz_id.clone(),
        genres: album
            .genres
            .iter()
            .map(|name| ItemGenreWire { name: name.clone() })
            .collect(),
        artists,
        display_artist: album.display_artist.clone(),
        release_types: album.release_types.clone(),
        moods: album.moods.clone(),
        sort_name: album.sort_name.clone(),
        original_release_date: album.original_release_date.map(item_date_wire),
        release_date: album.release_date.map(item_date_wire),
        is_compilation: album.compilation.is_some(),
        explicit_status: explicit_str(album.explicit_status),
        disc_titles: album
            .disc_titles
            .iter()
            .map(|d| DiscTitleWire {
                disc: d.disc,
                title: d.title.clone(),
                cover_art: d.cover_art.clone(),
            })
            .collect(),
        record_labels: album
            .record_labels
            .iter()
            .map(|name| RecordLabelWire { name: name.clone() })
            .collect(),
        version: album.version.clone(),
    }
}

/// Convert a kernel [`Album`] to a legacy `Child` entry (`isDir: true`) for
/// `getAlbumList`, `search2` and `getStarred`.
#[must_use]
pub fn album_to_legacy_child(
    album: &Album,
    enrich: &Enrichment,
    append_version: bool,
) -> ChildWire {
    let (track_artists, album_artists, _) = split_credits(&album.credits);
    let artist_id = album_artists
        .first()
        .or_else(|| track_artists.first())
        .map(|a| a.id.clone());
    let name = album_display_name(album, append_version);
    let starred = enrich.starred.get(&album.id).copied().map(format_rfc3339);
    let rating = enrich.ratings.get(&album.id);
    let stats = enrich.album_stats.get(&album.id);
    let wire_id = ids::album(&album.id);
    ChildWire {
        id: wire_id.clone(),
        is_dir: true,
        title: name.clone(),
        album: Some(name),
        artist: Some(album.display_artist.clone()),
        year: album.year,
        genre: album.genres.first().cloned(),
        cover_art: album.cover_art.clone(),
        duration: Some(album.duration.as_secs()),
        created: Some(format_rfc3339(album.created)),
        album_id: Some(wire_id),
        artist_id,
        media_type: Some("album".to_owned()),
        music_brainz_id: album.musicbrainz_id.clone(),
        starred,
        user_rating: rating.and_then(|r| r.user_rating),
        average_rating: rating.map(|r| r.average),
        play_count: stats.map(|s| s.play_count),
        played: stats.and_then(|s| s.last_played).map(format_rfc3339),
        ..ChildWire::default()
    }
}

/// Convert a kernel [`Track`] to an OpenSubsonic `Child`.
#[must_use]
pub fn track_to_child(track: &Track, enrich: &Enrichment) -> ChildWire {
    let (artists, album_artists, contributors) = split_credits(&track.credits);
    let artist_id = artists
        .first()
        .or_else(|| album_artists.first())
        .map(|a| a.id.clone());
    let starred = enrich.starred.get(&track.id).copied().map(format_rfc3339);
    let rating = enrich.ratings.get(&track.id);
    let stats = enrich.track_stats.get(&track.id);
    let rg = &track.replay_gain;
    let replay_gain = ReplayGainWire {
        track_gain: rg.track_gain,
        track_peak: rg.track_peak,
        album_gain: rg.album_gain,
        album_peak: rg.album_peak,
    };
    ChildWire {
        id: ids::track(&track.id),
        parent: Some(ids::album(&track.album_id)),
        is_dir: false,
        title: track.title.clone(),
        album: Some(track.album.clone()),
        artist: Some(track.display_artist.clone()),
        track: track.track_number,
        year: track.year,
        genre: track.genres.first().cloned(),
        cover_art: track.cover_art.clone(),
        size: Some(track.size),
        content_type: Some(mime_for_suffix(&track.suffix).to_owned()),
        suffix: Some(track.suffix.clone()),
        duration: Some(track.duration.as_secs()),
        bit_rate: track.bitrate_kbps,
        disc_number: track.disc_number,
        created: Some(format_rfc3339(track.created)),
        album_id: Some(ids::album(&track.album_id)),
        artist_id,
        item_type: Some("music".to_owned()),
        is_video: Some(false),
        bpm: track.bpm,
        comment: track.comment.clone(),
        sort_name: track.sort_name.clone(),
        media_type: Some(
            track
                .media_type
                .clone()
                .unwrap_or_else(|| "song".to_owned()),
        ),
        music_brainz_id: track.musicbrainz_id.clone(),
        isrc: Some(track.isrc.clone()),
        genres: Some(
            track
                .genres
                .iter()
                .map(|name| ItemGenreWire { name: name.clone() })
                .collect(),
        ),
        artists: Some(artists),
        display_artist: Some(track.display_artist.clone()),
        album_artists: Some(album_artists),
        display_album_artist: Some(track.display_album_artist.clone()),
        contributors: Some(contributors),
        display_composer: Some(track.display_composer.clone()),
        moods: Some(track.moods.clone()),
        replay_gain: Some(replay_gain),
        channel_count: track.channels,
        sampling_rate: track.sample_rate,
        bit_depth: track.bit_depth,
        explicit_status: Some(explicit_str(track.explicit_status)),
        starred,
        user_rating: rating.and_then(|r| r.user_rating),
        average_rating: rating.map(|r| r.average),
        play_count: stats.map(|s| s.play_count),
        played: stats.and_then(|s| s.last_played).map(format_rfc3339),
    }
}

/// Convert a kernel [`PlaylistSummary`] to wire format.
#[must_use]
pub fn playlist_summary_wire(summary: &PlaylistSummary) -> PlaylistSummaryWire {
    PlaylistSummaryWire {
        id: summary.id.clone(),
        name: summary.name.clone(),
        comment: summary.comment.clone(),
        owner: summary.owner.to_string(),
        public: summary.public,
        song_count: summary.song_count,
        duration: summary.duration.as_secs(),
        created: format_rfc3339(summary.created_at),
        changed: format_rfc3339(summary.updated_at),
        // Empty playlists have no tracks for `getCoverArt` to resolve, so
        // advertising `pl-<id>` causes clients to fetch a guaranteed error 70.
        cover_art: (summary.song_count > 0).then(|| format!("pl-{}", summary.id)),
    }
}

/// Convert a kernel [`Lyrics`] entry for `track` into `StructuredLyricsWire`.
#[must_use]
pub fn lyrics_to_structured(track: &Track, lyrics: &Lyrics) -> StructuredLyricsWire {
    structured_lyrics(&track.display_artist, &track.title, lyrics)
}

/// Convert a kernel [`Lyrics`] entry into `StructuredLyricsWire` under the
/// given display artist and title.
#[must_use]
pub fn structured_lyrics(artist: &str, title: &str, lyrics: &Lyrics) -> StructuredLyricsWire {
    StructuredLyricsWire {
        display_artist: artist.to_owned(),
        display_title: title.to_owned(),
        lang: lyrics
            .language
            .as_deref()
            .filter(|l| !l.is_empty())
            .unwrap_or("xxx")
            .to_owned(),
        offset: 0,
        synced: lyrics.synced,
        line: lyrics
            .lines
            .iter()
            .map(|l| LyricsLineWire {
                start: l
                    .start
                    .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
                value: l.text.to_string(),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};
    use timbre_kernel::identity::UserName;

    fn summary(id: &str, song_count: u64) -> PlaylistSummary {
        PlaylistSummary {
            id: id.to_owned(),
            name: "Mix".to_owned(),
            comment: None,
            owner: UserName::normalize("alice").unwrap(),
            public: false,
            song_count,
            duration: Duration::from_secs(song_count * 120),
            created_at: UNIX_EPOCH,
            updated_at: UNIX_EPOCH,
        }
    }

    #[test]
    fn playlist_cover_art_is_omitted_when_empty_and_present_when_populated() {
        let empty = serde_json::to_value(playlist_summary_wire(&summary("p0", 0))).unwrap();
        assert!(empty.get("coverArt").is_none());

        let populated = serde_json::to_value(playlist_summary_wire(&summary("p1", 2))).unwrap();
        assert_eq!(populated["coverArt"], "pl-p1");
    }
}
