//! Algorithm-agnostic ASN.1 DER X.509 certificate validity parser.
//!
//! Reads only `TBSCertificate.validity` (`notBefore`, `notAfter`) without
//! assuming RSA or ECDSA keys, so certificate validation and ACME renewal work
//! unchanged across ECDSA, Ed25519, RSA and future post-quantum certificates.

use crate::failures::TlsFailure;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use timbre_kernel::Fallible;

/// ASN.1 DER universal/context tags inspected in `TBSCertificate`.
const TAG_INTEGER: u8 = 0x02;
const TAG_BIT_STRING: u8 = 0x03;
const TAG_UTC_TIME: u8 = 0x17;
const TAG_GENERALIZED_TIME: u8 = 0x18;
const TAG_SEQUENCE: u8 = 0x30;
const TAG_CTX_VERSION: u8 = 0xA0;

/// Validity window parsed from an X.509 certificate's DER encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CertValidity {
    /// Start of the certificate's validity period (`notBefore`).
    pub not_before: SystemTime,
    /// End of the certificate's validity period (`notAfter`).
    pub not_after: SystemTime,
}

impl CertValidity {
    /// Remaining lifetime until `not_after` relative to `now`, or `Duration::ZERO`
    /// if already expired.
    #[must_use]
    pub fn remaining(&self, now: SystemTime) -> Duration {
        self.not_after.duration_since(now).unwrap_or(Duration::ZERO)
    }
}

/// Parse `notBefore` and `notAfter` from a DER-encoded X.509 certificate.
///
/// # Errors
/// Returns `tls.cert_invalid` if the DER encoding or timestamps are malformed.
pub fn parse_validity(cert_der: &[u8]) -> Fallible<CertValidity> {
    let (cert_body, rest) = read_tlv(cert_der, TAG_SEQUENCE)?;
    if !rest.is_empty() {
        return Err(cert_err("trailing bytes after X.509 certificate"));
    }
    let (tbs, cert_rest) = read_tlv(cert_body, TAG_SEQUENCE)?;
    // Validate remaining top-level Certificate fields: signatureAlgorithm + signatureValue.
    let (_, cert_rest) = read_tlv(cert_rest, TAG_SEQUENCE)?;
    let (sig_bits, cert_rest) = read_tlv(cert_rest, TAG_BIT_STRING)?;
    if !cert_rest.is_empty() || sig_bits.is_empty() {
        return Err(cert_err("malformed X.509 outer Certificate structure"));
    }
    let mut cursor = tbs;
    // Optional explicit [0] version tag (absent on v1 certificates).
    if cursor.first().copied() == Some(TAG_CTX_VERSION) {
        let (_, after) = read_tlv(cursor, TAG_CTX_VERSION)?;
        cursor = after;
    }
    // serialNumber (INTEGER)
    let (_, after) = read_tlv(cursor, TAG_INTEGER)?;
    // signature (AlgorithmIdentifier SEQUENCE)
    let (_, after) = read_tlv(after, TAG_SEQUENCE)?;
    // issuer (Name SEQUENCE)
    let (_, after) = read_tlv(after, TAG_SEQUENCE)?;
    // validity (SEQUENCE { notBefore Time, notAfter Time })
    let (validity, after) = read_tlv(after, TAG_SEQUENCE)?;
    // subject (Name SEQUENCE) and subjectPublicKeyInfo (SEQUENCE)
    let (_, after) = read_tlv(after, TAG_SEQUENCE)?;
    let (_, _extensions) = read_tlv(after, TAG_SEQUENCE)?;

    let (not_before, rest) = read_time(validity)?;
    let (not_after, rest) = read_time(rest)?;
    if !rest.is_empty() {
        return Err(cert_err("trailing bytes inside X.509 Validity"));
    }
    if not_after < not_before {
        return Err(cert_err("certificate notAfter precedes notBefore"));
    }
    Ok(CertValidity {
        not_before,
        not_after,
    })
}

fn read_tlv(input: &[u8], expected_tag: u8) -> Fallible<(&[u8], &[u8])> {
    let (&tag, after_tag) = input
        .split_first()
        .ok_or_else(|| cert_err("unexpected end of DER input"))?;
    if tag != expected_tag {
        return Err(cert_err("unexpected ASN.1 tag"));
    }
    let (len, content_and_rest) = read_der_length(after_tag)?;
    let Some((content, rest)) = content_and_rest.split_at_checked(len) else {
        return Err(cert_err("DER length exceeds remaining bytes"));
    };
    Ok((content, rest))
}

