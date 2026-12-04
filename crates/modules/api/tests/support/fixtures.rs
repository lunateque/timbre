//! Sample catalog fixtures and folders stub shared by `crates/modules/api/tests/`.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};
use timbre_kernel::catalog::{
    Album, Artist, ArtistRef, CompilationSource, Credit, DiscTitle, ExplicitStatus, ItemDate,
    Movement, ReplayGain, Track,
};
use timbre_kernel::folders::{FolderIndex, Folders, Versioned};
use timbre_kernel::library_tree::{Folder, FolderEntry, LibraryFile, LibraryRoot};
use timbre_kernel::{Ctx, Failure, FailureCode, Fallible, Page, PageRequest, Port};

pub(crate) const ART_HASH_ID: &str = "al-1-0123456789abcdef0123456789abcdef";

#[derive(Debug)]
pub(crate) struct StubFailure {
    code: FailureCode,
    status: u16,
    msg: &'static str,
}

impl StubFailure {
    pub(crate) fn not_found() -> Box<dyn Failure> {
        Box::new(Self {
            code: FailureCode::new("library.not_found"),
            status: 404,
            msg: "Not found.",
        })
    }

    pub(crate) fn forbidden() -> Box<dyn Failure> {
        Box::new(Self {
            code: FailureCode::new("library.forbidden"),
            status: 403,
            msg: "Forbidden.",
        })
    }

    pub(crate) fn conflict() -> Box<dyn Failure> {
        Box::new(Self {
            code: FailureCode::new("playlists.conflict"),
            status: 409,
            msg: "The playlist changed while it was being updated.",
        })
    }

    pub(crate) fn storage_error(status: u16) -> Box<dyn Failure> {
        Box::new(Self {
            code: FailureCode::new("playlists.storage_failed"),
            status,
            msg: "Temporary storage failure.",
        })
    }
}

impl Failure for StubFailure {
    fn code(&self) -> FailureCode {
        self.code
    }

    fn status(&self) -> u16 {
        self.status
    }

    fn public_message(&self) -> &str {
        self.msg
    }
}

pub(crate) fn sample_artist() -> Artist {
    Artist {
        id: "ar1".to_owned(),
        name: "Aurora Fields".to_owned(),
        sort_name: Some("Fields, Aurora".to_owned()),
        order_name: "aurorafields".to_owned(),
        musicbrainz_id: Some("mb-ar1".to_owned()),
        roles: vec!["albumartist".to_owned(), "artist".to_owned()],
        album_count: 1,
        cover_art: Some(ART_HASH_ID.to_owned()),
    }
}

pub(crate) fn sample_album() -> Album {
    Album {
        id: "al1".to_owned(),
        name: "First Light".to_owned(),
        sort_name: None,
        order_name: "firstlight".to_owned(),
        display_artist: "Aurora Fields".to_owned(),
        credits: vec![Credit {
            artist: ArtistRef {
                id: "ar1".to_owned(),
                name: "Aurora Fields".to_owned(),
            },
            role: "albumartist".to_owned(),
            sub_role: None,
            join_phrase: String::new(),
        }],
        musicbrainz_id: Some("mb-al1".to_owned()),
        release_group_id: Some("mb-rg1".to_owned()),
        version: Some("Deluxe".to_owned()),
        release_types: vec!["album".to_owned()],
        compilation: Some(CompilationSource::Tag),
        year: Some(2024),
        original_release_date: Some(ItemDate {
            year: 2024,
            month: Some(3),
            day: Some(15),
        }),
        release_date: Some(ItemDate {
            year: 2024,
            month: Some(3),
            day: Some(15),
        }),
        disc_titles: vec![DiscTitle {
            disc: 1,
            title: "Side A".to_owned(),
            cover_art: Some(ART_HASH_ID.to_owned()),
        }],
        record_labels: vec!["Signal".to_owned()],
        moods: vec!["calm".to_owned()],
        genres: vec!["Ambient".to_owned()],
        explicit_status: Some(ExplicitStatus::None),
        cover_art: Some(ART_HASH_ID.to_owned()),
        song_count: 1,
        duration: Duration::from_secs(180),
        created: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    }
}

