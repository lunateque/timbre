//! XML rendering for `OpenSubsonic` media items (`ArtistID3`, `AlbumID3`,
//! `Child`, `IndexArtist`, and `NowPlayingEntry`).

use crate::xml::XmlWriter;
use timbre_edge_subsonic::model::{AlbumWithSongsWire, ArtistWithAlbumsWire, IndexArtistWire};
use timbre_edge_subsonic::model_media::{
    AlbumId3Wire, ArtistId3Wire, ArtistRefWire, ChildWire, ContributorWire, DiscTitleWire,
    ItemDateWire, ItemGenreWire, NowPlayingEntryWire, RecordLabelWire, ReplayGainWire,
};

pub(crate) fn write_index_artist(w: &mut XmlWriter, artist: &IndexArtistWire) {
    let IndexArtistWire {
        id,
        name,
        starred,
        user_rating,
        average_rating,
    } = artist;
    w.start("artist");
    w.attr("id", id);
    w.attr("name", name);
    w.attr_opt("starred", starred.as_deref());
    w.attr_opt_num("userRating", *user_rating);
    w.attr_opt_f64("averageRating", *average_rating);
    w.empty();
}

pub(crate) fn write_artist_id3(w: &mut XmlWriter, tag: &str, artist: &ArtistId3Wire) {
    write_artist_id3_with(w, tag, artist, |_| {});
}

pub(crate) fn write_artist_with_albums(w: &mut XmlWriter, item: &ArtistWithAlbumsWire) {
    let ArtistWithAlbumsWire { artist, album } = item;
    write_artist_id3_with(w, "artist", artist, |w| {
        for entry in album {
            write_album_id3(w, "album", entry);
        }
    });
}

fn write_artist_id3_with(
    w: &mut XmlWriter,
    tag: &str,
    artist: &ArtistId3Wire,
    extra_children: impl FnOnce(&mut XmlWriter),
) {
    let ArtistId3Wire {
        id,
        name,
        cover_art,
        album_count,
        starred,
        music_brainz_id,
        sort_name,
        roles,
        user_rating,
        average_rating,
    } = artist;
    w.start(tag);
    w.attr("id", id);
    w.attr("name", name);
    w.attr_opt("coverArt", cover_art.as_deref());
    w.attr_num("albumCount", *album_count);
    w.attr_opt("starred", starred.as_deref());
    w.attr_opt("musicBrainzId", music_brainz_id.as_deref());
    w.attr_opt("sortName", sort_name.as_deref());
    w.attr_opt_num("userRating", *user_rating);
    w.attr_opt_f64("averageRating", *average_rating);
    w.open();
    for role in roles {
        w.text_elem("roles", role);
    }
    extra_children(w);
    w.end(tag);
}

pub(crate) fn write_album_id3(w: &mut XmlWriter, tag: &str, album: &AlbumId3Wire) {
    write_album_id3_with(w, tag, album, |_| {});
}

pub(crate) fn write_album_with_songs(w: &mut XmlWriter, item: &AlbumWithSongsWire) {
    let AlbumWithSongsWire { album, song } = item;
    write_album_id3_with(w, "album", album, |w| {
        for track in song {
            write_child(w, "song", track);
        }
    });
}

