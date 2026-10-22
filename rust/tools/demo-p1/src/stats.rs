//! Percentiles and the DVFS-aware performance comparison (08 §5.1).
//!
//! # Why this module exists at all
//!
//! `08-verification.md` §5.1 records a measured trap: on this machine, a *purely
//! idle* run reports a **worse** p50 (8.63 ms) than a run taken while a scan is
//! hogging a core (5.12 ms), because the idle CPU sits at a lower frequency. The
//! document's conclusion is a rule, not a suggestion:
//!
//! > 指标 4 一律用 `tools/golden/perf_scan_interference.py` 的配对方法，**禁止**直接拿
//! > 「扫描期 vs 空闲」相减。
//!
//! C9's scenario 6 therefore never subtracts "during load" from "idle". It takes
//! three kinds of sample and reports all three:
//!
//! | sample | meaning |
//! |---|---|
//! | **paired baseline** | idle, with one `yes` burner pinning a core — the frequency-paired control |
//! | **under load** | while the catalog swap is happening, with the same burner running |
//! | **idle, unpaired** | recorded for transparency only, never used in a difference |
//!
//! The number the report quotes is `under load − paired baseline`, and the unpaired
//! idle number is shown next to it precisely so a reader can see how misleading it
//! would have been.


/// One latency sample set.
#[derive(Debug, Clone, Default)]
pub struct Samples {
    /// Every measurement, in milliseconds, in the order taken.
    pub values: Vec<f64>,
}

impl Samples {
    /// Records one value.
    pub fn push(&mut self, ms: f64) {
        self.values.push(ms);
    }

    /// How many samples.
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// The percentile `p` in `[0, 100]`, by the *nearest-rank* method.
    ///
    /// Nearest-rank rather than an interpolated percentile because the report has
    /// to be reproducible by hand: `p99` of 1,000 samples is "the 990th value after
    /// sorting", and a reader with a spreadsheet gets the same answer.
    #[must_use]
    pub fn percentile(&self, p: f64) -> f64 {
        if self.values.is_empty() {
            return f64::NAN;
        }
        let mut sorted = self.values.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let rank = ((p / 100.0) * sorted.len() as f64).ceil().max(1.0) as usize;
        sorted[rank.min(sorted.len()) - 1]
    }

    /// The median (`p50`).
    #[must_use]
    pub fn median(&self) -> f64 {
        self.percentile(50.0)
    }

    /// `p95`.
    #[must_use]
    pub fn p95(&self) -> f64 {
        self.percentile(95.0)
    }

    /// `p99`.
    #[must_use]
    pub fn p99(&self) -> f64 {
        self.percentile(99.0)
    }

    /// The largest value.
    #[must_use]
    pub fn max(&self) -> f64 {
        self.values.iter().copied().fold(f64::NAN, f64::max)
    }

    /// A one-line summary for an evidence block.
    #[must_use]
    pub fn summary(&self, label: &str) -> String {
        format!(
            "{label}: n={} · p50 {:.3} ms · p95 {:.3} ms · p99 {:.3} ms · max {:.3} ms",
            self.len(),
            self.median(),
            self.p95(),
            self.p99(),
            self.max()
        )
    }
}

/// The relative increase from `baseline` to `measured`, as a fraction.
///
/// `NaN` when the baseline is zero or the numbers are unusable, which the caller
/// reports as "cannot be computed" instead of inventing an improvement.
#[must_use]
pub fn increase(baseline: f64, measured: f64) -> f64 {
    if !baseline.is_finite() || baseline <= 0.0 || !measured.is_finite() {
        return f64::NAN;
    }
    (measured - baseline) / baseline
}

/// Formats a fraction as a signed percentage with one decimal.
#[must_use]
pub fn percent(fraction: f64) -> String {
    if !fraction.is_finite() {
        return "n/a".to_string();
    }
    format!("{:+.1}%", fraction * 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_percentiles_are_hand_checkable() {
        let mut samples = Samples::default();
        for value in 1..=100 {
            samples.push(f64::from(value));
        }
        assert_eq!(samples.median(), 50.0);
        assert_eq!(samples.p95(), 95.0);
        assert_eq!(samples.p99(), 99.0);
        assert_eq!(samples.max(), 100.0);
    }

    #[test]
    fn a_single_sample_is_every_percentile() {
        let mut samples = Samples::default();
        samples.push(7.5);
        assert_eq!(samples.median(), 7.5);
        assert_eq!(samples.p99(), 7.5);
    }

    #[test]
    fn an_empty_set_reports_nan_rather_than_zero() {
        let samples = Samples::default();
        assert!(samples.median().is_nan());
        assert!(samples.p99().is_nan());
        assert_eq!(percent(increase(0.0, 1.0)), "n/a");
    }

    #[test]
    fn increase_is_relative_to_the_baseline() {
        assert!((increase(10.0, 15.0) - 0.5).abs() < 1e-12);
        assert!((increase(10.0, 5.0) + 0.5).abs() < 1e-12);
        assert_eq!(percent(0.5), "+50.0%");
        assert_eq!(percent(-0.5), "-50.0%");
    }
}
