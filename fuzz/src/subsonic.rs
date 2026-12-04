//! Fuzz targets for Subsonic wire parsers (`subsonic_params`) and legacy XML
//! 1.0 serialization and escaping (`subsonic_xml`).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use timbre_edge_subsonic::LEGACY_TOKEN_SCHEME;
use timbre_edge_subsonic::auth::MAX_PASSWORD_BYTES;
use timbre_edge_subsonic::client_info::{MAX_EXPANDED_PROFILES, MAX_INNER_ITEMS};
use timbre_edge_subsonic::fuzzing::{
    WireFormat, decode_enc_password, extract_credential, parse_bool, parse_client_info,
    parse_format_param, to_capabilities,
};
use timbre_edge_subsonic::model::{Envelope, LyricsListWire, Payload};
use timbre_edge_subsonic::model_media::{ChildWire, LyricsLineWire, StructuredLyricsWire};
use timbre_kernel::credential::Credential;
use timbre_kernel::guard::Extraction;
use timbre_kernel::http::{Body, Method, Request};

/// Drive Subsonic credential extraction, `enc:` password decoding, response
/// format parsing and boolean parsing against their documented contracts.
///
/// # Panics
///
/// When credential conflict rules, `enc:` round-trip decoding, format
/// selection, or boolean parsing violate the contract.
pub fn subsonic_params(data: &[u8]) {
    let pairs: Vec<(String, String)> = form_urlencoded::parse(data)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let request = Request {
        method: Method::Get,
        path: "/rest/ping".to_owned(),
        param: None,
        params: Vec::new(),
        query: pairs.clone(),
        headers: Vec::new(),
        peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4533),
        client: IpAddr::V4(Ipv4Addr::LOCALHOST),
        from_trusted_proxy: false,
        body: Body::Empty,
    };

    check_credential_contract(&request, &pairs);

    let text = String::from_utf8_lossy(data);
    check_enc_password(&text);
    check_format(Some(&text));
    check_bool(&text);

    for (key, value) in &pairs {
        if key == "p" {
            check_enc_password(value);
        }
        if key == "f" {
            check_format(Some(value));
        }
        if key == "submission" || key == "public" {
            check_bool(value);
        }
    }
    check_format(None);

    // Any accepted ClientInfo JSON must stay within strict expansion bounds.
    if let Ok(info) = parse_client_info(data) {
        let caps = to_capabilities(&info);
        assert!(caps.direct_play.len() <= MAX_EXPANDED_PROFILES);
        for profile in &caps.direct_play {
            assert!(profile.codecs.len() <= MAX_INNER_ITEMS);
        }
    }
}

