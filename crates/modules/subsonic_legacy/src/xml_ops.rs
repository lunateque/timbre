//! XML rendering for `OpenSubsonic` operational payloads: playlists, lyrics,
//! play queues, bookmarks, users, and transcoding decisions.

use crate::xml::XmlWriter;
use crate::xml_items;
use timbre_edge_subsonic::model::{
    BookmarkWire, BookmarksWire, InternetRadioStationWire, InternetRadioStationsWire,
    LyricsListWire, PlayQueueByIndexWire, PlayQueueWire, PlaylistSummaryWire, PlaylistWire,
    PlaylistsWire, StreamDetailsWire, TranscodeDecisionWire, UserWire, UsersWire,
};
use timbre_edge_subsonic::model_media::{LyricsLineWire, LyricsWire, StructuredLyricsWire};

pub(crate) fn write_playlists(w: &mut XmlWriter, PlaylistsWire { playlist }: &PlaylistsWire) {
    w.start("playlists");
    w.open();
    for summary in playlist {
        write_playlist_summary_attrs(w, summary);
        w.empty();
    }
    w.end("playlists");
}

pub(crate) fn write_playlist(w: &mut XmlWriter, PlaylistWire { summary, entry }: &PlaylistWire) {
    write_playlist_summary_attrs(w, summary);
    w.open();
    for track in entry {
        xml_items::write_child(w, "entry", track);
    }
    w.end("playlist");
}

fn write_playlist_summary_attrs(w: &mut XmlWriter, summary: &PlaylistSummaryWire) {
    let PlaylistSummaryWire {
        id,
        name,
        comment,
        owner,
        public,
        song_count,
        duration,
        created,
        changed,
        cover_art,
    } = summary;
    w.start("playlist");
    w.attr("id", id);
    w.attr("name", name);
    w.attr_opt("comment", comment.as_deref());
    w.attr("owner", owner);
    w.attr_bool("public", *public);
    w.attr_num("songCount", *song_count);
    w.attr_num("duration", *duration);
    w.attr("created", created);
    w.attr("changed", changed);
    w.attr_opt("coverArt", cover_art.as_deref());
}

pub(crate) fn write_lyrics(
    w: &mut XmlWriter,
    LyricsWire {
        artist,
        title,
        value,
    }: &LyricsWire,
) {
    w.start("lyrics");
    w.attr_opt("artist", artist.as_deref());
    w.attr_opt("title", title.as_deref());
    w.open();
    w.text(value);
    w.end("lyrics");
}

pub(crate) fn write_lyrics_list(
    w: &mut XmlWriter,
    LyricsListWire { structured_lyrics }: &LyricsListWire,
) {
    w.start("lyricsList");
    w.open();
    for StructuredLyricsWire {
        display_artist,
        display_title,
        lang,
        offset,
        synced,
        line,
    } in structured_lyrics
    {
        w.start("structuredLyrics");
        w.attr("displayArtist", display_artist);
        w.attr("displayTitle", display_title);
        w.attr("lang", lang);
        w.attr_num("offset", *offset);
        w.attr_bool("synced", *synced);
        w.open();
        for LyricsLineWire { start, value } in line {
            w.start("line");
            w.attr_opt_num("start", *start);
            w.open();
            w.text(value);
            w.end("line");
        }
        w.end("structuredLyrics");
    }
    w.end("lyricsList");
}

pub(crate) fn write_play_queue(w: &mut XmlWriter, queue: &PlayQueueWire) {
    let PlayQueueWire {
        current,
        position,
        username,
        changed,
        changed_by,
        entry,
    } = queue;
    w.start("playQueue");
    w.attr_opt("current", current.as_deref());
    w.attr_num("position", *position);
    w.attr("username", username);
    w.attr("changed", changed);
    w.attr("changedBy", changed_by);
    w.open();
    for track in entry {
        xml_items::write_child(w, "entry", track);
    }
    w.end("playQueue");
}

pub(crate) fn write_play_queue_by_index(w: &mut XmlWriter, queue: &PlayQueueByIndexWire) {
    let PlayQueueByIndexWire {
        current_index,
        position,
        username,
        changed,
        changed_by,
        entry,
    } = queue;
    w.start("playQueueByIndex");
    w.attr_opt_num("currentIndex", *current_index);
    w.attr_num("position", *position);
    w.attr("username", username);
    w.attr("changed", changed);
    w.attr("changedBy", changed_by);
    w.open();
    for track in entry {
        xml_items::write_child(w, "entry", track);
    }
    w.end("playQueueByIndex");
}

