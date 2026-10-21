//! `/internal/metrics` in Prometheus text format (03-contracts.md §3.3).
//!
//! The spec says only "计数与耗时统计（Prometheus 文本格式）", so the exposition
//! here sticks to the parts of the format every scraper handles: `# HELP`,
//! `# TYPE`, and one sample per line. No exemplars, no native histograms, no
//! OpenMetrics protobuf.
//!
//! # What is measured, and what is not
//!
//! | metric | type | why it exists |
//! |---|---|---|
//! | `mt_module_requests_total{method,status}` | counter | the host's `degraded` decision and the operator's first question |
//! | `mt_module_request_duration_seconds` | histogram | 04 §2 needs to know whether a drain is waiting on long requests |
//! | `mt_module_inflight_requests` | gauge | the number `POST /internal/drain` reports |
//! | `mt_module_ready` | gauge | 1 when `/internal/ready` answers 200 |
//! | `mt_module_generation` | gauge | which generation is scraped, so a hot swap is visible |
//!
//! Labels are deliberately limited to `method` and `status`. A module id label would
//! be constant per process (the host already knows which process it scraped), and a
//! path label would be unbounded — 06 §6 item 5 forbids an unbounded cache, and an
//! unbounded label set is the metrics version of that bug.
//!
//! # Why no registry crate
//!
//! `metrics` / `prometheus` would add a dependency whose only job is to be a
//! process-global registry — exactly the shape 06 red line 4 rejects. The counts
//! live in the module's [`Metrics`] struct, so two modules in one process keep
//! separate numbers and a test can assert on them.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// Histogram bucket bounds, in seconds.
///
/// Chosen around 04 §2's drain window (30 s default) and the gateway's 120 s JSON
/// timeout (02 §7): the interesting question is "how many requests outlive the
/// drain timeout", so the buckets cluster below and around 30 s and the last one is
/// `+Inf`.
const BUCKETS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0,
];

/// A metric family's type, for the `# TYPE` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricKind {
    /// Monotonically increasing.
    Counter,
    /// Instantaneous value.
    Gauge,
    /// Bucketed observations plus `_sum` and `_count`.
    Histogram,
}

impl MetricKind {
    /// The Prometheus type name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            MetricKind::Counter => "counter",
            MetricKind::Gauge => "gauge",
            MetricKind::Histogram => "histogram",
        }
    }
}

/// One rendered sample, kept as a struct so tests can assert on fields instead of
/// on a formatted string.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricSample {
    /// Metric family name.
    pub name: String,
    /// Labels in emission order; empty for an unlabelled family.
    pub labels: Vec<(String, String)>,
    /// The value. Histograms emit one sample per bucket plus `_sum`/`_count`.
    pub value: f64,
}

impl MetricSample {
    /// Prometheus text form of this sample, without the newline.
    #[must_use]
    pub fn render(&self) -> String {
        if self.labels.is_empty() {
            return format!("{} {}", self.name, fmt_value(self.value));
        }
        let rendered: Vec<String> = self
            .labels
            .iter()
            .map(|(key, value)| format!("{key}=\"{value}\""))
            .collect();
        format!(
            "{}{{{}}} {}",
            self.name,
            rendered.join(","),
            fmt_value(self.value)
        )
    }
}

/// Prometheus's number formatting: integers without a decimal point, `+Inf` for
/// infinity.
fn fmt_value(value: f64) -> String {
    if value.is_infinite() {
        return if value.is_sign_positive() {
            "+Inf".to_string()
        } else {
            "-Inf".to_string()
        };
    }
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value:.0}")
    } else {
        // `Display` for f64 gives the shortest round-trippable form.
        format!("{value}")
    }
}

/// One counter/gauge family keyed by `method`.
#[derive(Debug, Default)]
struct PerMethod {
    by_method: Mutex<BTreeMap<String, Arc<AtomicU64>>>,
}