fn write_album_id3_with(
    w: &mut XmlWriter,
    tag: &str,
    album: &AlbumId3Wire,
    extra_children: impl FnOnce(&mut XmlWriter),
) {
    let AlbumId3Wire {
        id,
        name,
        artist,
        artist_id,
        cover_art,
        song_count,
        duration,
        play_count,
        created,
        starred,
        year,
        genre,
        played,
        user_rating,
        average_rating,
        music_brainz_id,
        genres,
        artists,
        display_artist,
        release_types,
        moods,
        sort_name,
        original_release_date,
        release_date,
        is_compilation,
        explicit_status,
        disc_titles,
        record_labels,
        version,
    } = album;
    w.start(tag);
    w.attr("id", id);
    w.attr("name", name);
    w.attr("artist", artist);
    w.attr_opt("artistId", artist_id.as_deref());
    w.attr_opt("coverArt", cover_art.as_deref());
    w.attr_num("songCount", *song_count);
    w.attr_num("duration", *duration);
    w.attr_opt_num("playCount", *play_count);
    w.attr("created", created);
    w.attr_opt("starred", starred.as_deref());
    w.attr_opt_num("year", *year);
    w.attr_opt("genre", genre.as_deref());
    w.attr_opt("played", played.as_deref());
    w.attr_opt_num("userRating", *user_rating);
    w.attr_opt_f64("averageRating", *average_rating);
    w.attr_opt("musicBrainzId", music_brainz_id.as_deref());
    w.attr("displayArtist", display_artist);
    w.attr_opt("sortName", sort_name.as_deref());
    w.attr_bool("isCompilation", *is_compilation);
    w.attr("explicitStatus", explicit_status);
    w.attr_opt("version", version.as_deref());
    w.open();
    write_item_genres(w, genres);
    write_artist_refs(w, "artists", artists);
    for kind in release_types {
        w.text_elem("releaseTypes", kind);
    }
    for mood in moods {
        w.text_elem("moods", mood);
    }
    if let Some(date) = original_release_date {
        write_item_date(w, "originalReleaseDate", date);
    }
    if let Some(date) = release_date {
        write_item_date(w, "releaseDate", date);
    }
    for DiscTitleWire {
        disc,
        title,
        cover_art,
    } in disc_titles
    {
        w.start("discTitles");
        w.attr_num("disc", *disc);
        w.attr("title", title);
        w.attr_opt("coverArt", cover_art.as_deref());
        w.empty();
    }
    for RecordLabelWire { name } in record_labels {
        w.start("recordLabels");
        w.attr("name", name);
        w.empty();
    }
    extra_children(w);
    w.end(tag);
}

pub(crate) fn write_child(w: &mut XmlWriter, tag: &str, child: &ChildWire) {
    write_child_with(w, tag, child, |_| {});
}

pub(crate) fn write_now_playing_entry(w: &mut XmlWriter, entry: &NowPlayingEntryWire) {
    let NowPlayingEntryWire {
        child,
        username,
        minutes_ago,
        player_id,
        player_name,
    } = entry;
    write_child_with(w, "entry", child, |w| {
        w.attr("username", username);
        w.attr_num("minutesAgo", *minutes_ago);
        w.attr_num("playerId", *player_id);
        w.attr("playerName", player_name);
    });
}

