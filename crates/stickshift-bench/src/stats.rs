// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The statistics `compare` uses.
//!
//! Frame times are skewed (a long tail of slow frames) and drift a little from
//! round to round, so the tool compares **medians**, and puts a confidence
//! interval on the ratio of two medians with a **hierarchical bootstrap**:
//!
//! 1. resample the rounds, with replacement, so round-to-round drift (the
//!    largest source of noise on a quiet machine) widens the interval;
//! 2. within each chosen round, resample the frames in **blocks** of
//!    consecutive frames, so a stretch of slow frames stays together as it
//!    happened instead of being spread out as if every frame were independent.
//!
//! The same resamples also give an interval on the **difference** of the two
//! medians, in milliseconds. That is the one a verdict uses when the base is
//! too small for a ratio to mean anything (4 µs → 53 µs is a real 49 µs, but
//! its ratio's interval is enormous).
//!
//! The random numbers come from a fixed seed, so the same files always give the
//! same report.

/// Frames per resampled block.
pub const BLOCK: usize = 16;

/// Bootstrap iterations per comparison.
pub const ITERATIONS: u32 = 2000;

/// A small, fast, seeded random number generator (SplitMix64). Statistics need
/// reproducible numbers, not cryptographic ones.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    /// A generator seeded with `seed`.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..n`. `n` must not be 0.
    pub fn below(&mut self, n: usize) -> usize {
        // Lemire's multiply-shift: unbiased enough for n far below 2^64.
        ((u128::from(self.next_u64()) * n as u128) >> 64) as usize
    }
}

/// The `p` quantile (0 to 1) of `sorted`, interpolating linearly between ranks.
/// `sorted` must be sorted and not empty.
#[must_use]
pub fn quantile(sorted: &[f64], p: f64) -> f64 {
    debug_assert!(!sorted.is_empty());
    let pos = p.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if sorted[lo] == sorted[hi] {
        // Also keeps two infinite ratios infinite (∞ − ∞ is NaN).
        return sorted[lo];
    }
    sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo as f64)
}

/// The median of `values` (reordering them). `values` must not be empty.
pub fn median_in_place(values: &mut [f64]) -> f64 {
    debug_assert!(!values.is_empty());
    let mid = values.len() / 2;
    let (_, &mut upper, _) = values.select_nth_unstable_by(mid, f64::total_cmp);
    if values.len() % 2 == 1 {
        upper
    } else {
        // The largest of the lower half is the other middle value.
        let lower = values[..mid]
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        (lower + upper) / 2.0
    }
}

/// The median and tail of every frame of every round, pooled.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Summary {
    /// Frames pooled.
    pub n: usize,
    /// The median.
    pub median: f64,
    /// The 95th percentile.
    pub p95: f64,
    /// The 99th percentile.
    pub p99: f64,
}

/// Summarize the frames of every round together. `None` if there are none.
#[must_use]
pub fn summarize(rounds: &[&[f64]]) -> Option<Summary> {
    let mut all: Vec<f64> = rounds.iter().flat_map(|r| r.iter().copied()).collect();
    if all.is_empty() {
        return None;
    }
    all.sort_unstable_by(f64::total_cmp);
    Some(Summary {
        n: all.len(),
        median: quantile(&all, 0.5),
        p95: quantile(&all, 0.95),
        p99: quantile(&all, 0.99),
    })
}

/// How head's median compares to base's: their ratio and their difference,
/// each with its 95% confidence interval.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Change {
    /// head median / base median; infinite when base's median is 0.
    pub ratio: f64,
    /// The ratio interval's lower end.
    pub lo: f64,
    /// The ratio interval's upper end.
    pub hi: f64,
    /// The difference interval's lower end: head median − base median, in the
    /// samples' unit (milliseconds).
    pub diff_lo: f64,
    /// The difference interval's upper end.
    pub diff_hi: f64,
}

/// The ratio and the difference of head's median to base's, with 95%
/// hierarchical-bootstrap intervals (see the module docs). Every round on both
/// sides must have frames.
#[must_use]
pub fn compare_medians(base: &[&[f64]], head: &[&[f64]], seed: u64) -> Option<Change> {
    compare_medians_with(base, head, seed, ITERATIONS)
}