fn read_der_length(input: &[u8]) -> Fallible<(usize, &[u8])> {
    let (&first, rest) = input
        .split_first()
        .ok_or_else(|| cert_err("truncated DER length"))?;
    if first & 0x80 == 0 {
        return Ok((usize::from(first), rest));
    }
    let count = usize::from(first & 0x7F);
    // Reject indefinite length (0) and lengths wider than 4 bytes (>4 GiB).
    if count == 0 || count > 4 {
        return Err(cert_err("unsupported DER length encoding"));
    }
    let Some((len_bytes, tail)) = rest.split_at_checked(count) else {
        return Err(cert_err("truncated multi-byte DER length"));
    };
    if len_bytes.first().copied() == Some(0) {
        return Err(cert_err("non-minimal DER length encoding"));
    }
    let mut len: usize = 0;
    for &byte in len_bytes {
        len = (len << 8) | usize::from(byte);
    }
    if len < 128 {
        return Err(cert_err("non-canonical long-form DER length"));
    }
    Ok((len, tail))
}

fn read_time(input: &[u8]) -> Fallible<(SystemTime, &[u8])> {
    let tag = input
        .first()
        .copied()
        .ok_or_else(|| cert_err("missing X.509 Time element"))?;
    match tag {
        TAG_UTC_TIME => {
            let (raw, rest) = read_tlv(input, TAG_UTC_TIME)?;
            Ok((parse_utc_time(raw)?, rest))
        }
        TAG_GENERALIZED_TIME => {
            let (raw, rest) = read_tlv(input, TAG_GENERALIZED_TIME)?;
            Ok((parse_generalized_time(raw)?, rest))
        }
        _ => Err(cert_err("unsupported X.509 Time tag")),
    }
}

/// Parse RFC 5280 section 4.1.2.5.1 `UTCTime` (`YYMMDDHHMMSSZ`).
fn parse_utc_time(raw: &[u8]) -> Fallible<SystemTime> {
    if raw.len() != 13 || raw.last().copied() != Some(b'Z') {
        return Err(cert_err("malformed UTCTime"));
    }
    let yy = parse_digits(raw.get(0..2))?;
    let year = if yy >= 50 { 1900 + yy } else { 2000 + yy };
    let month = parse_digits(raw.get(2..4))?;
    let day = parse_digits(raw.get(4..6))?;
    let hour = parse_digits(raw.get(6..8))?;
    let minute = parse_digits(raw.get(8..10))?;
    let second = parse_digits(raw.get(10..12))?;
    civil_to_system_time(year, month, day, hour, minute, second)
}

/// Parse RFC 5280 section 4.1.2.5.2 `GeneralizedTime` (`YYYYMMDDHHMMSSZ`).
/// RFC 5280 requires years before 2050 to use `UTCTime`, which also keeps all
/// accepted timestamps inside both Windows and Unix `SystemTime` ranges.
fn parse_generalized_time(raw: &[u8]) -> Fallible<SystemTime> {
    if raw.len() != 15 || raw.last().copied() != Some(b'Z') {
        return Err(cert_err("malformed GeneralizedTime"));
    }
    let year = parse_digits(raw.get(0..4))?;
    if year < 2050 {
        return Err(cert_err("GeneralizedTime year must be 2050 or later"));
    }
    let month = parse_digits(raw.get(4..6))?;
    let day = parse_digits(raw.get(6..8))?;
    let hour = parse_digits(raw.get(8..10))?;
    let minute = parse_digits(raw.get(10..12))?;
    let second = parse_digits(raw.get(12..14))?;
    civil_to_system_time(year, month, day, hour, minute, second)
}

fn parse_digits(slice: Option<&[u8]>) -> Fallible<u32> {
    let bytes = slice.ok_or_else(|| cert_err("truncated timestamp"))?;
    let mut acc: u32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return Err(cert_err("non-digit in X.509 timestamp"));
        }
        acc = acc * 10 + u32::from(b - b'0');
    }
    Ok(acc)
}