pub(crate) fn sample_track() -> Track {
    Track {
        id: "tr1".to_owned(),
        title: "Dawn".to_owned(),
        sort_name: None,
        album_id: "al1".to_owned(),
        album: "First Light".to_owned(),
        display_artist: "Aurora Fields".to_owned(),
        display_album_artist: "Aurora Fields".to_owned(),
        display_composer: "A. Fields".to_owned(),
        credits: vec![Credit {
            artist: ArtistRef {
                id: "ar1".to_owned(),
                name: "Aurora Fields".to_owned(),
            },
            role: "artist".to_owned(),
            sub_role: None,
            join_phrase: " feat. ".to_owned(),
        }],
        track_number: Some(1),
        disc_number: Some(1),
        year: Some(2024),
        genres: vec!["Ambient".to_owned()],
        musicbrainz_id: Some("mb-tr1".to_owned()),
        isrc: vec!["USABC2400001".to_owned()],
        moods: vec!["calm".to_owned()],
        bpm: Some(92),
        comment: Some("opening".to_owned()),
        media_type: Some("Digital Media".to_owned()),
        explicit_status: Some(ExplicitStatus::Clean),
        movements: vec![Movement {
            name: Some("Prelude".to_owned()),
            number: Some(1),
            total: Some(3),
        }],
        groupings: vec!["Morning".to_owned()],
        works: vec!["Suite No. 1".to_owned()],
        show_movement: Some(true),
        replay_gain: ReplayGain {
            track_gain: Some(-4.5),
            track_peak: Some(0.95),
            album_gain: Some(-4.2),
            album_peak: Some(0.98),
        },
        cover_art: Some(ART_HASH_ID.to_owned()),
        duration: Duration::from_secs(180),
        size: 12_000_000,
        bitrate_kbps: Some(900),
        sample_rate: Some(44_100),
        channels: Some(2),
        bit_depth: Some(16),
        suffix: "flac".to_owned(),
        container: Some("flac".to_owned()),
        codec: Some("flac".to_owned()),
        validator: Some("deadbeef01".to_owned()),
        created: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    }
}

pub(crate) struct MockFolders;
impl Port for MockFolders {}

impl Folders for MockFolders {
    fn roots(&self, _: &Ctx, _: PageRequest<'_>) -> Fallible<Page<LibraryRoot>> {
        Ok(Page {
            items: vec![LibraryRoot {
                id: "r1".to_owned(),
                folder_id: "f1".to_owned(),
                path: PathBuf::from("/private/srv/music-library"),
            }],
            next: None,
        })
    }

    fn indexes(
        &self,
        _: &Ctx,
        _: Option<&str>,
        _: Option<u64>,
        _: PageRequest<'_>,
    ) -> Fallible<Versioned<Page<FolderIndex>>> {
        Ok(Versioned::Changed {
            version: 7,
            value: Page {
                items: Vec::new(),
                next: None,
            },
        })
    }

    fn folder(
        &self,
        _: &Ctx,
        id: &str,
        if_modified_since: Option<u64>,
        _: PageRequest<'_>,
    ) -> Fallible<Versioned<Folder>> {
        if id != "f1" {
            return Err(StubFailure::not_found());
        }
        if if_modified_since == Some(7) {
            return Ok(Versioned::NotModified);
        }
        Ok(Versioned::Changed {
            version: 7,
            value: Folder {
                id: "f1".to_owned(),
                root_id: "r1".to_owned(),
                parent_id: None,
                name: OsString::from("music-library"),
                relative_path: PathBuf::from("Aurora").join("First Light"),
                ignored: false,
                children: Page {
                    items: vec![
                        FolderEntry::Folder {
                            id: "f2".to_owned(),
                            name: OsString::from("Bonus"),
                            ignored: false,
                        },
                        FolderEntry::File {
                            name: OsString::from("01 Dawn.flac"),
                            kind: LibraryFile::Audio {
                                track_id: "tr1".to_owned(),
                            },
                        },
                    ],
                    next: None,
                },
            },
        })
    }
}