/// [`compare_medians`] with `iterations` bootstrap replicates.
#[must_use]
pub fn compare_medians_with(
    base: &[&[f64]],
    head: &[&[f64]],
    seed: u64,
    iterations: u32,
) -> Option<Change> {
    if base.iter().chain(head).any(|r| r.is_empty()) || base.is_empty() || head.is_empty() {
        return None;
    }
    let pooled_median = |rounds: &[&[f64]]| {
        let mut all: Vec<f64> = rounds.iter().flat_map(|r| r.iter().copied()).collect();
        median_in_place(&mut all)
    };
    let base_median = pooled_median(base);
    let head_median = pooled_median(head);
    // A base of 0 (an empty update, say) has no ratio, only a difference.
    let ratio_of = |h: f64, b: f64| if b > 0.0 { h / b } else { f64::INFINITY };

    let mut rng = Rng::new(seed);
    let mut buffer = Vec::new();
    let mut ratios = Vec::with_capacity(iterations as usize);
    let mut diffs = Vec::with_capacity(iterations as usize);
    for _ in 0..iterations {
        let b = resampled_median(base, &mut rng, &mut buffer);
        let h = resampled_median(head, &mut rng, &mut buffer);
        ratios.push(ratio_of(h, b));
        diffs.push(h - b);
    }
    if iterations == 0 {
        return None;
    }
    ratios.sort_unstable_by(f64::total_cmp);
    diffs.sort_unstable_by(f64::total_cmp);
    Some(Change {
        ratio: ratio_of(head_median, base_median),
        lo: quantile(&ratios, 0.025),
        hi: quantile(&ratios, 0.975),
        diff_lo: quantile(&diffs, 0.025),
        diff_hi: quantile(&diffs, 0.975),
    })
}

/// One bootstrap replicate: rounds resampled with replacement, each chosen
/// round's frames resampled in circular blocks, and the median of them all.
fn resampled_median(rounds: &[&[f64]], rng: &mut Rng, buffer: &mut Vec<f64>) -> f64 {
    buffer.clear();
    for _ in 0..rounds.len() {
        let round = rounds[rng.below(rounds.len())];
        let n = round.len();
        let block = BLOCK.min(n);
        let mut taken = 0;
        while taken < n {
            let start = rng.below(n);
            let len = block.min(n - taken);
            for i in 0..len {
                buffer.push(round[(start + i) % n]);
            }
            taken += len;
        }
    }
    median_in_place(buffer)
}

/// What a comparison concludes about one metric.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Head is faster by more than the threshold, and the interval excludes no change.
    Faster,
    /// Head is slower by more than the threshold, and the interval excludes no change.
    Slower,
    /// Any difference is within the threshold, or not distinguishable from noise.
    NoChange,
    /// The interval is too wide to say anything: re-run on a quieter machine.
    Noisy,
    /// Both medians are too small to time reliably.
    TooSmall,
}

impl Verdict {
    /// How a report shows it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Faster => "**faster**",
            Self::Slower => "**SLOWER**",
            Self::NoChange => "no change",
            Self::Noisy => "noisy",
            Self::TooSmall => "too small",
        }
    }
}

/// The thresholds a verdict is judged against.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    /// The smallest change worth reporting, as a fraction (0.02 is 2%).
    pub change: f64,
    /// An interval wider than this (as a fraction of the base) is noisy.
    pub noisy_width: f64,
    /// Medians below this many milliseconds are too small to judge.
    pub floor_ms: f64,
    /// A change smaller than this many milliseconds is no change, whatever its
    /// percentage: near the timer's resolution a percentage means nothing.
    pub min_change_ms: f64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            change: 0.02,
            noisy_width: 0.20,
            floor_ms: 0.005,
            min_change_ms: 0.002,
        }
    }
}

