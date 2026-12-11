//! When each `(user, provider)` pair is mirrored next: right away when first
//! seen, then every interval plus a per-pair spread, and after failures with
//! a doubling delay that never exceeds the interval.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

/// The first retry after a failed pass.
const FIRST_RETRY: Duration = Duration::from_secs(60);

/// One user's account on one provider.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct PairKey {
    pub(crate) user: String,
    pub(crate) provider: String,
}

struct Slot {
    due: Instant,
    failures: u32,
}

#[derive(Default)]
pub(crate) struct Schedule {
    slots: HashMap<PairKey, Slot>,
}

impl Schedule {
    /// The pairs among `present` due at `now`, earliest first. A pair seen
    /// for the first time is due at once; a pair no longer present is
    /// forgotten, so relinking starts over.
    pub(crate) fn due(&mut self, present: &[PairKey], now: Instant) -> Vec<PairKey> {
        self.slots.retain(|key, _| present.contains(key));
        let mut due: Vec<(Instant, PairKey)> = Vec::new();
        for key in present {
            let slot = self.slots.entry(key.clone()).or_insert(Slot {
                due: now,
                failures: 0,
            });
            if slot.due <= now {
                due.push((slot.due, key.clone()));
            }
        }
        due.sort();
        due.into_iter().map(|(_, key)| key).collect()
    }

    pub(crate) fn succeeded(&mut self, key: &PairKey, now: Instant, interval: Duration) {
        self.slots.insert(
            key.clone(),
            Slot {
                due: now + interval + spread(key, interval),
                failures: 0,
            },
        );
    }

    /// Record a failed pass; returns the failures in a row and the delay
    /// before the next attempt.
    pub(crate) fn failed(
        &mut self,
        key: &PairKey,
        now: Instant,
        interval: Duration,
    ) -> (u32, Duration) {
        let failures = self
            .slots
            .get(key)
            .map_or(0, |slot| slot.failures)
            .saturating_add(1);
        let doubled = FIRST_RETRY.saturating_mul(1_u32 << failures.saturating_sub(1).min(16));
        let delay = doubled.min(interval) + spread(key, FIRST_RETRY);
        self.slots.insert(
            key.clone(),
            Slot {
                due: now + delay,
                failures,
            },
        );
        (failures, delay)
    }
}

/// A stable per-pair share of a tenth of `span`, so pairs first seen together
/// drift apart instead of hitting the providers in one burst every interval.
fn spread(key: &PairKey, span: Duration) -> Duration {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    let tenth = span / 10;
    let millis = u64::try_from(tenth.as_millis()).unwrap_or(u64::MAX);
    if millis == 0 {
        return Duration::ZERO;
    }
    Duration::from_millis(hasher.finish() % millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_secs(3_600);
    const NONE: Vec<PairKey> = Vec::new();

    fn key(user: &str) -> PairKey {
        PairKey {
            user: user.to_owned(),
            provider: "alpha".to_owned(),
        }
    }

    #[test]
    fn a_new_pair_is_due_at_once_and_not_again_until_its_interval_passed() {
        let mut schedule = Schedule::default();
        let start = Instant::now();
        let present = [key("alice")];
        assert_eq!(schedule.due(&present, start), vec![key("alice")]);
        schedule.succeeded(&key("alice"), start, HOUR);
        assert_eq!(schedule.due(&present, start + HOUR / 2), NONE);
        assert_eq!(
            schedule.due(&present, start + Duration::from_secs(3_599)),
            NONE
        );
        assert_eq!(
            schedule.due(&present, start + HOUR + HOUR / 10),
            vec![key("alice")]
        );
    }

    #[test]
    fn failures_back_off_by_doubling_up_to_the_interval() {
        let mut schedule = Schedule::default();
        let start = Instant::now();
        let alice = key("alice");
        let jitter = spread(&alice, FIRST_RETRY);
        let delays: Vec<Duration> = (0..9)
            .map(|_| {
                schedule
                    .failed(&alice, start, HOUR)
                    .1
                    .saturating_sub(jitter)
            })
            .collect();
        let minutes: Vec<u64> = delays.iter().map(|d| d.as_secs() / 60).collect();
        assert_eq!(minutes, vec![1, 2, 4, 8, 16, 32, 60, 60, 60]);
        schedule.succeeded(&alice, start, HOUR);
        assert_eq!(schedule.failed(&alice, start, HOUR).0, 1);
    }

    #[test]
    fn unlinked_pairs_are_forgotten_and_start_over_when_linked_again() {
        let mut schedule = Schedule::default();
        let start = Instant::now();
        let both = [key("alice"), key("bob")];
        assert_eq!(schedule.due(&both, start).len(), 2);
        schedule.succeeded(&key("alice"), start, HOUR);
        schedule.succeeded(&key("bob"), start, HOUR);
        assert_eq!(schedule.due(&[key("bob")], start), NONE);
        assert_eq!(schedule.due(&both, start), vec![key("alice")]);
    }
}
