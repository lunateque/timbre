//! Tests for strict XML 1.0 serialization and escaping across `OpenSubsonic` payloads.

use crate::xml::{escape_attr, escape_text, render_envelope};
use timbre_edge_subsonic::model::{
    AlbumInfoWire, AlbumWithSongsWire, ArtistInfo2Wire, ArtistWithAlbumsWire, Envelope,
    ExtensionWire, GenreWire, GenresWire, IndexArtistWire, LyricsListWire, NowPlayingWire, Payload,
    PlaylistSummaryWire, PlaylistsWire, SearchResult2Wire, StarredLegacyWire, StreamDetailsWire,
    TranscodeDecisionWire, UserWire,
};
use timbre_edge_subsonic::model_media::{
    AlbumId3Wire, ArtistId3Wire, ArtistRefWire, ChildWire, ContributorWire, DiscTitleWire,
    ItemDateWire, ItemGenreWire, LyricsLineWire, LyricsWire, NowPlayingEntryWire, RecordLabelWire,
    ReplayGainWire, StructuredLyricsWire,
};

fn xml_string(envelope: &Envelope) -> String {
    String::from_utf8(render_envelope(envelope).expect("xml under cap")).expect("valid utf-8 xml")
}

fn sample_song_wire() -> ChildWire {
    ChildWire {
        id: "tr-1".to_owned(),
        parent: Some("al-1".to_owned()),
        is_dir: false,
        title: "Rock & <Roll> \"Live\" '99\x00\x0B".to_owned(),
        album: Some("A&B".to_owned()),
        artist: Some("X < Y".to_owned()),
        track: Some(2),
        year: Some(1999),
        genre: Some("Rock".to_owned()),
        size: Some(4096),
        content_type: Some("audio/flac".to_owned()),
        suffix: Some("flac".to_owned()),
        duration: Some(215),
        bit_rate: Some(900),
        disc_number: Some(1),
        item_type: Some("music".to_owned()),
        is_video: Some(false),
        isrc: Some(vec!["USRC17607839".to_owned()]),
        genres: Some(vec![ItemGenreWire {
            name: "Rock & Roll".to_owned(),
        }]),
        artists: Some(vec![ArtistRefWire {
            id: "ar-1".to_owned(),
            name: "X < Y".to_owned(),
        }]),
        album_artists: Some(vec![ArtistRefWire {
            id: "ar-1".to_owned(),
            name: "X < Y".to_owned(),
        }]),
        contributors: Some(vec![ContributorWire {
            role: "performer".to_owned(),
            sub_role: Some("guitar".to_owned()),
            artist: ArtistRefWire {
                id: "ar-2".to_owned(),
                name: "Guest".to_owned(),
            },
        }]),
        moods: Some(vec!["upbeat".to_owned()]),
        replay_gain: Some(ReplayGainWire {
            track_gain: Some(-6.5),
            track_peak: Some(f64::NAN),
            album_gain: Some(-5.25),
            album_peak: Some(0.98),
        }),
        ..ChildWire::default()
    }
}

fn sample_album_wire() -> AlbumId3Wire {
    AlbumId3Wire {
        id: "al-1".to_owned(),
        name: "A&B".to_owned(),
        artist: "X < Y".to_owned(),
        artist_id: Some("ar-1".to_owned()),
        cover_art: Some("al-1".to_owned()),
        song_count: 1,
        duration: 215,
        play_count: Some(3),
        created: "2026-01-01T00:00:00Z".to_owned(),
        starred: None,
        year: Some(1999),
        genre: Some("Rock".to_owned()),
        played: None,
        user_rating: Some(5),
        average_rating: Some(4.5),
        music_brainz_id: Some("mbid-al".to_owned()),
        genres: vec![ItemGenreWire {
            name: "Rock".to_owned(),
        }],
        artists: vec![ArtistRefWire {
            id: "ar-1".to_owned(),
            name: "X < Y".to_owned(),
        }],
        display_artist: "X < Y".to_owned(),
        release_types: vec!["album".to_owned()],
        moods: vec!["energetic".to_owned()],
        sort_name: Some("ab".to_owned()),
        original_release_date: Some(ItemDateWire {
            year: 1998,
            month: Some(11),
            day: None,
        }),
        release_date: Some(ItemDateWire {
            year: 1999,
            month: Some(1),
            day: Some(15),
        }),
        is_compilation: false,
        explicit_status: "clean".to_owned(),
        disc_titles: vec![DiscTitleWire {
            disc: 1,
            title: "Side A".to_owned(),
            cover_art: Some("al-1-disc1".to_owned()),
        }],
        record_labels: vec![RecordLabelWire {
            name: "Indie".to_owned(),
        }],
        version: Some("Remaster".to_owned()),
    }
}

