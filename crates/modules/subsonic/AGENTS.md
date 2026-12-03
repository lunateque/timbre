# crates/modules/subsonic

## Purpose

Modern OpenSubsonic API adapter exposing Timbre's domain ports (`Catalog`,
`Artwork`, `Folders`, `Directory`, `Activity`, `Playlists`, `Media`) over
`/rest/<method>` and `/rest/<method>.view` (`GET`, `POST`, plus `HEAD` for
media endpoints). Owns no persistent data: every response is translated on
the fly from ports and rendered through `edge/subsonic` (JSON directly, or
XML via the optional `SubsonicXml` port when `subsonic_legacy` is present).

## Ports

Consumes `Catalog`, `Artwork`, `Folders`, `Directory`, `Activity`, `Playlists`,
`Media`, and optional `SubsonicXml`. Tolerates any absent port per the phase 1
tolerance table.

## Signals

None.

## Failures

- `subsonic.not_configured`: the module was invoked before startup configuration ran.
- `subsonic.media_io`: reading a cached artwork file failed or exceeded the size cap.