impl PerMethod {
    fn slot(&self, method: &str) -> Arc<AtomicU64> {
        let mut map = self.lock();
        Arc::clone(map.entry(method.to_string()).or_default())
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Arc<AtomicU64>>> {
        self.by_method
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// One histogram bucket set per method, created on first observation.
#[derive(Debug, Default)]
struct HistogramState {
    buckets: Vec<AtomicU64>,
    sum_micros: AtomicU64,
    count: AtomicU64,
}

impl HistogramState {
    fn observe(&self, seconds: f64) {
        let seconds = if seconds.is_finite() && seconds >= 0.0 {
            seconds
        } else {
            0.0
        };
        // Prometheus histograms are cumulative: every bucket whose bound is >= the
        // observation is incremented.
        for (index, bound) in BUCKETS.iter().enumerate() {
            if seconds <= *bound {
                self.buckets[index].fetch_add(1, Ordering::Relaxed);
            }
        }
        self.count.fetch_add(1, Ordering::Relaxed);
        // Microseconds keep the sum an integer, so two observers never race on a
        // truncated f64 and the value is exact for the sub-millisecond range.
        let micros = (seconds * 1_000_000.0).round();
        let micros = if micros >= u64::MAX as f64 {
            u64::MAX
        } else {
            micros as u64
        };
        self.sum_micros.fetch_add(micros, Ordering::Relaxed);
    }
}

/// The counters a module process exposes on `/internal/metrics`.
///
/// Cheap to clone (everything is behind `Arc`), and independent per instance, so a
/// test creating two modules sees two separate sets of numbers.
#[derive(Debug, Clone, Default)]
pub struct Metrics {
    inner: Arc<MetricsInner>,
}

#[derive(Debug, Default)]
struct MetricsInner {
    /// `status|method` → count. Keyed as one string so one mutex covers all.
    requests_total: Mutex<BTreeMap<(String, String), Arc<AtomicU64>>>,
    duration: Mutex<BTreeMap<String, Arc<HistogramState>>>,
    inflight: PerMethod,
    generation: AtomicU64,
    ready: AtomicU64,
}

impl Metrics {
    /// A fresh set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a finished request.
    ///
    /// `status` is the numeric status code; `method` the request method; `seconds`
    /// the wall time the handler took. A negative or non-finite duration is
    /// clamped to zero rather than poisoning the sum.
    pub fn observe_request(&self, method: &str, status: u16, seconds: f64) {
        let key = (status.to_string(), method.to_string());
        {
            let mut map = self.lock_requests();
            let slot = Arc::clone(map.entry(key).or_default());
            slot.fetch_add(1, Ordering::Relaxed);
        }
        let histogram = {
            let mut map = self.lock_duration();
            Arc::clone(map.entry(method.to_string()).or_insert_with(|| {
                Arc::new(HistogramState {
                    buckets: (0..BUCKETS.len()).map(|_| AtomicU64::new(0)).collect(),
                    sum_micros: AtomicU64::new(0),
                    count: AtomicU64::new(0),
                })
            }))
        };
        histogram.observe(seconds);
    }

    /// Sets the in-flight gauge.
    pub fn set_inflight(&self, count: u64, method: &str) {
        self.inner
            .inflight
            .slot(method)
            .store(count, Ordering::Relaxed);
    }

    /// Sets the readiness gauge.
    pub fn set_ready(&self, ready: bool) {
        self.inner.ready.store(u64::from(ready), Ordering::Relaxed);
    }

    /// Sets the generation gauge.
    pub fn set_generation(&self, generation: u64) {
        self.inner.generation.store(generation, Ordering::Relaxed);
    }

    /// The generation gauge.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Relaxed)
    }

    /// Total requests recorded, across statuses and methods.
    #[must_use]
    pub fn total_requests(&self) -> u64 {
        self.lock_requests()
            .values()
            .map(|slot| slot.load(Ordering::Relaxed))
            .sum()
    }

    /// Requests recorded for one `(status, method)` pair.
    #[must_use]
    pub fn requests(&self, method: &str, status: u16) -> u64 {
        self.lock_requests()
            .get(&(status.to_string(), method.to_string()))
            .map(|slot| slot.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// Observations recorded for one method's duration histogram.
    #[must_use]
    pub fn observed(&self, method: &str) -> u64 {
        self.lock_duration()
            .get(method)
            .map(|state| state.count.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// Renders the Prometheus text exposition.
    ///
    /// Families are emitted in a fixed order with fixed `# HELP` text, so two
    /// scrapes of an idle module are byte-identical — which is what makes a diff of
    /// two dumps readable.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("# HELP mt_module_requests_total Requests served by this module process.\n");
        out.push_str("# TYPE mt_module_requests_total counter\n");
        {
            let map = self.lock_requests();
            for ((status, method), slot) in map.iter() {
                // `method` then `status`, the order a Prometheus user expects for
                // this pair of labels.
                let sample = MetricSample {
                    name: "mt_module_requests_total".to_string(),
                    labels: vec![
                        ("method".to_string(), method.clone()),
                        ("status".to_string(), status.clone()),
                    ],
                    value: slot.load(Ordering::Relaxed) as f64,
                };
                let _ = writeln!(out, "{}", sample.render());
            }
        }

        out.push_str(
            "# HELP mt_module_request_duration_seconds Wall time from request receipt to response.\n",
        );
        out.push_str("# TYPE mt_module_request_duration_seconds histogram\n");
        {
            let map = self.lock_duration();
            for (method, state) in map.iter() {
                for (index, bound) in BUCKETS.iter().enumerate() {
                    let cumulative = state.buckets[index].load(Ordering::Relaxed);
                    let _ = writeln!(
                        out,
                        "mt_module_request_duration_seconds_bucket{{method=\"{method}\",le=\"{}\"}} {cumulative}",
                        fmt_value(*bound)
                    );
                }
                let _ = writeln!(
                    out,
                    "mt_module_request_duration_seconds_bucket{{method=\"{method}\",le=\"+Inf\"}} {}",
                    state.count.load(Ordering::Relaxed)
                );
                let sum_seconds = state.sum_micros.load(Ordering::Relaxed) as f64 / 1_000_000.0;
                let _ = writeln!(
                    out,
                    "mt_module_request_duration_seconds_sum{{method=\"{method}\"}} {}",
                    fmt_value(sum_seconds)
                );
                let _ = writeln!(
                    out,
                    "mt_module_request_duration_seconds_count{{method=\"{method}\"}} {}",
                    state.count.load(Ordering::Relaxed)
                );
            }
        }

        out.push_str("# HELP mt_module_inflight_requests Requests currently being served.\n");
        out.push_str("# TYPE mt_module_inflight_requests gauge\n");
        {
            let map = self.inner.inflight.lock();
            for (method, slot) in map.iter() {
                let _ = writeln!(
                    out,
                    "mt_module_inflight_requests{{method=\"{method}\"}} {}",
                    slot.load(Ordering::Relaxed)
                );
            }
        }

        out.push_str(
            "# HELP mt_module_ready 1 when /internal/ready answers 200 (03 section 3.3).\n",
        );
        out.push_str("# TYPE mt_module_ready gauge\n");
        let _ = writeln!(
            out,
            "mt_module_ready {}",
            self.inner.ready.load(Ordering::Relaxed)
        );

        out.push_str(
            "# HELP mt_module_generation Generation this process serves (04 section 2).\n",
        );
        out.push_str("# TYPE mt_module_generation gauge\n");
        let _ = writeln!(
            out,
            "mt_module_generation {}",
            self.inner.generation.load(Ordering::Relaxed)
        );

        out
    }

    fn lock_requests(&self) -> MutexGuard<'_, BTreeMap<(String, String), Arc<AtomicU64>>> {
        self.inner
            .requests_total
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_duration(&self) -> MutexGuard<'_, BTreeMap<String, Arc<HistogramState>>> {
        self.inner
            .duration
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_and_histograms_move_independently() {
        let metrics = Metrics::new();
        metrics.observe_request("GET", 200, 0.010);
        metrics.observe_request("GET", 200, 2.0);
        metrics.observe_request("POST", 503, 31.0);

        assert_eq!(metrics.requests("GET", 200), 2);
        assert_eq!(metrics.requests("POST", 503), 1);
        assert_eq!(metrics.requests("GET", 503), 0);
        assert_eq!(metrics.total_requests(), 3);
        assert_eq!(metrics.observed("GET"), 2);
        assert_eq!(metrics.observed("POST"), 1);
        assert_eq!(metrics.observed("DELETE"), 0);
    }

    #[test]
    fn a_second_instance_starts_at_zero() {
        let first = Metrics::new();
        first.observe_request("GET", 200, 0.1);
        let second = Metrics::new();
        assert_eq!(second.total_requests(), 0);
        assert_eq!(first.total_requests(), 1);
        // A clone shares, though: that is how the router and the endpoints agree.
        let shared = first.clone();
        first.observe_request("GET", 200, 0.1);
        assert_eq!(shared.total_requests(), 2);
    }

    #[test]
    fn render_is_valid_exposition_and_stable() {
        let metrics = Metrics::new();
        metrics.set_generation(7);
        metrics.set_ready(true);
        metrics.set_inflight(2, "GET");
        metrics.observe_request("GET", 200, 0.004);

        let first = metrics.render();
        let second = metrics.render();
        assert_eq!(first, second, "an idle module renders the same bytes twice");

        assert!(first.contains("# TYPE mt_module_requests_total counter"));
        assert!(first.contains("mt_module_requests_total{method=\"GET\",status=\"200\"} 1"));
        assert!(first.contains("# TYPE mt_module_request_duration_seconds histogram"));
        // 0.004 falls in the le="0.005" bucket, so every bucket counts it.
        assert!(first
            .contains("mt_module_request_duration_seconds_bucket{method=\"GET\",le=\"0.005\"} 1"));
        assert!(first
            .contains("mt_module_request_duration_seconds_bucket{method=\"GET\",le=\"+Inf\"} 1"));
        assert!(first.contains("mt_module_request_duration_seconds_count{method=\"GET\"} 1"));
        assert!(first.contains("mt_module_request_duration_seconds_sum{method=\"GET\"} 0.004"));
        assert!(first.contains("mt_module_inflight_requests{method=\"GET\"} 2"));
        assert!(first.contains("mt_module_ready 1"));
        assert!(first.contains("mt_module_generation 7"));
        assert_eq!(metrics.generation(), 7);

        // Every non-comment line is `<name>{labels} <value>` or `<name> <value>`.
        for line in first.lines().filter(|line| !line.starts_with('#')) {
            let mut parts = line.rsplitn(2, ' ');
            let value = parts.next().expect("value");
            let name = parts.next().expect("name");
            assert!(!name.is_empty(), "no metric name in {line:?}");
            assert!(
                value == "+Inf" || value.parse::<f64>().is_ok(),
                "not a number: {line:?}"
            );
            assert!(
                name.chars().next().is_some_and(|c| c.is_ascii_alphabetic()),
                "metric names start with a letter: {line:?}"
            );
        }
    }

    #[test]
    fn an_empty_metrics_set_still_renders_the_gauges() {
        let text = Metrics::new().render();
        assert!(text.contains("mt_module_ready 0"));
        assert!(text.contains("mt_module_generation 0"));
        assert!(
            !text.contains("mt_module_requests_total{"),
            "no samples before any request"
        );
    }

    #[test]
    fn negative_and_non_finite_durations_are_clamped() {
        let metrics = Metrics::new();
        metrics.observe_request("GET", 200, -5.0);
        metrics.observe_request("GET", 200, f64::NAN);
        assert_eq!(metrics.observed("GET"), 2);
        let text = metrics.render();
        // Both landed in the smallest bucket and contributed nothing to the sum.
        assert!(text
            .contains("mt_module_request_duration_seconds_bucket{method=\"GET\",le=\"0.005\"} 2"));
        assert!(text.contains("mt_module_request_duration_seconds_sum{method=\"GET\"} 0"));
    }

    #[test]
    fn values_render_the_way_prometheus_expects() {
        assert_eq!(fmt_value(0.0), "0");
        assert_eq!(fmt_value(3.0), "3");
        assert_eq!(fmt_value(0.25), "0.25");
        assert_eq!(fmt_value(f64::INFINITY), "+Inf");
        assert_eq!(fmt_value(1.5e-7), "0.00000015");
    }

    #[test]
    fn sample_rendering_matches_the_family_shape() {
        let sample = MetricSample {
            name: "mt_module_ready".to_string(),
            labels: Vec::new(),
            value: 1.0,
        };
        assert_eq!(sample.render(), "mt_module_ready 1");
        let sample = MetricSample {
            name: "mt_module_inflight_requests".to_string(),
            labels: vec![("method".to_string(), "GET".to_string())],
            value: 0.0,
        };
        assert_eq!(
            sample.render(),
            "mt_module_inflight_requests{method=\"GET\"} 0"
        );
        assert_eq!(MetricKind::Counter.as_str(), "counter");
        assert_eq!(MetricKind::Gauge.as_str(), "gauge");
        assert_eq!(MetricKind::Histogram.as_str(), "histogram");
    }
}