pub(crate) fn write_bookmarks(w: &mut XmlWriter, BookmarksWire { bookmark }: &BookmarksWire) {
    w.start("bookmarks");
    w.open();
    for BookmarkWire {
        position,
        username,
        comment,
        created,
        changed,
        entry,
    } in bookmark
    {
        w.start("bookmark");
        w.attr_num("position", *position);
        w.attr("username", username);
        w.attr_opt("comment", comment.as_deref());
        w.attr("created", created);
        w.attr("changed", changed);
        w.open();
        xml_items::write_child(w, "entry", entry);
        w.end("bookmark");
    }
    w.end("bookmarks");
}

pub(crate) fn write_users(w: &mut XmlWriter, UsersWire { user }: &UsersWire) {
    w.start("users");
    w.open();
    for entry in user {
        write_user(w, entry);
    }
    w.end("users");
}

pub(crate) fn write_user(w: &mut XmlWriter, user: &UserWire) {
    let UserWire {
        username,
        scrobbling_enabled,
        admin_role,
        settings_role,
        download_role,
        upload_role,
        playlist_role,
        cover_art_role,
        comment_role,
        podcast_role,
        stream_role,
        jukebox_role,
        share_role,
        video_conversion_role,
        folder,
    } = user;
    w.start("user");
    w.attr("username", username);
    w.attr_bool("scrobblingEnabled", *scrobbling_enabled);
    w.attr_bool("adminRole", *admin_role);
    w.attr_bool("settingsRole", *settings_role);
    w.attr_bool("downloadRole", *download_role);
    w.attr_bool("uploadRole", *upload_role);
    w.attr_bool("playlistRole", *playlist_role);
    w.attr_bool("coverArtRole", *cover_art_role);
    w.attr_bool("commentRole", *comment_role);
    w.attr_bool("podcastRole", *podcast_role);
    w.attr_bool("streamRole", *stream_role);
    w.attr_bool("jukeboxRole", *jukebox_role);
    w.attr_bool("shareRole", *share_role);
    w.attr_bool("videoConversionRole", *video_conversion_role);
    w.open();
    for id in folder {
        w.text_elem("folder", &id.to_string());
    }
    w.end("user");
}

pub(crate) fn write_transcode_decision(w: &mut XmlWriter, decision: &TranscodeDecisionWire) {
    let TranscodeDecisionWire {
        can_direct_play,
        can_transcode,
        transcode_reason,
        error_reason,
        transcode_params,
        source_stream,
        transcode_stream,
    } = decision;
    w.start("transcodeDecision");
    w.attr_bool("canDirectPlay", *can_direct_play);
    w.attr_bool("canTranscode", *can_transcode);
    w.attr_opt("errorReason", error_reason.as_deref());
    w.attr_opt("transcodeParams", transcode_params.as_deref());
    w.open();
    for reason in transcode_reason {
        w.text_elem("transcodeReason", reason);
    }
    write_stream_details(w, "sourceStream", source_stream);
    if let Some(target) = transcode_stream {
        write_stream_details(w, "transcodeStream", target);
    }
    w.end("transcodeDecision");
}

fn write_stream_details(w: &mut XmlWriter, tag: &str, details: &StreamDetailsWire) {
    let StreamDetailsWire {
        protocol,
        container,
        codec,
        audio_channels,
        audio_bitrate,
        audio_samplerate,
        audio_bitdepth,
    } = details;
    w.start(tag);
    w.attr("protocol", protocol);
    w.attr("container", container);
    w.attr("codec", codec);
    w.attr_opt_num("audioChannels", *audio_channels);
    w.attr_opt_num("audioBitrate", *audio_bitrate);
    w.attr_opt_num("audioSamplerate", *audio_samplerate);
    w.attr_opt_num("audioBitdepth", *audio_bitdepth);
    w.empty();
}

pub(crate) fn write_internet_radio_stations(
    w: &mut XmlWriter,
    InternetRadioStationsWire {
        internet_radio_station,
    }: &InternetRadioStationsWire,
) {
    w.start("internetRadioStations");
    w.open();
    for InternetRadioStationWire {
        id,
        name,
        stream_url,
        home_page_url,
    } in internet_radio_station
    {
        w.start("internetRadioStation");
        w.attr("id", id);
        w.attr("name", name);
        w.attr("streamUrl", stream_url);
        w.attr_opt("homePageUrl", home_page_url.as_deref());
        w.empty();
    }
    w.end("internetRadioStations");
}
