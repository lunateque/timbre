//! Tests for legacy HTTP routes (`search2`, `getAlbumList`, `getStarred`) and
//! guard denial rendering in XML/JSON.

use super::fakes::{FakeActivity, FakeCatalog, FakeDirectory};
use super::{Harness, body_text, build_harness, dispatch};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use timbre_edge_subsonic::LISTEN;
use timbre_kernel::http::Method;
use timbre_kernel::signals::DeviceIssued;
use timbre_kernel::{Secret, identity::UserName};

const SESAME_SALT: &str = "c19b2d";
const SESAME_MD5: &str = "26719a1196d2a940705a59634eb18eab";

fn issue_alice(harness: &Harness, dir: &FakeDirectory) -> UserName {
    let alice = dir.add_user("alice", vec![LISTEN]);
    dir.add_device(&alice, "dev-1", None);
    harness.ctx().publish(&DeviceIssued {
        device: "dev-1".to_owned(),
        key_prefix: "pfx-dev-1".to_owned(),
        label: "Legacy".to_owned(),
        user: alice.clone(),
        secret: Secret::new("sesame".to_owned()),
    });
    alice
}

#[test]
fn search2_returns_xml_by_default_and_json_when_requested_and_tolerates_missing_ports() {
    let dir = Arc::new(FakeDirectory::new());
    let catalog = Arc::new(FakeCatalog::sample());
    let activity = Arc::new(FakeActivity::sample());
    let harness = build_harness(
        "routes-search2",
        "",
        Some(Arc::clone(&dir) as _),
        Some(catalog),
        Some(activity),
    );
    issue_alice(&harness, &dir);

    // Default format (omitted `f`) uses registered SubsonicXml -> XML with MD5 token auth.
    let res = dispatch(
        &harness.kernel,
        Method::Get,
        "/rest/search2",
        &[
            ("u", "alice"),
            ("t", SESAME_MD5),
            ("s", SESAME_SALT),
            ("query", "Alpha"),
        ],
    );
    assert_eq!(res.status, 200);
    assert!(
        res.headers
            .iter()
            .any(|(k, v)| k == "content-type" && v == b"application/xml; charset=utf-8")
    );
    let xml = body_text(&res);
    assert!(xml.contains("<searchResult2>"));
    assert!(xml.contains(r#"<artist id="ar-1" name="Alpha &amp; Sons" starred="#));

    // POST on `.view` with f=json and password auth returns JSON searchResult2.
    let json_res = dispatch(
        &harness.kernel,
        Method::Post,
        "/rest/search2.view",
        &[
            ("u", "alice"),
            ("p", "enc:736573616d65"),
            ("f", "json"),
            ("query", "Song"),
            ("songCount", "1"),
            ("songOffset", "1"),
        ],
    );
    assert_eq!(json_res.status, 200);
    let json = body_text(&json_res);
    assert!(json.contains(r#""searchResult2""#));
    assert!(json.contains(r#""Song Two""#));
    assert!(!json.contains(r#""Song One""#));

    // Malformed count -> Subsonic error 10.
    let bad = dispatch(
        &harness.kernel,
        Method::Get,
        "/rest/search2",
        &[("u", "alice"), ("p", "sesame"), ("songCount", "abc")],
    );
    assert!(body_text(&bad).contains(r#"<error code="10""#));

    // Missing Activity still succeeds (without starred timestamps).
    let no_act_dir = Arc::new(FakeDirectory::new());
    let no_act = build_harness(
        "routes-search2-no-act",
        "",
        Some(Arc::clone(&no_act_dir) as _),
        Some(Arc::new(FakeCatalog::sample())),
        None,
    );
    issue_alice(&no_act, &no_act_dir);
    let res = dispatch(
        &no_act.kernel,
        Method::Get,
        "/rest/search2",
        &[("u", "alice"), ("p", "sesame"), ("query", "Alpha")],
    );
    let text = body_text(&res);
    assert!(text.contains(r#"<artist id="ar-1" name="Alpha &amp; Sons"/>"#));

    // Missing Catalog answers code 0 "not available on this server".
    let no_cat_dir = Arc::new(FakeDirectory::new());
    let no_cat = build_harness(
        "routes-search2-no-cat",
        "",
        Some(Arc::clone(&no_cat_dir) as _),
        None,
        None,
    );
    issue_alice(&no_cat, &no_cat_dir);
    let res = dispatch(
        &no_cat.kernel,
        Method::Get,
        "/rest/search2",
        &[("u", "alice"), ("p", "sesame")],
    );
    assert!(
        body_text(&res).contains(r#"<error code="0" message="not available on this server"/>"#)
    );
}

#[test]
fn get_album_list_supports_catalog_activity_pagination_and_missing_ports() {
    let dir = Arc::new(FakeDirectory::new());
    let harness = build_harness(
        "routes-album-list",
        "",
        Some(Arc::clone(&dir) as _),
        Some(Arc::new(FakeCatalog::sample())),
        Some(Arc::new(FakeActivity::sample())),
    );
    issue_alice(&harness, &dir);

    // alphabeticalByName with offset=1 size=1 returns Second Dawn as legacy Child (isDir="true").
    let res = dispatch(
        &harness.kernel,
        Method::Get,
        "/rest/getAlbumList",
        &[
            ("u", "alice"),
            ("p", "sesame"),
            ("type", "alphabeticalByName"),
            ("size", "1"),
            ("offset", "1"),
        ],
    );
    let xml = body_text(&res);
    assert!(xml.contains(r#"<albumList><album id="al-2" isDir="true" title="Second Dawn""#));
    assert!(!xml.contains("First Light") && !xml.contains("Third Echo"));

    // byYear descending (fromYear > toYear).
    let by_year = dispatch(
        &harness.kernel,
        Method::Get,
        "/rest/getAlbumList.view",
        &[
            ("u", "alice"),
            ("p", "sesame"),
            ("type", "byYear"),
            ("fromYear", "2024"),
            ("toYear", "2021"),
        ],
    );
    let by_year_xml = body_text(&by_year);
    let third = by_year_xml.find("Third Echo").expect("Third Echo");
    let second = by_year_xml.find("Second Dawn").expect("Second Dawn");
    assert!(
        third < second,
        "reversed byYear bounds must sort descending"
    );
    assert!(!by_year_xml.contains("First Light"));

    // byGenre filters to matching genre.
    let by_genre = dispatch(
        &harness.kernel,
        Method::Get,
        "/rest/getAlbumList",
        &[
            ("u", "alice"),
            ("p", "sesame"),
            ("type", "byGenre"),
            ("genre", "Jazz"),
        ],
    );
    let by_genre_xml = body_text(&by_genre);
    assert!(by_genre_xml.contains("Second Dawn") && !by_genre_xml.contains("First Light"));

    // Activity-backed frequent list returns al-3 then al-1.
    let frequent = dispatch(
        &harness.kernel,
        Method::Post,
        "/rest/getAlbumList",
        &[("u", "alice"), ("p", "sesame"), ("type", "frequent")],
    );
    let freq_xml = body_text(&frequent);
    assert!(
        freq_xml.find("Third Echo").expect("al-3") < freq_xml.find("First Light").expect("al-1")
    );

    // Missing required params or unknown type -> code 10.
    for query in [
        &[("u", "alice"), ("p", "sesame")][..],
        &[
            ("u", "alice"),
            ("p", "sesame"),
            ("type", "byYear"),
            ("fromYear", "2020"),
        ][..],
        &[("u", "alice"), ("p", "sesame"), ("type", "byGenre")][..],
        &[("u", "alice"), ("p", "sesame"), ("type", "bogus")][..],
    ] {
        let err = dispatch(&harness.kernel, Method::Get, "/rest/getAlbumList", query);
        assert!(body_text(&err).contains(r#"<error code="10""#));
    }
}

#[test]
fn get_album_list_tolerates_missing_activity_and_reports_missing_catalog() {
    // Activity list when Activity is absent returns empty <albumList></albumList>.
    let no_act_dir = Arc::new(FakeDirectory::new());
    let no_act = build_harness(
        "routes-album-list-no-act",
        "",
        Some(Arc::clone(&no_act_dir) as _),
        Some(Arc::new(FakeCatalog::sample())),
        None,
    );
    issue_alice(&no_act, &no_act_dir);
    let empty = dispatch(
        &no_act.kernel,
        Method::Get,
        "/rest/getAlbumList",
        &[("u", "alice"), ("p", "sesame"), ("type", "starred")],
    );
    assert!(body_text(&empty).contains("<albumList></albumList>"));

    // Missing Catalog answers code 0 "not available on this server".
    let no_cat_dir = Arc::new(FakeDirectory::new());
    let no_cat = build_harness(
        "routes-album-list-no-cat",
        "",
        Some(Arc::clone(&no_cat_dir) as _),
        None,
        None,
    );
    issue_alice(&no_cat, &no_cat_dir);
    let res = dispatch(
        &no_cat.kernel,
        Method::Get,
        "/rest/getAlbumList",
        &[("u", "alice"), ("p", "sesame"), ("type", "newest")],
    );
    assert!(
        body_text(&res).contains(r#"<error code="0" message="not available on this server"/>"#)
    );
}

#[test]
fn get_starred_hydrates_entities_and_handles_missing_activity_and_catalog() {
    let dir = Arc::new(FakeDirectory::new());
    let harness = build_harness(
        "routes-starred",
        "",
        Some(Arc::clone(&dir) as _),
        Some(Arc::new(FakeCatalog::sample())),
        Some(Arc::new(FakeActivity::sample())),
    );
    issue_alice(&harness, &dir);

    let res = dispatch(
        &harness.kernel,
        Method::Get,
        "/rest/getStarred.view",
        &[("u", "alice"), ("p", "sesame")],
    );
    let xml = body_text(&res);
    assert!(xml.contains("<starred>"));
    assert!(xml.contains(r#"<artist id="ar-1" name="Alpha &amp; Sons" starred="#));
    assert!(xml.contains(r#"<album id="al-2" isDir="true" title="Second Dawn""#));
    assert!(xml.contains(r#"<song id="tr-1" parent="al-1" isDir="false" title="Song One""#));

    // Missing Activity -> empty <starred></starred>.
    let no_act_dir = Arc::new(FakeDirectory::new());
    let no_act = build_harness(
        "routes-starred-no-act",
        "",
        Some(Arc::clone(&no_act_dir) as _),
        Some(Arc::new(FakeCatalog::sample())),
        None,
    );
    issue_alice(&no_act, &no_act_dir);
    let empty = dispatch(
        &no_act.kernel,
        Method::Post,
        "/rest/getStarred",
        &[("u", "alice"), ("p", "sesame")],
    );
    assert!(body_text(&empty).contains("<starred></starred>"));

    // Missing Catalog -> code 0 "not available on this server".
    let no_cat_dir = Arc::new(FakeDirectory::new());
    let no_cat = build_harness(
        "routes-starred-no-cat",
        "",
        Some(Arc::clone(&no_cat_dir) as _),
        None,
        Some(Arc::new(FakeActivity::sample())),
    );
    issue_alice(&no_cat, &no_cat_dir);
    let err = dispatch(
        &no_cat.kernel,
        Method::Get,
        "/rest/getStarred",
        &[("u", "alice"), ("p", "sesame")],
    );
    assert!(
        body_text(&err).contains(r#"<error code="0" message="not available on this server"/>"#)
    );
}

#[test]
fn guard_denials_render_exact_subsonic_xml_error_codes() {
    let dir = Arc::new(FakeDirectory::new());
    let harness = build_harness(
        "routes-denials",
        "",
        Some(Arc::clone(&dir) as _),
        Some(Arc::new(FakeCatalog::sample())),
        None,
    );
    let alice = issue_alice(&harness, &dir);
    let bob = dir.add_user("bob", Vec::new());
    dir.add_device(&bob, "dev-bob", None);
    harness.ctx().publish(&DeviceIssued {
        device: "dev-bob".to_owned(),
        key_prefix: "pfx-dev-bob".to_owned(),
        label: "NoPerm".to_owned(),
        user: bob,
        secret: Secret::new("sesame".to_owned()),
    });

    // Missing credentials -> 10.
    let missing = dispatch(&harness.kernel, Method::Get, "/rest/search2", &[]);
    assert!(body_text(&missing).contains(r#"<error code="10""#));

    // Conflicting credentials -> 43.
    let conflict = dispatch(
        &harness.kernel,
        Method::Get,
        "/rest/search2",
        &[
            ("u", "alice"),
            ("p", "sesame"),
            ("t", SESAME_MD5),
            ("s", SESAME_SALT),
        ],
    );
    assert!(body_text(&conflict).contains(r#"<error code="43""#));

    // Wrong password -> 40.
    let wrong = dispatch(
        &harness.kernel,
        Method::Get,
        "/rest/search2",
        &[("u", "alice"), ("p", "wrong")],
    );
    assert!(body_text(&wrong).contains(r#"<error code="40""#));

    // Missing subsonic.listen permission -> 50.
    let forbidden = dispatch(
        &harness.kernel,
        Method::Get,
        "/rest/search2",
        &[("u", "bob"), ("p", "sesame")],
    );
    assert!(body_text(&forbidden).contains(r#"<error code="50""#));

    // Expired device -> 40 (never leaks disabled/expired on wire).
    dir.set_device_expiry(&alice, "dev-1", Some(UNIX_EPOCH + Duration::from_secs(1)));
    let expired = dispatch(
        &harness.kernel,
        Method::Get,
        "/rest/search2",
        &[("u", "alice"), ("p", "sesame")],
    );
    assert!(body_text(&expired).contains(r#"<error code="40""#));
}