fn civil_to_system_time(
    year: u32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> Fallible<SystemTime> {
    if !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return Err(cert_err("out-of-range X.509 timestamp component"));
    }
    let max_day = days_in_month(year, month);
    if day == 0 || day > max_day {
        return Err(cert_err("invalid calendar day in X.509 timestamp"));
    }
    let days = days_from_civil(i64::from(year), month, day);
    let secs = days
        .checked_mul(86_400)
        .and_then(|d| {
            d.checked_add(i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second))
        })
        .ok_or_else(|| cert_err("X.509 timestamp overflow"))?;
    if secs >= 0 {
        let pos = u64::try_from(secs).map_err(|_| cert_err("X.509 timestamp overflow"))?;
        UNIX_EPOCH
            .checked_add(Duration::from_secs(pos))
            .ok_or_else(|| cert_err("X.509 timestamp outside platform range"))
    } else {
        let neg = secs.unsigned_abs();
        UNIX_EPOCH
            .checked_sub(Duration::from_secs(neg))
            .ok_or_else(|| cert_err("X.509 timestamp before platform epoch"))
    }
}

const fn is_leap(year: u32) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

const fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Howard Hinnant's proleptic Gregorian algorithm converting `(year, month, day)`
/// to days since 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn cert_err(reason: &str) -> Box<dyn timbre_kernel::Failure> {
    TlsFailure::CertInvalid {
        reason: reason.to_owned(),
    }
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let len = body.len();
        if len < 128 {
            out.push(u8::try_from(len).expect("len < 128"));
        } else if len < 256 {
            out.push(0x81);
            out.push(u8::try_from(len).expect("len < 256"));
        } else {
            out.push(0x82);
            let bytes = u16::try_from(len).expect("len < 65536").to_be_bytes();
            out.extend_from_slice(&bytes);
        }
        out.extend_from_slice(body);
        out
    }

    fn build_min_cert(not_before: (u8, &[u8]), not_after: (u8, &[u8])) -> Vec<u8> {
        let mut tbs = Vec::new();
        tbs.extend(wrap(TAG_CTX_VERSION, &wrap(TAG_INTEGER, &[2])));
        tbs.extend(wrap(TAG_INTEGER, &[1]));
        tbs.extend(wrap(TAG_SEQUENCE, &[]));
        tbs.extend(wrap(TAG_SEQUENCE, &[]));
        let mut val = Vec::new();
        val.extend(wrap(not_before.0, not_before.1));
        val.extend(wrap(not_after.0, not_after.1));
        tbs.extend(wrap(TAG_SEQUENCE, &val));
        tbs.extend(wrap(TAG_SEQUENCE, &[])); // subject
        tbs.extend(wrap(TAG_SEQUENCE, &[])); // subjectPublicKeyInfo
        let mut cert = Vec::new();
        cert.extend(wrap(TAG_SEQUENCE, &tbs));
        cert.extend(wrap(TAG_SEQUENCE, &[]));
        cert.extend(wrap(TAG_BIT_STRING, &[0]));
        wrap(TAG_SEQUENCE, &cert)
    }

    #[test]
    fn parses_utctime_and_generalized_time_and_rejects_malformed_der() {
        use crate::failures::CERT_INVALID;
        let der = build_min_cert(
            (TAG_UTC_TIME, b"260101000000Z"),
            (TAG_GENERALIZED_TIME, b"20500228235959Z"),
        );
        let validity = parse_validity(&der).expect("valid cert");
        assert_eq!(
            validity
                .not_before
                .duration_since(UNIX_EPOCH)
                .expect("post-epoch")
                .as_secs(),
            1_767_225_600
        );
        assert_eq!(
            validity
                .not_after
                .duration_since(UNIX_EPOCH)
                .expect("post-epoch")
                .as_secs(),
            2_529_705_599
        );

        let pre_2050 = build_min_cert(
            (TAG_GENERALIZED_TIME, b"20260101000000Z"),
            (TAG_GENERALIZED_TIME, b"20550101000000Z"),
        );
        assert_eq!(parse_validity(&pre_2050).unwrap_err().code(), CERT_INVALID);

        // Inverted validity fails.
        let inverted = build_min_cert(
            (TAG_UTC_TIME, b"270101000000Z"),
            (TAG_UTC_TIME, b"260101000000Z"),
        );
        assert_eq!(parse_validity(&inverted).unwrap_err().code(), CERT_INVALID);

        // Non-leap Feb 29 fails.
        let bad_leap = build_min_cert(
            (TAG_UTC_TIME, b"250229000000Z"),
            (TAG_UTC_TIME, b"260101000000Z"),
        );
        assert_eq!(parse_validity(&bad_leap).unwrap_err().code(), CERT_INVALID);

        // Trailing garbage fails.
        let mut trailing = der;
        trailing.push(0x00);
        assert_eq!(parse_validity(&trailing).unwrap_err().code(), CERT_INVALID);
    }
}
