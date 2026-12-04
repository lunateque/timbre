//! A device key's stream profile and the `[subsonic]` default reach `stream`
//! through both credential kinds, under whatever the client sends itself.

#![expect(
    clippy::unwrap_used,
    reason = "a stack that cannot answer must fail the test"
)]

use crate::harness::{FullStack, hex_encode};
use timbre_edge_subsonic::SubsonicXml;
use timbre_kernel::Ctx;
use timbre_kernel::catalog::Catalog;
use timbre_kernel::directory::Directory;
use timbre_kernel::http::Method;
use timbre_kernel::media::Media;

fn served(stack: &FullStack, auth: &[(&str, &str)], track: &str, extra: &[(&str, &str)]) -> String {
    let mut query = vec![("id", track), ("c", "profile-test")];
    query.extend_from_slice(auth);
    query.extend_from_slice(extra);
    let resp = stack.send_raw(Method::Get, "/rest/stream", &query, &[], Vec::new());
    assert_eq!(resp.status, 200, "{query:?}");
    String::from_utf8(resp.header("content-type").unwrap().to_vec()).unwrap()
}

#[test]
fn device_and_server_stream_defaults_reach_api_key_and_token_clients() {
    let stack = FullStack::with_config("profile", "[subsonic]\ndefault_format = \"mp3\"\n");
    let ctx = Ctx::root(&stack.kernel);
    let complete = stack.has_route(Method::Get, "/rest/stream")
        && ctx.ports().get::<dyn Media>().is_some()
        && ctx.ports().get::<dyn Catalog>().is_some()
        && ctx.ports().get::<dyn SubsonicXml>().is_some()
        && ctx.ports().get::<dyn Directory>().is_some();
    let Some(phone) = stack.api_key.clone().filter(|_| complete) else {
        return;
    };
    let s3 = stack.authed_json("/rest/search3", &[("query", "")]);
    let track = s3["subsonic-response"]["searchResult3"]["song"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let car = stack
        .command("device issue alice car --max-bitrate 64 --format opus")
        .unwrap();
    let salt = "c0ffee";
    let token =
        hex_encode(timbre_edge_crypto::md5_pair(car.as_bytes(), salt.as_bytes()).as_bytes());
    let car_auth = [("u", "alice"), ("t", token.as_str()), ("s", salt)];
    let phone_auth = [("apiKey", phone.as_str())];

    assert_eq!(served(&stack, &phone_auth, &track, &[]), "audio/mpeg");
    assert_eq!(served(&stack, &car_auth, &track, &[]), "audio/ogg");
    assert_eq!(
        served(&stack, &car_auth, &track, &[("format", "aac")]),
        "audio/aac"
    );
    assert_eq!(
        served(&stack, &phone_auth, &track, &[("format", "raw")]),
        "audio/flac"
    );

    let directory = ctx.ports().get::<dyn Directory>().unwrap();
    let alice = timbre_kernel::identity::UserName::normalize("alice").unwrap();
    let page = timbre_kernel::PageRequest {
        limit: 10,
        cursor: None,
    };
    let devices = directory.devices(&ctx, &alice, page).unwrap().items;
    let phone_id = &devices.iter().find(|d| d.label == "phone").unwrap().id;
    stack.command(&format!("device update {phone_id} --format raw"));
    assert_eq!(served(&stack, &phone_auth, &track, &[]), "audio/flac");
}
