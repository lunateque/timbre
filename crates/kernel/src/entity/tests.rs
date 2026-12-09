use super::*;

#[test]
fn provider_id_rejects_reserved_and_invalid_names() {
    assert!(ProviderId::parse("sc").is_ok());
    assert!(ProviderId::parse("ytm").is_ok());
    assert!(ProviderId::parse("sub_2").is_ok());
    for bad in [
        "",
        "pa",
        "local",
        "kernel",
        "timbre",
        "xtask",
        "YT",
        "1abc",
        "a-b",
        "a~b",
        "abcdefghijklmnopq",
    ] {
        assert_eq!(
            ProviderId::parse(bad),
            Err(InvalidEntityRef::InvalidProvider),
            "must reject {bad:?}"
        );
    }
}

#[test]
fn entity_ref_round_trips_local_and_remote_wire_forms() {
    let local = EntityRef::parse_wire(EntityKind::Track, "36732").expect("local track");
    assert!(local.is_local());
    assert_eq!(local.encode_wire(), "36732");

    let remote =
        EntityRef::parse_wire(EntityKind::Track, "sp~4uLU6hMCjMI75M1A2tKUQC").expect("remote");
    assert!(!remote.is_local());
    assert_eq!(remote.source.as_str(), "sp");
    assert_eq!(remote.native.as_str(), "4uLU6hMCjMI75M1A2tKUQC");
    assert_eq!(remote.encode_wire(), "sp~4uLU6hMCjMI75M1A2tKUQC");

    for bad in [
        "",
        ".",
        "..",
        "pa~1234",
        "local~123",
        "sp~",
        "sp~..",
        "sp~a/b",
        "sp~a~b",
        "sp~a b",
        "tr\n1",
    ] {
        assert!(
            EntityRef::parse_wire(EntityKind::Track, bad).is_err(),
            "must reject {bad:?}"
        );
    }
}

#[test]
fn delivery_rank_prefers_local_bytes_over_remote_timed_and_drm() {
    assert!(Delivery::Bytes.rank(true) > Delivery::Bytes.rank(false));
    assert!(Delivery::Bytes.rank(false) > Delivery::Timed.rank(false));
    assert!(Delivery::Timed.rank(false) > Delivery::ClientDrm.rank(false));
    assert!(LinkOrigin::Isrc.is_strong());
    assert!(!LinkOrigin::Suggested.is_strong());
}
