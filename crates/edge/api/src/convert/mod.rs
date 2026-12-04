//! Kernel-to-wire conversions for catalog, lyrics, folder, device, and scan DTOs.

mod ops;

pub use ops::{
    activity_sync_wire, bookmark_wire, catalog_sync_wire, parse_item_kind, play_queue_wire,
    playlist_summary_wire, playlist_sync_wire, stream_decision_wire,
};

use crate::model::{DeviceWire, PageWire, ScanStatusWire, StreamProfileWire};
use crate::model_catalog::{
    AlbumWire, ArtistWire, CreditWire, DiscTitleWire, FolderEntryWire, FolderWire, GenreWire,
    ItemDateWire, LibraryRootWire, LyricLineWire, LyricsWire, MovementWire, ReplayGainWire,
    TrackWire, WordCueWire,
};
use crate::time::{duration_ms, to_unix_ms};
use std::path::{Component, Path};
use timbre_kernel::Page;
use timbre_kernel::catalog::{
    Album, Artist, CompilationSource, Credit, DiscTitle, ExplicitStatus, Genre, ItemDate, Lyrics,
    Movement, ReplayGain, ScanStatus, Track,
};
use timbre_kernel::directory::{DirectoryDevice, StreamFormat};
use timbre_kernel::library_tree::{Folder, FolderEntry, LibraryFile, LibraryRoot};

/// Convert a kernel [`Page`] into [`PageWire`] by mapping each item.
#[must_use]
pub fn page_wire<T, U>(
    page: Page<T>,
    offset: usize,
    limit: usize,
    map: impl FnMut(T) -> U,
) -> PageWire<U> {
    PageWire {
        items: page.items.into_iter().map(map).collect(),
        offset,
        limit,
        has_more: page.next.is_some(),
        next_cursor: page.next.map(|cursor| cursor.as_str().to_owned()),
    }
}

/// Convert [`DirectoryDevice`] to [`DeviceWire`].
#[must_use]
pub fn device_wire(device: DirectoryDevice) -> DeviceWire {
    DeviceWire {
        id: device.id,
        label: device.label,
        key_prefix: device.key_prefix,
        created_at_ms: to_unix_ms(device.created),
        last_used_at_ms: device.last_used.map(to_unix_ms),
        expires_at_ms: device.expires.map(to_unix_ms),
        stream_profile: StreamProfileWire {
            max_bitrate_kbps: device.stream.max_bitrate_kbps,
            format: device
                .stream
                .format
                .map(|fmt| StreamFormat::label(fmt).to_owned()),
        },
    }
}

/// Convert [`ScanStatus`] to [`ScanStatusWire`].
#[must_use]
pub fn scan_status_wire(status: ScanStatus) -> ScanStatusWire {
    ScanStatusWire {
        scanning: status.scanning,
        tracks: status.tracks,
        folders: status.folders,
        tag_reads: status.tag_reads,
        unreadable: status.unreadable,
        finished_at_ms: status.finished.map(to_unix_ms),
    }
}

/// Convert [`Artist`] to [`ArtistWire`].
#[must_use]
pub fn artist_wire(artist: Artist) -> ArtistWire {
    ArtistWire {
        id: artist.id,
        name: artist.name,
        sort_name: artist.sort_name,
        order_name: artist.order_name,
        musicbrainz_id: artist.musicbrainz_id,
        roles: artist.roles,
        album_count: artist.album_count,
        cover_art_id: artist.cover_art,
    }
}

/// Convert [`Album`] to [`AlbumWire`].
#[must_use]
pub fn album_wire(album: Album) -> AlbumWire {
    AlbumWire {
        id: album.id,
        name: album.name,
        sort_name: album.sort_name,
        order_name: album.order_name,
        display_artist: album.display_artist,
        credits: album.credits.into_iter().map(credit_wire).collect(),
        musicbrainz_id: album.musicbrainz_id,
        release_group_id: album.release_group_id,
        version: album.version,
        release_types: album.release_types,
        compilation: album.compilation.map(compilation_label),
        year: album.year,
        original_release_date: album.original_release_date.map(item_date_wire),
        release_date: album.release_date.map(item_date_wire),
        disc_titles: album.disc_titles.into_iter().map(disc_title_wire).collect(),
        record_labels: album.record_labels,
        moods: album.moods,
        genres: album.genres,
        explicit_status: album.explicit_status.map(explicit_label),
        cover_art_id: album.cover_art,
        song_count: album.song_count,
        duration_ms: duration_ms(album.duration),
        created_at_ms: to_unix_ms(album.created),
    }
}