/// Judge a change between two medians.
///
/// When base's median is under the floor, a ratio means nothing (0.004 →
/// 0.053 ms has a ratio of 13 and an interval as wide as the noise in 4 µs), so
/// the verdict goes by the difference instead: slower or faster when its
/// interval leaves out 0 and it is at least `min_change_ms`.
#[must_use]
pub fn verdict(base_median: f64, head_median: f64, change: Change, t: Thresholds) -> Verdict {
    if base_median.max(head_median) < t.floor_ms {
        return Verdict::TooSmall;
    }
    let small = (head_median - base_median).abs() < t.min_change_ms;
    if base_median < t.floor_ms {
        // Head is over the floor, so it can only have grown.
        return if !small && change.diff_lo > 0.0 {
            Verdict::Slower
        } else {
            Verdict::NoChange
        };
    }
    if change.hi - change.lo > t.noisy_width {
        return Verdict::Noisy;
    }
    if small {
        return Verdict::NoChange;
    }
    let significant = change.lo > 1.0 || change.hi < 1.0;
    if significant && change.ratio - 1.0 > t.change {
        Verdict::Slower
    } else if significant && 1.0 - change.ratio > t.change {
        Verdict::Faster
    } else {
        Verdict::NoChange
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `n` frame times around `center`, with seeded noise of about ±`spread`.
    fn frames(n: usize, center: f64, spread: f64, seed: u64) -> Vec<f64> {
        let mut rng = Rng::new(seed);
        (0..n)
            .map(|_| {
                let u = (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
                center + (u - 0.5) * 2.0 * spread
            })
            .collect()
    }

    #[test]
    fn quantiles_interpolate_between_ranks() {
        let v = [1.0, 2.0, 3.0, 4.0];
        assert_eq!(quantile(&v, 0.0), 1.0);
        assert_eq!(quantile(&v, 1.0), 4.0);
        assert_eq!(quantile(&v, 0.5), 2.5);
        assert!((quantile(&v, 0.25) - 1.75).abs() < 1e-12);
    }

    #[test]
    fn the_median_of_odd_and_even_counts() {
        assert_eq!(median_in_place(&mut [3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median_in_place(&mut [4.0, 1.0, 3.0, 2.0]), 2.5);
        assert_eq!(median_in_place(&mut [7.0]), 7.0);
    }

    #[test]
    fn a_summary_pools_every_round() {
        let a = [1.0, 2.0];
        let b = [3.0, 4.0, 5.0];
        let s = summarize(&[&a, &b]).unwrap();
        assert_eq!(s.n, 5);
        assert_eq!(s.median, 3.0);
        assert!(s.p99 > s.p95 && s.p95 > s.median);
        assert!(summarize(&[]).is_none());
    }

    #[test]
    fn identical_distributions_are_no_change_and_the_interval_has_its_coverage() {
        // A 95% interval leaves out "no change" for about 1 in 20 pairs of runs
        // of the same code; the 2% threshold must keep every one of them a
        // "no change" verdict.
        let trials = 60;
        let mut excluded = 0;
        for trial in 0..trials {
            let base: Vec<Vec<f64>> = (0..3)
                .map(|r| frames(200, 1.0, 0.05, trial * 10 + r))
                .collect();
            let head: Vec<Vec<f64>> = (0..3)
                .map(|r| frames(200, 1.0, 0.05, 1000 + trial * 10 + r))
                .collect();
            let base: Vec<&[f64]> = base.iter().map(Vec::as_slice).collect();
            let head: Vec<&[f64]> = head.iter().map(Vec::as_slice).collect();
            let change = compare_medians_with(&base, &head, trial, 400).unwrap();
            if change.lo > 1.0 || change.hi < 1.0 {
                excluded += 1;
            }
            assert_eq!(
                verdict(1.0, change.ratio, change, Thresholds::default()),
                Verdict::NoChange,
                "trial {trial}: {change:?}"
            );
        }
        assert!(
            excluded <= trials / 6,
            "{excluded} of {trials} intervals left out no change"
        );
    }

    #[test]
    fn a_ten_percent_slowdown_is_found() {
        let base: Vec<Vec<f64>> = (0..5).map(|r| frames(300, 1.0, 0.05, r)).collect();
        let head: Vec<Vec<f64>> = (0..5).map(|r| frames(300, 1.1, 0.05, 100 + r)).collect();
        let base: Vec<&[f64]> = base.iter().map(Vec::as_slice).collect();
        let head: Vec<&[f64]> = head.iter().map(Vec::as_slice).collect();
        let change = compare_medians(&base, &head, 7).unwrap();
        assert!(change.lo > 1.05 && change.hi < 1.15, "{change:?}");
        assert_eq!(
            verdict(1.0, 1.1, change, Thresholds::default()),
            Verdict::Slower
        );
        // And the other way round.
        let back = compare_medians(&head, &base, 7).unwrap();
        assert_eq!(
            verdict(1.1, 1.0, back, Thresholds::default()),
            Verdict::Faster
        );
    }

    #[test]
    fn round_to_round_drift_widens_the_interval() {
        // Every round's frames are tight, but the rounds sit at different levels.
        let drifting: Vec<Vec<f64>> = (0..5)
            .map(|r| frames(300, 1.0 + 0.04 * r as f64, 0.005, r))
            .collect();
        let steady: Vec<Vec<f64>> = (0..5).map(|r| frames(300, 1.08, 0.005, 50 + r)).collect();
        let d: Vec<&[f64]> = drifting.iter().map(Vec::as_slice).collect();
        let s: Vec<&[f64]> = steady.iter().map(Vec::as_slice).collect();
        let change = compare_medians(&s, &d, 3).unwrap();
        // Frame-level resampling alone would give an interval a fraction of a
        // percent wide; resampling rounds must reflect the 16% spread between them.
        assert!(change.hi - change.lo > 0.04, "{change:?}");
    }

    #[test]
    fn the_same_inputs_give_the_same_interval() {
        let a = frames(200, 1.0, 0.1, 1);
        let b = frames(200, 1.02, 0.1, 2);
        let one = compare_medians(&[&a], &[&b], 42).unwrap();
        let two = compare_medians(&[&a], &[&b], 42).unwrap();
        assert_eq!(one, two);
    }

    /// A change from a base of `base` ms with this ratio interval, and the
    /// difference interval that goes with it.
    fn change(base: f64, ratio: f64, lo: f64, hi: f64) -> Change {
        Change {
            ratio,
            lo,
            hi,
            diff_lo: base * (lo - 1.0),
            diff_hi: base * (hi - 1.0),
        }
    }

    #[test]
    fn verdicts_respect_the_thresholds() {
        let t = Thresholds::default();
        let tight = |base: f64, ratio: f64| change(base, ratio, ratio - 0.005, ratio + 0.005);
        // Real but within 2%: no change.
        assert_eq!(verdict(1.0, 1.01, tight(1.0, 1.01), t), Verdict::NoChange);
        assert_eq!(verdict(1.0, 1.03, tight(1.0, 1.03), t), Verdict::Slower);
        assert_eq!(verdict(1.0, 0.97, tight(1.0, 0.97), t), Verdict::Faster);
        // Large but not distinguishable from no change.
        let wide = change(1.0, 1.05, 0.98, 1.12);
        assert_eq!(verdict(1.0, 1.05, wide, t), Verdict::NoChange);
        let very_wide = change(1.0, 1.3, 1.05, 1.6);
        assert_eq!(verdict(1.0, 1.3, very_wide, t), Verdict::Noisy);
        assert_eq!(
            verdict(0.001, 0.004, tight(0.001, 4.0), t),
            Verdict::TooSmall
        );
        // 10% of 12 µs is real but under the 2 µs that counts.
        assert_eq!(
            verdict(0.012, 0.0132, tight(0.012, 1.1), t),
            Verdict::NoChange
        );
    }

    #[test]
    fn a_base_under_the_floor_is_judged_by_the_difference() {
        let t = Thresholds::default();
        // 4 µs → 53 µs: the ratio's interval is wider than any noisy width, but
        // the 49 µs difference is clear.
        let grew = Change {
            ratio: 13.25,
            lo: 6.0,
            hi: 40.0,
            diff_lo: 0.048,
            diff_hi: 0.050,
        };
        assert_eq!(verdict(0.004, 0.053, grew, t), Verdict::Slower);
        // From nothing at all.
        let from_zero = Change {
            ratio: f64::INFINITY,
            lo: f64::INFINITY,
            hi: f64::INFINITY,
            diff_lo: 0.049,
            diff_hi: 0.051,
        };
        assert_eq!(verdict(0.0, 0.050, from_zero, t), Verdict::Slower);
        // A difference that may be 0.
        let unclear = Change {
            ratio: 2.0,
            lo: 0.5,
            hi: 4.0,
            diff_lo: -0.001,
            diff_hi: 0.012,
        };
        assert_eq!(verdict(0.004, 0.008, unclear, t), Verdict::NoChange);
        // Clear, but under the 2 µs that counts.
        let tiny = Change {
            ratio: 1.4,
            lo: 1.3,
            hi: 1.5,
            diff_lo: 0.0015,
            diff_hi: 0.0017,
        };
        assert_eq!(verdict(0.004, 0.0056, tiny, t), Verdict::NoChange);
    }

    #[test]
    fn empty_inputs_give_no_comparison() {
        assert!(compare_medians(&[], &[&[1.0]], 1).is_none());
        assert!(compare_medians(&[&[]], &[&[1.0]], 1).is_none());
    }

    #[test]
    fn a_zero_base_has_an_infinite_ratio_and_a_difference() {
        let zero = vec![0.0; 100];
        let head = frames(100, 0.05, 0.001, 7);
        let c = compare_medians(&[&zero], &[&head], 1).unwrap();
        assert!(c.ratio.is_infinite() && c.lo.is_infinite() && c.hi.is_infinite());
        assert!(c.diff_lo > 0.048 && c.diff_hi < 0.052, "{c:?}");
    }

    #[test]
    fn quantiles_of_equal_infinities_are_infinite() {
        let sorted = [1.0, f64::INFINITY, f64::INFINITY];
        assert_eq!(quantile(&sorted, 0.75), f64::INFINITY);
        assert_eq!(quantile(&sorted, 0.0), 1.0);
    }
}
