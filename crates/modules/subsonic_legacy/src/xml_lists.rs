//! XML rendering for browsing, directory, index, starred, and search wrappers.

use crate::xml::XmlWriter;
use crate::xml_items;
use timbre_edge_subsonic::model::{
    AlbumInfoWire, ArtistInfo2Wire, ArtistsWire, DirectoryWire, GenresWire, IndexesWire,
    MusicFoldersWire, SearchResult2Wire, SearchResult3Wire, SongsWire, Starred2Wire,
    StarredLegacyWire,
};

pub(crate) fn write_music_folders(
    w: &mut XmlWriter,
    MusicFoldersWire { music_folder }: &MusicFoldersWire,
) {
    w.start("musicFolders");
    w.open();
    for folder in music_folder {
        w.start("musicFolder");
        w.attr_num("id", folder.id);
        w.attr("name", &folder.name);
        w.empty();
    }
    w.end("musicFolders");
}

pub(crate) fn write_indexes(w: &mut XmlWriter, indexes: &IndexesWire) {
    let IndexesWire {
        last_modified,
        ignored_articles,
        index,
    } = indexes;
    w.start("indexes");
    w.attr_num("lastModified", *last_modified);
    w.attr("ignoredArticles", ignored_articles);
    w.open();
    for group in index {
        w.start("index");
        w.attr("name", &group.name);
        w.open();
        for artist in &group.artist {
            xml_items::write_index_artist(w, artist);
        }
        w.end("index");
    }
    w.end("indexes");
}

pub(crate) fn write_directory(w: &mut XmlWriter, dir: &DirectoryWire) {
    let DirectoryWire {
        id,
        parent,
        name,
        child,
    } = dir;
    w.start("directory");
    w.attr("id", id);
    w.attr_opt("parent", parent.as_deref());
    w.attr("name", name);
    w.open();
    for item in child {
        xml_items::write_child(w, "child", item);
    }
    w.end("directory");
}

pub(crate) fn write_genres(w: &mut XmlWriter, GenresWire { genre }: &GenresWire) {
    w.start("genres");
    w.open();
    for item in genre {
        w.start("genre");
        w.attr_num("songCount", item.song_count);
        w.attr_num("albumCount", item.album_count);
        w.open();
        w.text(&item.value);
        w.end("genre");
    }
    w.end("genres");
}

pub(crate) fn write_artists(w: &mut XmlWriter, artists: &ArtistsWire) {
    let ArtistsWire {
        ignored_articles,
        index,
    } = artists;
    w.start("artists");
    w.attr("ignoredArticles", ignored_articles);
    w.open();
    for group in index {
        w.start("index");
        w.attr("name", &group.name);
        w.open();
        for artist in &group.artist {
            xml_items::write_artist_id3(w, "artist", artist);
        }
        w.end("index");
    }
    w.end("artists");
}

pub(crate) fn write_artist_info(w: &mut XmlWriter, element: &str, info: &ArtistInfo2Wire) {
    let ArtistInfo2Wire {
        music_brainz_id,
        similar_artist,
    } = info;
    w.start(element);
    w.open();
    if let Some(mbid) = music_brainz_id {
        w.text_elem("musicBrainzId", mbid);
    }
    for artist in similar_artist {
        xml_items::write_artist_id3(w, "similarArtist", artist);
    }
    w.end(element);
}

pub(crate) fn write_album_info(
    w: &mut XmlWriter,
    AlbumInfoWire { music_brainz_id }: &AlbumInfoWire,
) {
    w.start("albumInfo");
    w.open();
    if let Some(mbid) = music_brainz_id {
        w.text_elem("musicBrainzId", mbid);
    }
    w.end("albumInfo");
}

pub(crate) fn write_songs(w: &mut XmlWriter, tag: &str, SongsWire { song }: &SongsWire) {
    w.start(tag);
    w.open();
    for item in song {
        xml_items::write_child(w, "song", item);
    }
    w.end(tag);
}

pub(crate) fn write_starred2(
    w: &mut XmlWriter,
    Starred2Wire {
        artist,
        album,
        song,
    }: &Starred2Wire,
) {
    w.start("starred2");
    w.open();
    for item in artist {
        xml_items::write_artist_id3(w, "artist", item);
    }
    for item in album {
        xml_items::write_album_id3(w, "album", item);
    }
    for item in song {
        xml_items::write_child(w, "song", item);
    }
    w.end("starred2");
}

pub(crate) fn write_starred_legacy(
    w: &mut XmlWriter,
    StarredLegacyWire {
        artist,
        album,
        song,
    }: &StarredLegacyWire,
) {
    w.start("starred");
    w.open();
    for item in artist {
        xml_items::write_index_artist(w, item);
    }
    for item in album {
        xml_items::write_child(w, "album", item);
    }
    for item in song {
        xml_items::write_child(w, "song", item);
    }
    w.end("starred");
}

pub(crate) fn write_search_result3(
    w: &mut XmlWriter,
    SearchResult3Wire {
        artist,
        album,
        song,
    }: &SearchResult3Wire,
) {
    w.start("searchResult3");
    w.open();
    for item in artist {
        xml_items::write_artist_id3(w, "artist", item);
    }
    for item in album {
        xml_items::write_album_id3(w, "album", item);
    }
    for item in song {
        xml_items::write_child(w, "song", item);
    }
    w.end("searchResult3");
}

pub(crate) fn write_search_result2(
    w: &mut XmlWriter,
    SearchResult2Wire {
        artist,
        album,
        song,
    }: &SearchResult2Wire,
) {
    w.start("searchResult2");
    w.open();
    for item in artist {
        xml_items::write_index_artist(w, item);
    }
    for item in album {
        xml_items::write_child(w, "album", item);
    }
    for item in song {
        xml_items::write_child(w, "song", item);
    }
    w.end("searchResult2");
}