/// Convert [`Track`] to [`TrackWire`].
#[must_use]
pub fn track_wire(track: Track) -> TrackWire {
    TrackWire {
        id: track.id,
        title: track.title,
        sort_name: track.sort_name,
        album_id: track.album_id,
        album: track.album,
        display_artist: track.display_artist,
        display_album_artist: track.display_album_artist,
        display_composer: track.display_composer,
        credits: track.credits.into_iter().map(credit_wire).collect(),
        track_number: track.track_number,
        disc_number: track.disc_number,
        year: track.year,
        genres: track.genres,
        musicbrainz_id: track.musicbrainz_id,
        isrc: track.isrc,
        moods: track.moods,
        bpm: track.bpm,
        comment: track.comment,
        media_type: track.media_type,
        explicit_status: track.explicit_status.map(explicit_label),
        movements: track.movements.into_iter().map(movement_wire).collect(),
        groupings: track.groupings,
        works: track.works,
        show_movement: track.show_movement,
        replay_gain: replay_gain_wire(track.replay_gain),
        cover_art_id: track.cover_art,
        duration_ms: duration_ms(track.duration),
        size: track.size,
        bitrate_kbps: track.bitrate_kbps,
        sample_rate: track.sample_rate,
        channels: track.channels,
        bit_depth: track.bit_depth,
        suffix: track.suffix,
        container: track.container,
        codec: track.codec,
        validator: track.validator,
        created_at_ms: to_unix_ms(track.created),
    }
}

/// Convert [`Lyrics`] to [`LyricsWire`].
#[must_use]
pub fn lyrics_wire(lyrics: Lyrics) -> LyricsWire {
    LyricsWire {
        language: lyrics.language,
        description: lyrics.description,
        synced: lyrics.synced,
        lines: lyrics
            .lines
            .into_iter()
            .map(|line| LyricLineWire {
                start_ms: line.start.map(duration_ms),
                text: line.text.to_string(),
                words: line
                    .words
                    .into_iter()
                    .map(|word| WordCueWire {
                        start_ms: duration_ms(word.start),
                        text: word.text.to_string(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// Convert [`Genre`] to [`GenreWire`].
#[must_use]
pub fn genre_wire(genre: Genre) -> GenreWire {
    GenreWire {
        name: genre.name,
        album_count: genre.album_count,
        track_count: genre.track_count,
    }
}

/// Convert [`LibraryRoot`] to [`LibraryRootWire`] without exposing host OS paths.
#[must_use]
pub fn library_root_wire(root: LibraryRoot) -> LibraryRootWire {
    let name = root.path.file_name().map_or_else(
        || root.id.clone(),
        |leaf| leaf.to_string_lossy().into_owned(),
    );
    LibraryRootWire {
        id: root.id,
        folder_id: root.folder_id,
        name,
    }
}

/// Convert [`Folder`] to [`FolderWire`] with normalized forward-slash relative path.
#[must_use]
pub fn folder_wire(folder: Folder, version: u64, offset: usize, limit: usize) -> FolderWire {
    FolderWire {
        id: folder.id,
        root_id: folder.root_id,
        parent_id: folder.parent_id,
        name: folder.name.to_string_lossy().into_owned(),
        relative_path: safe_relative_path(&folder.relative_path),
        version,
        children: page_wire(folder.children, offset, limit, folder_entry_wire),
    }
}

fn credit_wire(credit: Credit) -> CreditWire {
    CreditWire {
        artist_id: credit.artist.id,
        artist_name: credit.artist.name,
        role: credit.role,
        sub_role: credit.sub_role,
        join_phrase: credit.join_phrase,
    }
}

const fn item_date_wire(date: ItemDate) -> ItemDateWire {
    ItemDateWire {
        year: date.year,
        month: date.month,
        day: date.day,
    }
}

fn disc_title_wire(disc: DiscTitle) -> DiscTitleWire {
    DiscTitleWire {
        disc: disc.disc,
        title: disc.title,
        cover_art_id: disc.cover_art,
    }
}

fn movement_wire(movement: Movement) -> MovementWire {
    MovementWire {
        name: movement.name,
        number: movement.number,
        total: movement.total,
    }
}

const fn replay_gain_wire(rg: ReplayGain) -> ReplayGainWire {
    ReplayGainWire {
        track_gain: rg.track_gain,
        track_peak: rg.track_peak,
        album_gain: rg.album_gain,
        album_peak: rg.album_peak,
    }
}

fn folder_entry_wire(entry: FolderEntry) -> FolderEntryWire {
    match entry {
        FolderEntry::Folder { id, name, .. } => FolderEntryWire::Folder {
            id,
            name: name.to_string_lossy().into_owned(),
        },
        FolderEntry::File { name, kind } => {
            let name = name.to_string_lossy().into_owned();
            match kind {
                LibraryFile::Audio { track_id } => FolderEntryWire::Audio { name, track_id },
                LibraryFile::Image => FolderEntryWire::Image { name },
                LibraryFile::Lyrics => FolderEntryWire::Lyrics { name },
            }
        }
    }
}

fn safe_relative_path(path: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        if let Component::Normal(segment) = component {
            parts.push(segment.to_string_lossy().into_owned());
        }
    }
    parts.join("/")
}

const fn compilation_label(source: CompilationSource) -> &'static str {
    match source {
        CompilationSource::Tag => "tag",
        CompilationSource::Derived => "derived",
    }
}

const fn explicit_label(status: ExplicitStatus) -> &'static str {
    match status {
        ExplicitStatus::None => "none",
        ExplicitStatus::Explicit => "explicit",
        ExplicitStatus::Clean => "clean",
    }
}