/// Drive legacy XML 1.0 attribute/text escaping and full `Envelope` rendering
/// against XML 1.0 well-formedness and character-legality contracts.
///
/// # Panics
///
/// When rendered XML is not valid UTF-8, contains illegal XML 1.0 control
/// characters, leaves `<`, `>`, `&`, `"`, or `'` unescaped in forbidden
/// positions, or loses its root `<subsonic-response>` wrapper.
pub fn subsonic_xml(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    let escaped_attr = timbre_subsonic_legacy::fuzzing::escape_attr(&text);
    assert_valid_xml_1_0_chars(&escaped_attr);
    assert!(
        !escaped_attr.contains(['<', '>', '"', '\'']),
        "escape_attr left forbidden delimiter unescaped"
    );
    assert_only_known_entities(&escaped_attr);

    let escaped_text = timbre_subsonic_legacy::fuzzing::escape_text(&text);
    assert_valid_xml_1_0_chars(&escaped_text);
    assert!(
        !escaped_text.contains(['<', '>']),
        "escape_text left angle bracket unescaped"
    );
    assert_only_known_entities(&escaped_text);

    let mut lines = text.split('\n');
    let first = lines.next().unwrap_or_default().to_owned();
    let second = lines.next().unwrap_or(&first).to_owned();
    let third = lines.next().unwrap_or(&second).to_owned();

    if let Some(err_xml) = render_and_check(&Envelope::err(0, &first)) {
        assert!(err_xml.contains("<error "));
    }

    let song = ChildWire {
        id: first.clone(),
        parent: Some(second.clone()),
        is_dir: false,
        title: first.clone(),
        album: Some(second.clone()),
        artist: Some(third.clone()),
        track: Some(1),
        year: Some(2026),
        genre: Some(first.clone()),
        cover_art: Some(second.clone()),
        size: Some(1234),
        content_type: Some("audio/flac".to_owned()),
        suffix: Some("flac".to_owned()),
        duration: Some(180),
        bit_rate: Some(900),
        disc_number: Some(1),
        created: Some("2026-01-01T00:00:00Z".to_owned()),
        album_id: Some(second.clone()),
        artist_id: Some(third.clone()),
        item_type: Some("music".to_owned()),
        is_video: Some(false),
        comment: Some(first.clone()),
        display_artist: Some(third.clone()),
        ..ChildWire::default()
    };
    if let Some(song_xml) = render_and_check(&Envelope::ok(Payload::Song(Box::new(song)))) {
        assert!(song_xml.contains("<song "));
    }

    let lyrics = LyricsListWire {
        structured_lyrics: vec![StructuredLyricsWire {
            display_artist: second,
            display_title: first,
            lang: "xxx".to_owned(),
            offset: 0,
            synced: true,
            line: vec![LyricsLineWire {
                value: third,
                start: Some(1000),
            }],
        }],
    };
    if let Some(lyrics_xml) = render_and_check(&Envelope::ok(Payload::LyricsList(lyrics))) {
        assert!(lyrics_xml.contains("<lyricsList>"));
    }
}

fn check_credential_contract(request: &Request, pairs: &[(String, String)]) {
    let unique = |key: &str| -> Result<Option<&str>, ()> {
        let mut found: Option<&str> = None;
        for (k, v) in pairs {
            if k == key {
                match found {
                    None => found = Some(v.as_str()),
                    Some(prev) if prev == v.as_str() => {}
                    Some(_) => return Err(()),
                }
            }
        }
        Ok(found)
    };

    let got = extract_credential(request);
    let (Ok(api), Ok(u), Ok(p), Ok(t), Ok(s)) = (
        unique("apiKey"),
        unique("u"),
        unique("p"),
        unique("t"),
        unique("s"),
    ) else {
        assert!(matches!(got, Extraction::Conflict));
        return;
    };

    let conflict = (api.is_some() && (u.is_some() || p.is_some() || t.is_some() || s.is_some()))
        || (p.is_some() && (t.is_some() || s.is_some()));
    if conflict {
        assert!(matches!(got, Extraction::Conflict));
        return;
    }

    if let Some(key) = api {
        if key.is_empty() {
            assert!(matches!(got, Extraction::None));
        } else {
            let Extraction::One(Credential::ApiKey(extracted)) = got else {
                panic!("expected ApiKey extraction");
            };
            assert_eq!(extracted.expose().as_str(), key);
        }
        return;
    }

    if let (Some(user), Some(pass)) = (u, p) {
        if user.is_empty() || pass.is_empty() {
            assert!(matches!(got, Extraction::None));
        } else {
            let Extraction::One(Credential::Password {
                user: got_user,
                secret,
            }) = got
            else {
                panic!("expected Password extraction");
            };
            assert_eq!(got_user, user);
            assert_eq!(secret.expose().as_str(), pass);
        }
        return;
    }

    if let (Some(user), Some(tok), Some(salt)) = (u, t, s) {
        if user.is_empty() || tok.is_empty() || salt.is_empty() {
            assert!(matches!(got, Extraction::None));
        } else {
            let Extraction::One(Credential::Scheme {
                name,
                user: got_user,
                fields,
            }) = got
            else {
                panic!("expected legacy token Scheme extraction");
            };
            assert_eq!(name, LEGACY_TOKEN_SCHEME);
            assert_eq!(got_user, user);
            assert_eq!(fields.len(), 2);
            assert_eq!(fields[0].0, "t");
            assert_eq!(fields[0].1.expose().as_str(), tok);
            assert_eq!(fields[1].0, "s");
            assert_eq!(fields[1].1.expose().as_str(), salt);
        }
        return;
    }

    assert!(matches!(got, Extraction::None));
}

