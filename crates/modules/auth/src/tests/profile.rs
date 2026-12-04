//! The stream profile a device key carries: set at issue, changed and
//! cleared by `device update`, kept across a reissue, and read back through
//! the directory for the device whose key was presented.

use super::Fixture;
use timbre_kernel::directory::{Directory, StreamFormat, StreamProfile};
use timbre_kernel::failures::USAGE;
use timbre_kernel::media::TargetCodec;

fn profile(auth: &Fixture, device: &str) -> StreamProfile {
    let directory = auth.ctx().ports().get::<dyn Directory>().unwrap();
    directory
        .device(auth.ctx(), device)
        .unwrap()
        .unwrap()
        .stream
}

#[test]
fn a_profile_follows_issue_update_and_reissue_to_the_presenting_device() {
    let auth = Fixture::new();
    auth.run("user add alice").unwrap();
    let secret = auth.issue("device issue alice phone --max-bitrate 96 --format ogg");
    let id = auth.last_device();
    assert_eq!(auth.identity(&secret).device.as_deref(), Some(id.as_str()));
    let opus = StreamProfile {
        max_bitrate_kbps: Some(96),
        format: Some(StreamFormat::Transcode(TargetCodec::Opus)),
    };
    assert_eq!(profile(&auth, &id), opus);

    auth.run(&format!("device update {id} --format none"))
        .unwrap();
    let capped = StreamProfile {
        max_bitrate_kbps: Some(96),
        format: None,
    };
    assert_eq!(profile(&auth, &id), capped);

    auth.run(&format!(
        "device update {id} --max-bitrate none --format raw"
    ))
    .unwrap();
    let raw = StreamProfile {
        max_bitrate_kbps: None,
        format: Some(StreamFormat::Raw),
    };
    assert_eq!(profile(&auth, &id), raw);

    auth.issue(&format!("device reissue {id}"));
    assert_eq!(profile(&auth, &id), raw);

    let prior = auth.output.text().len();
    auth.run("device list alice").unwrap();
    let listing = auth.output.text()[prior..].to_owned();
    assert!(listing.contains("max_bitrate=  format=raw"), "{listing}");
}

#[test]
fn a_profile_flag_it_cannot_read_changes_nothing() {
    let auth = Fixture::new();
    auth.run("user add alice").unwrap();
    auth.issue("device issue alice phone --max-bitrate 128");
    let id = auth.last_device();
    for line in [
        "device issue alice tablet --format flac".to_owned(),
        "device issue alice tablet --max-bitrate 1412".to_owned(),
        "device update".to_owned(),
        format!("device update {id}"),
        format!("device update {id} --max-bitrate 5"),
        format!("device update {id} --max-bitrate fast"),
        format!("device update {id} --format"),
        format!("device update {id} --format mp3 --format aac"),
        format!("device update {id} --expires 3"),
    ] {
        assert_eq!(auth.run(&line).unwrap_err().code(), USAGE, "`{line}`");
    }
    assert_eq!(
        profile(&auth, &id),
        StreamProfile {
            max_bitrate_kbps: Some(128),
            format: None,
        }
    );
    assert_eq!(auth.dump("SELECT count(*) FROM auth_devices"), vec!["1"]);
}