#[expect(
    clippy::too_many_lines,
    reason = "OpenSubsonic Child carries 45 distinct wire fields; destructuring every field guarantees none is omitted"
)]
fn write_child_with(
    w: &mut XmlWriter,
    tag: &str,
    child: &ChildWire,
    extra_attrs: impl FnOnce(&mut XmlWriter),
) {
    let ChildWire {
        id,
        parent,
        is_dir,
        title,
        album,
        artist,
        track,
        year,
        genre,
        cover_art,
        size,
        content_type,
        suffix,
        duration,
        bit_rate,
        disc_number,
        created,
        album_id,
        artist_id,
        item_type,
        is_video,
        bpm,
        comment,
        sort_name,
        media_type,
        music_brainz_id,
        isrc,
        genres,
        artists,
        display_artist,
        album_artists,
        display_album_artist,
        contributors,
        display_composer,
        moods,
        replay_gain,
        channel_count,
        sampling_rate,
        bit_depth,
        explicit_status,
        starred,
        user_rating,
        average_rating,
        play_count,
        played,
    } = child;
    w.start(tag);
    w.attr("id", id);
    w.attr_opt("parent", parent.as_deref());
    w.attr_bool("isDir", *is_dir);
    w.attr("title", title);
    w.attr_opt("album", album.as_deref());
    w.attr_opt("artist", artist.as_deref());
    w.attr_opt_num("track", *track);
    w.attr_opt_num("year", *year);
    w.attr_opt("genre", genre.as_deref());
    w.attr_opt("coverArt", cover_art.as_deref());
    w.attr_opt_num("size", *size);
    w.attr_opt("contentType", content_type.as_deref());
    w.attr_opt("suffix", suffix.as_deref());
    w.attr_opt_num("duration", *duration);
    w.attr_opt_num("bitRate", *bit_rate);
    w.attr_opt_num("discNumber", *disc_number);
    w.attr_opt("created", created.as_deref());
    w.attr_opt("albumId", album_id.as_deref());
    w.attr_opt("artistId", artist_id.as_deref());
    w.attr_opt("type", item_type.as_deref());
    w.attr_opt_bool("isVideo", *is_video);
    w.attr_opt_num("bpm", *bpm);
    w.attr_opt("comment", comment.as_deref());
    w.attr_opt("sortName", sort_name.as_deref());
    w.attr_opt("mediaType", media_type.as_deref());
    w.attr_opt("musicBrainzId", music_brainz_id.as_deref());
    w.attr_opt("displayArtist", display_artist.as_deref());
    w.attr_opt("displayAlbumArtist", display_album_artist.as_deref());
    w.attr_opt("displayComposer", display_composer.as_deref());
    w.attr_opt_num("channelCount", *channel_count);
    w.attr_opt_num("samplingRate", *sampling_rate);
    w.attr_opt_num("bitDepth", *bit_depth);
    w.attr_opt("explicitStatus", explicit_status.as_deref());
    w.attr_opt("starred", starred.as_deref());
    w.attr_opt_num("userRating", *user_rating);
    w.attr_opt_f64("averageRating", *average_rating);
    w.attr_opt_num("playCount", *play_count);
    w.attr_opt("played", played.as_deref());
    extra_attrs(w);
    w.open();
    if let Some(isrcs) = isrc {
        for code in isrcs {
            w.text_elem("isrc", code);
        }
    }
    if let Some(genres) = genres {
        write_item_genres(w, genres);
    }
    if let Some(artists) = artists {
        write_artist_refs(w, "artists", artists);
    }
    if let Some(album_artists) = album_artists {
        write_artist_refs(w, "albumArtists", album_artists);
    }
    if let Some(contributors) = contributors {
        for ContributorWire {
            role,
            sub_role,
            artist,
        } in contributors
        {
            w.start("contributors");
            w.attr("role", role);
            w.attr_opt("subRole", sub_role.as_deref());
            w.open();
            write_artist_ref(w, "artist", artist);
            w.end("contributors");
        }
    }
    if let Some(moods) = moods {
        for mood in moods {
            w.text_elem("moods", mood);
        }
    }
    if let Some(rg) = replay_gain {
        write_replay_gain(w, rg);
    }
    w.end(tag);
}

fn write_item_genres(w: &mut XmlWriter, genres: &[ItemGenreWire]) {
    for ItemGenreWire { name } in genres {
        w.start("genres");
        w.attr("name", name);
        w.empty();
    }
}

fn write_artist_refs(w: &mut XmlWriter, tag: &str, refs: &[ArtistRefWire]) {
    for item in refs {
        write_artist_ref(w, tag, item);
    }
}

fn write_artist_ref(w: &mut XmlWriter, tag: &str, ArtistRefWire { id, name }: &ArtistRefWire) {
    w.start(tag);
    w.attr("id", id);
    w.attr("name", name);
    w.empty();
}

fn write_item_date(w: &mut XmlWriter, tag: &str, ItemDateWire { year, month, day }: &ItemDateWire) {
    w.start(tag);
    w.attr_num("year", *year);
    w.attr_opt_num("month", *month);
    w.attr_opt_num("day", *day);
    w.empty();
}

fn write_replay_gain(w: &mut XmlWriter, rg: &ReplayGainWire) {
    let ReplayGainWire {
        track_gain,
        track_peak,
        album_gain,
        album_peak,
    } = rg;
    w.start("replayGain");
    w.attr_opt_f64("trackGain", *track_gain);
    w.attr_opt_f64("trackPeak", *track_peak);
    w.attr_opt_f64("albumGain", *album_gain);
    w.attr_opt_f64("albumPeak", *album_peak);
    w.empty();
}