fn check_enc_password(raw: &str) {
    let Some(decoded) = decode_enc_password(raw) else {
        return;
    };
    assert_ne!(decoded, "");
    assert!(decoded.len() <= MAX_PASSWORD_BYTES);
    if !raw.starts_with("enc:") {
        assert_eq!(decoded, raw);
    }
    let mut reencoded = String::from("enc:");
    for byte in decoded.as_bytes() {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        reencoded.push(char::from(HEX[usize::from(byte >> 4)]));
        reencoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    assert_eq!(decode_enc_password(&reencoded), Some(decoded));
}

fn check_format(raw: Option<&str>) {
    let got = parse_format_param(raw);
    let expected = match raw {
        None | Some("") => None,
        Some(v) if v.eq_ignore_ascii_case("json") => Some(WireFormat::Json),
        Some(v) if v.eq_ignore_ascii_case("xml") => Some(WireFormat::Xml),
        Some(_) => Some(WireFormat::Unsupported),
    };
    assert_eq!(got, expected);
}

fn check_bool(raw: &str) {
    let got = parse_bool(raw);
    if raw.eq_ignore_ascii_case("true") || raw == "1" {
        assert_eq!(got, Ok(true));
    } else if raw.eq_ignore_ascii_case("false") || raw == "0" {
        assert_eq!(got, Ok(false));
    } else {
        assert!(got.is_err());
    }
}

fn render_and_check(envelope: &Envelope) -> Option<String> {
    let bytes = match timbre_subsonic_legacy::fuzzing::render_envelope(envelope) {
        Ok(bytes) => bytes,
        Err(err) => {
            assert_eq!(
                err.code(),
                timbre_subsonic_legacy::failures::RESPONSE_TOO_LARGE,
                "unexpected XML render failure: {err:?}"
            );
            return None;
        }
    };
    let xml = String::from_utf8(bytes).expect("rendered XML must be valid UTF-8");
    assert_valid_xml_1_0_chars(&xml);
    assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
    assert!(xml.ends_with("</subsonic-response>"));
    assert_only_known_entities(&xml);
    assert_well_formed_delimiters(&xml);
    Some(xml)
}

fn assert_valid_xml_1_0_chars(text: &str) {
    for ch in text.chars() {
        let code = u32::from(ch);
        let allowed = matches!(
            code,
            0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10_FFFF
        );
        assert!(allowed, "illegal XML 1.0 character U+{code:04X}");
    }
}

fn assert_only_known_entities(text: &str) {
    for (idx, _) in text.match_indices('&') {
        let tail = &text[idx..];
        let known = tail.starts_with("&amp;")
            || tail.starts_with("&lt;")
            || tail.starts_with("&gt;")
            || tail.starts_with("&quot;")
            || tail.starts_with("&apos;");
        assert!(known, "unescaped ampersand in XML output");
    }
}

fn assert_well_formed_delimiters(xml: &str) {
    let mut in_tag = false;
    let mut in_quote = false;
    for byte in xml.bytes() {
        match byte {
            b'"' if in_tag => in_quote = !in_quote,
            b'<' if !in_quote => {
                assert!(!in_tag, "nested '<' inside tag");
                in_tag = true;
            }
            b'>' if !in_quote => {
                assert!(in_tag, "stray '>' outside tag");
                in_tag = false;
            }
            _ => {}
        }
    }
    assert!(!in_tag, "unclosed XML tag");
    assert!(!in_quote, "unclosed XML attribute quote");
}