#[test]
fn renders_empty_and_error_with_strict_xml_escaping_and_control_stripping() {
    let empty = xml_string(&Envelope::ok(Payload::Empty));
    assert!(empty.starts_with(r#"<?xml version="1.0" encoding="UTF-8"?>"#));
    assert!(empty.contains(
        r#"<subsonic-response xmlns="http://subsonic.org/restapi" status="ok" version="1.16.1" type="timbre""#
    ));
    assert!(empty.ends_with(r#"openSubsonic="true"></subsonic-response>"#));

    let err = xml_string(&Envelope::err(40, "Bad <\"'&>\x00\x0B\u{FFFE}\u{FFFF}msg"));
    assert!(err.contains(r#"status="failed""#));
    assert!(err.contains(r#"<error code="40" message="Bad &lt;&quot;&apos;&amp;&gt;msg"/>"#));
    assert!(!err.contains('\x00') && !err.contains('\x0B'));

    assert_eq!(
        escape_attr("a\tb\nc\rd\x00\x08\x0B\x1F\u{FFFE}&<>\"'"),
        "a\tb\nc\rd&amp;&lt;&gt;&quot;&apos;"
    );
    assert_eq!(
        escape_text("a\tb\nc\rd\x00\x0B\u{FFFF}&<>\"'"),
        "a\tb\nc\rd&amp;&lt;&gt;\"'"
    );
}

#[test]
fn renders_song_album_artist_and_now_playing_with_special_chars_and_nested_elements() {
    let song = sample_song_wire();
    let song_xml = xml_string(&Envelope::ok(Payload::Song(Box::new(song.clone()))));
    assert!(song_xml.contains(r#"title="Rock &amp; &lt;Roll&gt; &quot;Live&quot; &apos;99""#));
    assert!(song_xml.contains(r#"type="music" isVideo="false""#));
    assert!(song_xml.contains("<isrc>USRC17607839</isrc>"));
    assert!(song_xml.contains(r#"<genres name="Rock &amp; Roll"/>"#));
    assert!(song_xml.contains(r#"<artists id="ar-1" name="X &lt; Y"/>"#));
    assert!(song_xml.contains(r#"<albumArtists id="ar-1" name="X &lt; Y"/>"#));
    assert!(song_xml.contains(
        r#"<contributors role="performer" subRole="guitar"><artist id="ar-2" name="Guest"/></contributors>"#
    ));
    assert!(song_xml.contains("<moods>upbeat</moods>"));
    assert!(
        song_xml.contains(r#"<replayGain trackGain="-6.5" albumGain="-5.25" albumPeak="0.98"/>"#)
    );
    assert!(!song_xml.contains("trackPeak"), "NaN float must be omitted");

    let album = sample_album_wire();
    let album_xml = xml_string(&Envelope::ok(Payload::Album(Box::new(
        AlbumWithSongsWire {
            album: album.clone(),
            song: vec![song.clone()],
        },
    ))));
    assert!(album_xml.contains(r#"<album id="al-1" name="A&amp;B""#));
    assert!(album_xml.contains(r#"<originalReleaseDate year="1998" month="11"/>"#));
    assert!(album_xml.contains(r#"<releaseDate year="1999" month="1" day="15"/>"#));
    assert!(album_xml.contains(r#"<discTitles disc="1" title="Side A" coverArt="al-1-disc1"/>"#));
    assert!(album_xml.contains(r#"<recordLabels name="Indie"/>"#));
    assert!(album_xml.contains(r#"<song id="tr-1""#));

    let artist = ArtistId3Wire {
        id: "ar-1".to_owned(),
        name: "X < Y".to_owned(),
        cover_art: None,
        album_count: 1,
        starred: None,
        music_brainz_id: Some("mbid-ar".to_owned()),
        sort_name: None,
        roles: vec!["artist".to_owned(), "composer".to_owned()],
        user_rating: None,
        average_rating: None,
    };
    let artist_xml = xml_string(&Envelope::ok(Payload::Artist(ArtistWithAlbumsWire {
        artist,
        album: vec![album],
    })));
    assert!(artist_xml.contains(r#"<artist id="ar-1" name="X &lt; Y" albumCount="1""#));
    assert!(artist_xml.contains("<roles>artist</roles><roles>composer</roles>"));
    assert!(artist_xml.contains(r#"<album id="al-1""#));

    let np_xml = xml_string(&Envelope::ok(Payload::NowPlaying(NowPlayingWire {
        entry: vec![NowPlayingEntryWire {
            child: song,
            username: "alice".to_owned(),
            minutes_ago: 2,
            player_id: 7,
            player_name: "Tempo".to_owned(),
        }],
    })));
    assert!(np_xml.contains(r#"<nowPlaying><entry id="tr-1""#));
    assert!(np_xml.contains(r#"username="alice" minutesAgo="2" playerId="7" playerName="Tempo">"#));
}

#[test]
fn renders_lyrics_genres_and_user_payloads() {
    let lyrics_list = xml_string(&Envelope::ok(Payload::LyricsList(LyricsListWire {
        structured_lyrics: vec![StructuredLyricsWire {
            display_artist: "A".to_owned(),
            display_title: "B".to_owned(),
            lang: "en".to_owned(),
            offset: -50,
            synced: true,
            line: vec![
                LyricsLineWire {
                    start: Some(1200),
                    value: "Hello <world> & friends\x00".to_owned(),
                },
                LyricsLineWire {
                    start: None,
                    value: "Unsynced".to_owned(),
                },
            ],
        }],
    })));
    assert!(lyrics_list.contains(
        r#"<lyricsList><structuredLyrics displayArtist="A" displayTitle="B" lang="en" offset="-50" synced="true"><line start="1200">Hello &lt;world&gt; &amp; friends</line><line>Unsynced</line></structuredLyrics></lyricsList>"#
    ));

    let lyrics = xml_string(&Envelope::ok(Payload::Lyrics(LyricsWire {
        artist: Some("A".to_owned()),
        title: Some("B".to_owned()),
        value: "Line 1 & <2>".to_owned(),
    })));
    assert!(lyrics.contains(r#"<lyrics artist="A" title="B">Line 1 &amp; &lt;2&gt;</lyrics>"#));

    let genres = xml_string(&Envelope::ok(Payload::Genres(GenresWire {
        genre: vec![GenreWire {
            value: "Rock & Roll".to_owned(),
            song_count: 12,
            album_count: 3,
        }],
    })));
    assert!(genres.contains(
        r#"<genres><genre songCount="12" albumCount="3">Rock &amp; Roll</genre></genres>"#
    ));

    let user = xml_string(&Envelope::ok(Payload::User(UserWire {
        username: "alice".to_owned(),
        scrobbling_enabled: true,
        admin_role: false,
        settings_role: false,
        download_role: true,
        upload_role: false,
        playlist_role: true,
        cover_art_role: false,
        comment_role: true,
        podcast_role: false,
        stream_role: true,
        jukebox_role: false,
        share_role: false,
        video_conversion_role: false,
        folder: vec![1, 2],
    })));
    assert!(user.contains(r#"<user username="alice" scrobblingEnabled="true" adminRole="false""#));
    assert!(user.contains("<folder>1</folder><folder>2</folder></user>"));
}

#[test]
fn renders_transcode_decision_extensions_info_search2_and_starred() {
    let decision = xml_string(&Envelope::ok(Payload::TranscodeDecision(
        TranscodeDecisionWire {
            can_direct_play: false,
            can_transcode: true,
            transcode_reason: vec!["AUDIO_CODEC_NOT_SUPPORTED".to_owned()],
            error_reason: None,
            transcode_params: Some("tok-123".to_owned()),
            source_stream: StreamDetailsWire {
                protocol: "http".to_owned(),
                container: "flac".to_owned(),
                codec: "flac".to_owned(),
                audio_channels: Some(2),
                audio_bitrate: Some(900_000),
                audio_samplerate: Some(44_100),
                audio_bitdepth: Some(16),
            },
            transcode_stream: Some(StreamDetailsWire {
                protocol: "http".to_owned(),
                container: "ogg".to_owned(),
                codec: "opus".to_owned(),
                audio_channels: Some(2),
                audio_bitrate: Some(128_000),
                audio_samplerate: Some(48_000),
                audio_bitdepth: None,
            }),
        },
    )));
    assert!(decision.contains(
        r#"<transcodeDecision canDirectPlay="false" canTranscode="true" transcodeParams="tok-123">"#
    ));
    assert!(decision.contains("<transcodeReason>AUDIO_CODEC_NOT_SUPPORTED</transcodeReason>"));
    assert!(decision.contains(
        r#"<sourceStream protocol="http" container="flac" codec="flac" audioChannels="2" audioBitrate="900000" audioSamplerate="44100" audioBitdepth="16"/>"#
    ));
    assert!(decision.contains(
        r#"<transcodeStream protocol="http" container="ogg" codec="opus" audioChannels="2" audioBitrate="128000" audioSamplerate="48000"/>"#
    ));

    let exts = xml_string(&Envelope::ok(Payload::OpenSubsonicExtensions(vec![
        ExtensionWire {
            name: "apiKeyAuthentication".to_owned(),
            versions: vec![1],
        },
    ])));
    assert!(exts.contains(
        r#"<openSubsonicExtensions name="apiKeyAuthentication"><versions>1</versions></openSubsonicExtensions>"#
    ));

    let info = xml_string(&Envelope::ok(Payload::ArtistInfo2(ArtistInfo2Wire {
        music_brainz_id: Some("mbid-1".to_owned()),
        similar_artist: Vec::new(),
    })));
    assert!(info.contains("<artistInfo2><musicBrainzId>mbid-1</musicBrainzId></artistInfo2>"));
    let al_info = xml_string(&Envelope::ok(Payload::AlbumInfo(AlbumInfoWire {
        music_brainz_id: Some("mbid-2".to_owned()),
    })));
    assert!(al_info.contains("<albumInfo><musicBrainzId>mbid-2</musicBrainzId></albumInfo>"));

    let idx_artist = IndexArtistWire {
        id: "ar-1".to_owned(),
        name: "Alpha".to_owned(),
        starred: Some("2026-01-01T00:00:00Z".to_owned()),
        user_rating: None,
        average_rating: None,
    };
    let s2 = xml_string(&Envelope::ok(Payload::SearchResult2(SearchResult2Wire {
        artist: vec![idx_artist.clone()],
        album: Vec::new(),
        song: Vec::new(),
    })));
    assert!(s2.contains(
        r#"<searchResult2><artist id="ar-1" name="Alpha" starred="2026-01-01T00:00:00Z"/></searchResult2>"#
    ));

    let starred = xml_string(&Envelope::ok(Payload::Starred(StarredLegacyWire {
        artist: vec![idx_artist],
        album: Vec::new(),
        song: Vec::new(),
    })));
    assert!(starred.contains(
        r#"<starred><artist id="ar-1" name="Alpha" starred="2026-01-01T00:00:00Z"/></starred>"#
    ));
}

#[test]
fn renders_playlists_omitting_cover_art_when_absent() {
    let playlists = xml_string(&Envelope::ok(Payload::Playlists(PlaylistsWire {
        playlist: vec![
            PlaylistSummaryWire {
                id: "p0".to_owned(),
                name: "Empty".to_owned(),
                comment: None,
                owner: "alice".to_owned(),
                public: false,
                song_count: 0,
                duration: 0,
                created: "2026-01-01T00:00:00Z".to_owned(),
                changed: "2026-01-01T00:00:00Z".to_owned(),
                cover_art: None,
            },
            PlaylistSummaryWire {
                id: "p1".to_owned(),
                name: "Full".to_owned(),
                comment: None,
                owner: "alice".to_owned(),
                public: true,
                song_count: 2,
                duration: 240,
                created: "2026-01-01T00:00:00Z".to_owned(),
                changed: "2026-01-01T00:00:00Z".to_owned(),
                cover_art: Some("pl-p1".to_owned()),
            },
        ],
    })));
    assert!(playlists.contains(
        r#"<playlist id="p0" name="Empty" owner="alice" public="false" songCount="0" duration="0" created="2026-01-01T00:00:00Z" changed="2026-01-01T00:00:00Z"/>"#
    ));
    assert!(playlists.contains(r#"<playlist id="p1" name="Full""#));
    assert!(playlists.contains(r#"coverArt="pl-p1"/>"#));
}
