# crates/edge/subsonic

## Purpose

Shared OpenSubsonic wire types, JSON serialization, credential extraction,
denial rendering, parameter parsing, RFC 3339 UTC timestamp formatting and
kernel-to-wire conversion helpers used by `subsonic` and `subsonic_legacy`,
including remote provider snapshots rendered as songs under their
`<provider>~<native>` id (`convert_remote`, `ids::parse_track_id`).
Keeping the wire contract here lets both protocol modules stay completely
independent under the star dependency graph while guaranteeing one consistent
error mapping, one `subsonic.listen` permission and one `subsonic.legacy_token`
credential scheme.

## Ports

Defines `SubsonicXml`, an optional port provided by `subsonic_legacy` so any
Subsonic handler or denial renderer can emit spec-compliant XML when the legacy
module is present and fall back cleanly to JSON when it is removed.

## Signals

None.

## Failures

None. Domain failures crossing into Subsonic are mapped to Subsonic wire error
codes (`0`, `10`, `40`-`44`, `50`, `70`) rather than emitted as new failures.
