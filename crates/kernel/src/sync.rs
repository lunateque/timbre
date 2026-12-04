//! Keyset cursors for multi-page initial bootstrap and incremental delta sync.

/// Cursor passed to `sync_since` and returned as `next_cursor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncCursor {
    /// Initial full-snapshot bootstrap paginating live rows in
    /// `(after_seq, snapshot_seq]`. `snapshot_seq == 0` starts a fresh
    /// bootstrap and anchors `snapshot_seq = latest_seq` on page 1.
    /// Skips tombstones and never triggers `reset_required` merely because
    /// `after_seq < pruned_through_seq`. Once live rows up to `snapshot_seq`
    /// finish, transitions to `Delta(snapshot_seq)` (`>= pruned_through_seq`).
    Bootstrap {
        /// Highest live sequence already returned in this bootstrap.
        after_seq: u64,
        /// Snapshot ceiling anchored on page 1 (`0` before page 1).
        snapshot_seq: u64,
    },
    /// Incremental delta sync returning live upserts and tombstones with
    /// `seq > since`. Triggers `reset_required` when
    /// `since < pruned_through_seq || since > latest_seq`.
    Delta(u64),
}

impl SyncCursor {
    /// Cursor starting a fresh initial bootstrap (`"0"`).
    pub const START: Self = Self::Bootstrap {
        after_seq: 0,
        snapshot_seq: 0,
    };

    /// Lossless wire encoding accepted by [`SyncCursor::parse`].
    #[must_use]
    pub fn encode(self) -> String {
        match self {
            Self::Bootstrap {
                after_seq: 0,
                snapshot_seq: 0,
            }
            | Self::Delta(0) => "0".to_owned(),
            Self::Bootstrap {
                after_seq,
                snapshot_seq,
            } => format!("b:{after_seq}:{snapshot_seq}"),
            Self::Delta(seq) => seq.to_string(),
        }
    }

    /// Parse a wire cursor string produced by [`SyncCursor::encode`].
    ///
    /// Accepts `"0"`, `"<seq>"` (`seq > 0`), or `"b:<after>:<snapshot>"`
    /// (`snapshot > 0 && after <= snapshot`), requiring strict ASCII digits
    /// with no signs, whitespace, or trailing characters.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        if raw == "0" {
            return Some(Self::START);
        }
        if let Some(rest) = raw.strip_prefix("b:") {
            let (after_str, snapshot_str) = rest.split_once(':')?;
            let after_seq = parse_ascii_u64(after_str)?;
            let snapshot_seq = parse_ascii_u64(snapshot_str)?;
            if snapshot_seq == 0 || after_seq > snapshot_seq {
                return None;
            }
            return Some(Self::Bootstrap {
                after_seq,
                snapshot_seq,
            });
        }
        let seq = parse_ascii_u64(raw)?;
        if seq == 0 {
            return None;
        }
        Some(Self::Delta(seq))
    }
}

fn parse_ascii_u64(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::SyncCursor;

    #[test]
    fn encode_and_parse_roundtrip_and_reject_malformed_cursors() {
        assert_eq!(SyncCursor::START.encode(), "0");
        assert_eq!(SyncCursor::Delta(0).encode(), "0");
        assert_eq!(SyncCursor::parse("0"), Some(SyncCursor::START));

        let boot = SyncCursor::Bootstrap {
            after_seq: 42,
            snapshot_seq: 100,
        };
        assert_eq!(boot.encode(), "b:42:100");
        assert_eq!(SyncCursor::parse("b:42:100"), Some(boot));

        let boot_zero_after = SyncCursor::Bootstrap {
            after_seq: 0,
            snapshot_seq: 10,
        };
        assert_eq!(boot_zero_after.encode(), "b:0:10");
        assert_eq!(SyncCursor::parse("b:0:10"), Some(boot_zero_after));

        let boot_equal = SyncCursor::Bootstrap {
            after_seq: 10,
            snapshot_seq: 10,
        };
        assert_eq!(SyncCursor::parse("b:10:10"), Some(boot_equal));

        let delta = SyncCursor::Delta(u64::MAX);
        assert_eq!(SyncCursor::parse(&delta.encode()), Some(delta));

        for bad in [
            "",
            " ",
            "00",
            "+1",
            "-1",
            "1 ",
            " 1",
            "abc",
            "b:",
            "b:0:0",
            "b:5:0",
            "b:6:5",
            "b:+1:5",
            "b:1:+5",
            "b:1:5:9",
            "b:1:5 ",
            "b:1:999999999999999999999999",
            "999999999999999999999999",
        ] {
            assert_eq!(SyncCursor::parse(bad), None, "must reject {bad:?}");
        }
    }
}
