//! The `--max-bitrate` and `--format` flags of `device issue` and
//! `device update`: the stream profile a device key carries for clients
//! that send no `maxBitRate` or `format` of their own.

use crate::commands::argument;
use crate::log_events::INVALID_ARGUMENT;
use timbre_kernel::directory::{StreamFormat, StreamProfile};
use timbre_kernel::{Ctx, Fallible, log};

/// `--name value` pairs, in order. `None` when a flag is unknown, repeated
/// or has no value.
pub(crate) fn flags<'a>(args: &'a [String], known: &[&str]) -> Option<Vec<(&'a str, &'a str)>> {
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    let mut rest = args.iter();
    while let Some(name) = rest.next() {
        let value = rest.next()?;
        if !known.contains(&name.as_str()) || pairs.iter().any(|(seen, _)| seen == name) {
            return None;
        }
        pairs.push((name, value));
    }
    Some(pairs)
}

pub(crate) fn value<'a>(pairs: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(seen, _)| *seen == name)
        .map(|(_, value)| *value)
}

/// What one flag does to its stored field; `none` is `Clear`.
#[derive(Clone, Copy)]
enum Change<T> {
    Keep,
    Clear,
    Set(T),
}

impl<T> Change<T> {
    fn apply(self, stored: Option<T>) -> Option<T> {
        match self {
            Self::Keep => stored,
            Self::Clear => None,
            Self::Set(value) => Some(value),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Edit {
    max_bitrate_kbps: Change<u32>,
    format: Change<StreamFormat>,
}

impl Edit {
    pub(crate) fn parse(ctx: &Ctx, pairs: &[(&str, &str)]) -> Fallible<Self> {
        let max_bitrate_kbps = match value(pairs, "--max-bitrate") {
            Some(text) => bitrate(ctx, text)?,
            None => Change::Keep,
        };
        let format = match value(pairs, "--format") {
            Some(text) => format(ctx, text)?,
            None => Change::Keep,
        };
        Ok(Self {
            max_bitrate_kbps,
            format,
        })
    }

    pub(crate) fn apply(self, stored: StreamProfile) -> StreamProfile {
        StreamProfile {
            max_bitrate_kbps: self.max_bitrate_kbps.apply(stored.max_bitrate_kbps),
            format: self.format.apply(stored.format),
        }
    }
}

/// The profile as `device list` and the log show it, empty where unset.
pub(crate) fn shown(stream: StreamProfile) -> (String, &'static str) {
    (
        stream
            .max_bitrate_kbps
            .map_or_else(String::new, |kbps| kbps.to_string()),
        stream.format.map_or("", StreamFormat::label),
    )
}

fn bitrate(ctx: &Ctx, text: &str) -> Fallible<Change<u32>> {
    if text == "none" {
        return Ok(Change::Clear);
    }
    if text.bytes().all(|byte| byte.is_ascii_digit())
        && let Ok(kbps) = text.parse::<u32>()
        && StreamProfile::BITRATE_KBPS.contains(&kbps)
    {
        return Ok(Change::Set(kbps));
    }
    log!(ctx, warn, INVALID_ARGUMENT, max_bitrate = text);
    argument("Expected --max-bitrate to be 6 to 1411 kbps, or none.")
}

fn format(ctx: &Ctx, text: &str) -> Fallible<Change<StreamFormat>> {
    if text == "none" {
        return Ok(Change::Clear);
    }
    if let Some(format) = StreamFormat::parse(text) {
        return Ok(Change::Set(format));
    }
    log!(ctx, warn, INVALID_ARGUMENT, format = text);
    argument("Expected --format to be opus, mp3, aac, raw or none.")
}
