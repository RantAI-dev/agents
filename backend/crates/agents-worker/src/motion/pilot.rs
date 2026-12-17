//! Content-free Motion pilot aggregates: fixed histogram buckets and percentile reads.
//!
//! Only fixed metric names, device/profile dimensions and bucket indices cross into storage.

use agents_db::DbPool;
use chrono::Utc;

use super::export::ExportOutcome;
use crate::WorkerError;

pub const PILOT_BUCKET_COUNT: usize = 24;

/// Upper bounds for millisecond metrics. The last edge covers values up to the policy maximum.
/// Every §9 budget (100/120/200/250/750 ms, 2/4 s and 90 s) is an exact upper edge.
pub const LATENCY_EDGES_MS: [u64; PILOT_BUCKET_COUNT] = [
    5, 10, 16, 25, 33, 50, 75, 100, 120, 150, 200, 250, 300, 400, 500, 750, 1_000, 1_500, 2_000,
    4_000, 5_000, 10_000, 90_000, 600_000,
];

/// Live playback frames slower than this count toward the slow-frame fraction.
pub const SLOW_FRAME_MS: f64 = 33.3;

const MIB: u64 = 1024 * 1024;
const SIX_GIB_BYTES: u64 = 6 * 1024 * MIB;
/// Upper bounds for peak RSS metrics in bytes.
pub const RSS_EDGES_BYTES: [u64; PILOT_BUCKET_COUNT] = [
    128 * MIB,
    256 * MIB,
    512 * MIB,
    768 * MIB,
    1024 * MIB,
    1280 * MIB,
    1536 * MIB,
    1792 * MIB,
    2048 * MIB,
    2304 * MIB,
    2560 * MIB,
    2816 * MIB,
    3072 * MIB,
    3328 * MIB,
    3584 * MIB,
    3840 * MIB,
    4096 * MIB,
    4608 * MIB,
    5120 * MIB,
    5632 * MIB,
    6144 * MIB,
    7168 * MIB,
    8192 * MIB,
    16384 * MIB,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PilotMetric {
    FirstPreview,
    WarmSeek,
    LiveFrame,
    PinVisible,
    CommentAck,
    CompareToggle,
    ExportQueueMs,
    ExportRenderMs,
    ExportPeakRssBytes,
}

impl PilotMetric {
    pub const ALL: [PilotMetric; 9] = [
        Self::FirstPreview,
        Self::WarmSeek,
        Self::LiveFrame,
        Self::PinVisible,
        Self::CommentAck,
        Self::CompareToggle,
        Self::ExportQueueMs,
        Self::ExportRenderMs,
        Self::ExportPeakRssBytes,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FirstPreview => "first_preview",
            Self::WarmSeek => "warm_seek",
            Self::LiveFrame => "live_frame",
            Self::PinVisible => "pin_visible",
            Self::CommentAck => "comment_ack",
            Self::CompareToggle => "compare_toggle",
            Self::ExportQueueMs => "export_queue_ms",
            Self::ExportRenderMs => "export_render_ms",
            Self::ExportPeakRssBytes => "export_peak_rss_bytes",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|metric| metric.as_str() == value)
    }

    #[must_use]
    pub const fn unit(self) -> &'static str {
        match self {
            Self::ExportPeakRssBytes => "bytes",
            _ => "ms",
        }
    }

    #[must_use]
    pub const fn edges(self) -> &'static [u64] {
        match self {
            Self::ExportPeakRssBytes => &RSS_EDGES_BYTES,
            _ => &LATENCY_EDGES_MS,
        }
    }

    /// The §9 pilot budget for one metric and dimension, in the metric unit.
    #[must_use]
    pub const fn budget(self, dimension: PilotDimension) -> Option<u64> {
        match (self, dimension) {
            (Self::FirstPreview, PilotDimension::Desktop) => Some(2_000),
            (Self::FirstPreview, PilotDimension::Phone) => Some(4_000),
            (Self::WarmSeek, PilotDimension::Desktop) => Some(120),
            (Self::WarmSeek, PilotDimension::Phone) => Some(250),
            (Self::LiveFrame, PilotDimension::Desktop | PilotDimension::Phone) => Some(25),
            (Self::PinVisible, PilotDimension::Desktop | PilotDimension::Phone) => Some(100),
            (Self::CommentAck, PilotDimension::Desktop | PilotDimension::Phone) => Some(750),
            (Self::CompareToggle, PilotDimension::Desktop | PilotDimension::Phone) => Some(200),
            (Self::ExportRenderMs, PilotDimension::Proof720 | PilotDimension::Delivery1080) => {
                Some(90_000)
            }
            (Self::ExportPeakRssBytes, PilotDimension::Proof720 | PilotDimension::Delivery1080) => {
                Some(SIX_GIB_BYTES)
            }
            _ => None,
        }
    }

    /// Whether a sample in the metric's unit exceeds its pilot budget.
    #[must_use]
    pub fn over_budget(self, dimension: PilotDimension, value: f64) -> bool {
        self.budget(dimension)
            .is_some_and(|budget| value > budget as f64)
    }

    /// Whether a live-frame sample is above the slow-frame threshold.
    #[must_use]
    pub fn is_slow_frame(self, value: f64) -> bool {
        matches!(self, Self::LiveFrame) && value > SLOW_FRAME_MS
    }

    /// Client-facing metrics accept `valueMs` up to 600000 ms.
    #[must_use]
    pub const fn is_client_metric(self) -> bool {
        matches!(
            self,
            Self::FirstPreview
                | Self::WarmSeek
                | Self::LiveFrame
                | Self::PinVisible
                | Self::CommentAck
                | Self::CompareToggle
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PilotDimension {
    Desktop,
    Phone,
    Proof720,
    Delivery1080,
}

impl PilotDimension {
    pub const CLIENT: [PilotDimension; 2] = [Self::Desktop, Self::Phone];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Phone => "phone",
            Self::Proof720 => "proof720",
            Self::Delivery1080 => "delivery1080",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "desktop" => Some(Self::Desktop),
            "phone" => Some(Self::Phone),
            "proof720" => Some(Self::Proof720),
            "delivery1080" => Some(Self::Delivery1080),
            _ => None,
        }
    }

    #[must_use]
    pub fn from_profile(profile: &str) -> Option<Self> {
        match profile {
            "proof720" => Some(Self::Proof720),
            "delivery1080" => Some(Self::Delivery1080),
            _ => None,
        }
    }
}

/// One validated client sample before it becomes a bucket increment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PilotSample {
    pub metric: PilotMetric,
    pub dimension: PilotDimension,
    pub value_ms: i64,
}

impl PilotSample {
    #[must_use]
    pub fn bucket(self) -> Option<usize> {
        bucket_index(self.metric, self.value_ms as f64)
    }

    #[must_use]
    pub fn is_over_budget(self) -> bool {
        self.metric
            .over_budget(self.dimension, self.value_ms as f64)
    }

    #[must_use]
    pub fn is_slow_frame(self) -> bool {
        self.metric.is_slow_frame(self.value_ms as f64)
    }
}

/// Maps a non-negative finite value to the first fixed bucket whose upper edge includes it.
#[must_use]
pub fn bucket_index(metric: PilotMetric, value: f64) -> Option<usize> {
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let edges = metric.edges();
    for (index, edge) in edges.iter().enumerate() {
        if value <= *edge as f64 {
            return Some(index);
        }
    }
    edges.len().checked_sub(1)
}

/// Nearest-rank percentile from fixed buckets; returns the bucket's upper edge.
#[must_use]
pub fn percentile_from_buckets(
    metric: PilotMetric,
    counts: &[i64],
    percentile: u64,
) -> Option<u64> {
    let total: i64 = counts
        .iter()
        .filter(|count| **count > 0)
        .fold(0_i64, |sum, count| sum.saturating_add(*count));
    if total <= 0 || percentile == 0 || percentile > 100 {
        return None;
    }
    let rank = (i64::try_from(percentile).ok()?.saturating_mul(total) + 99) / 100;
    let mut cumulative = 0_i64;
    for (index, count) in counts.iter().enumerate() {
        if *count <= 0 {
            continue;
        }
        cumulative = cumulative.saturating_add(*count);
        if cumulative >= rank {
            let edge = metric.edges().get(index).copied()?;
            return Some(edge);
        }
    }
    metric.edges().last().copied()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PilotScorecardRow {
    pub metric: PilotMetric,
    pub dimension: PilotDimension,
    pub count: i64,
    pub errors: i64,
    pub over_budget_count: i64,
    pub slow_frame_count: i64,
    pub p50: Option<u64>,
    pub p95: Option<u64>,
}

impl PilotScorecardRow {
    #[must_use]
    pub fn from_aggregate(
        metric: PilotMetric,
        dimension: PilotDimension,
        bucket_counts: &[i64],
        errors: i64,
    ) -> Self {
        Self::from_aggregate_with_counts(metric, dimension, bucket_counts, errors, 0, 0)
    }

    #[must_use]
    pub fn from_aggregate_with_counts(
        metric: PilotMetric,
        dimension: PilotDimension,
        bucket_counts: &[i64],
        errors: i64,
        over_budget_count: i64,
        slow_frame_count: i64,
    ) -> Self {
        let count = bucket_counts
            .iter()
            .filter(|value| **value > 0)
            .fold(0_i64, |sum, value| sum.saturating_add(*value));
        Self {
            metric,
            dimension,
            count,
            errors,
            over_budget_count,
            slow_frame_count,
            p50: percentile_from_buckets(metric, bucket_counts, 50),
            p95: percentile_from_buckets(metric, bucket_counts, 95),
        }
    }
}

#[must_use]
pub fn scorecard_rows(
    metric: &str,
    dimension: &str,
    bucket_counts: &[i64],
    errors: i64,
) -> Option<PilotScorecardRow> {
    let metric = PilotMetric::parse(metric)?;
    let dimension = PilotDimension::parse(dimension)?;
    Some(PilotScorecardRow::from_aggregate(
        metric,
        dimension,
        bucket_counts,
        errors,
    ))
}

/// Records one terminal export's queue/render timings, outcome error and optional peak RSS.
///
/// # Errors
/// Returns a database error; callers log it and never fail the export job over telemetry.
pub async fn record_export_pilot_histograms(
    pool: &DbPool,
    profile: &str,
    queue_ms: i64,
    render_ms: i64,
    peak_rss_bytes: Option<u64>,
    outcome: ExportOutcome,
) -> Result<(), WorkerError> {
    let Some(dimension) = PilotDimension::from_profile(profile) else {
        return Ok(());
    };
    let error = i64::from(matches!(outcome, ExportOutcome::Failed));
    let mut metrics: Vec<String> = Vec::new();
    let mut dimensions: Vec<String> = Vec::new();
    let mut buckets: Vec<i32> = Vec::new();
    let mut deltas: Vec<i64> = Vec::new();
    let mut errors: Vec<i64> = Vec::new();
    let mut over_budget: Vec<i64> = Vec::new();
    let mut slow_frames: Vec<i64> = Vec::new();
    let mut push = |metric: PilotMetric, value: f64| {
        if let Some(index) = bucket_index(metric, value)
            && let Ok(index) = i32::try_from(index)
        {
            metrics.push(metric.as_str().to_owned());
            dimensions.push(dimension.as_str().to_owned());
            buckets.push(index);
            deltas.push(1);
            errors.push(error);
            over_budget.push(i64::from(metric.over_budget(dimension, value)));
            slow_frames.push(i64::from(metric.is_slow_frame(value)));
        }
    };
    push(PilotMetric::ExportQueueMs, queue_ms as f64);
    push(PilotMetric::ExportRenderMs, render_ms as f64);
    if let Some(rss) = peak_rss_bytes {
        push(PilotMetric::ExportPeakRssBytes, rss as f64);
    }
    if metrics.is_empty() {
        return Ok(());
    }
    sqlx::query("SELECT record_motion_pilot_worker_histograms($1, $2, $3, $4, $5, $6, $7, $8)")
        .bind(Utc::now().date_naive())
        .bind(&metrics)
        .bind(&dimensions)
        .bind(&buckets)
        .bind(&deltas)
        .bind(&errors)
        .bind(&over_budget)
        .bind(&slow_frames)
        .execute(pool.raw_pool())
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_map_edges_and_reject_invalid_values() {
        assert_eq!(bucket_index(PilotMetric::FirstPreview, 0.0), Some(0));
        assert_eq!(bucket_index(PilotMetric::FirstPreview, 5.0), Some(0));
        assert_eq!(bucket_index(PilotMetric::FirstPreview, 5.1), Some(1));
        assert_eq!(bucket_index(PilotMetric::FirstPreview, 120.0), Some(8));
        assert_eq!(
            bucket_index(PilotMetric::FirstPreview, 999_999.0),
            Some(PILOT_BUCKET_COUNT - 1)
        );
        assert_eq!(bucket_index(PilotMetric::FirstPreview, -1.0), None);
        assert_eq!(bucket_index(PilotMetric::FirstPreview, f64::NAN), None);
        assert_eq!(bucket_index(PilotMetric::FirstPreview, f64::INFINITY), None);
        assert_eq!(
            bucket_index(PilotMetric::ExportPeakRssBytes, 4.0 * MIB as f64),
            Some(0)
        );
        assert_eq!(
            bucket_index(PilotMetric::ExportPeakRssBytes, 6144.0 * MIB as f64),
            Some(20)
        );
    }

    #[test]
    fn budget_thresholds_are_exact_edges_and_counters_are_explicit() {
        for (metric, dimension, budget) in [
            (PilotMetric::PinVisible, PilotDimension::Desktop, 100),
            (PilotMetric::WarmSeek, PilotDimension::Desktop, 120),
            (PilotMetric::CompareToggle, PilotDimension::Desktop, 200),
            (PilotMetric::WarmSeek, PilotDimension::Phone, 250),
            (PilotMetric::CommentAck, PilotDimension::Desktop, 750),
            (PilotMetric::FirstPreview, PilotDimension::Desktop, 2_000),
            (PilotMetric::FirstPreview, PilotDimension::Phone, 4_000),
            (
                PilotMetric::ExportRenderMs,
                PilotDimension::Delivery1080,
                90_000,
            ),
        ] {
            assert_eq!(metric.budget(dimension), Some(budget));
            let at = bucket_index(metric, budget as f64);
            let over = bucket_index(metric, budget as f64 + 1.0);
            assert!(
                matches!((at, over), (Some(_), Some(_))),
                "{metric:?} budget buckets"
            );
            if let (Some(at), Some(over)) = (at, over) {
                assert_eq!(metric.edges().get(at), Some(&budget), "{metric:?}");
                assert!(over > at, "{metric:?} {dimension:?}");
            }
            assert!(!metric.over_budget(dimension, budget as f64));
            assert!(metric.over_budget(dimension, budget as f64 + 0.1));
        }
        assert!(!PilotMetric::LiveFrame.is_slow_frame(33.3));
        assert!(PilotMetric::LiveFrame.is_slow_frame(33.4));
        assert!(!PilotMetric::WarmSeek.is_slow_frame(999.0));
    }

    #[test]
    fn percentiles_use_nearest_rank_upper_edges() {
        let mut counts = vec![0_i64; PILOT_BUCKET_COUNT];
        if let Some(slot) = counts.get_mut(5) {
            *slot = 10; // <= 50 ms
        }
        if let Some(slot) = counts.get_mut(11) {
            *slot = 10; // <= 250 ms
        }
        assert_eq!(
            percentile_from_buckets(PilotMetric::WarmSeek, &counts, 50),
            Some(50)
        );
        assert_eq!(
            percentile_from_buckets(PilotMetric::WarmSeek, &counts, 95),
            Some(250)
        );
        assert_eq!(
            percentile_from_buckets(PilotMetric::WarmSeek, &[0; PILOT_BUCKET_COUNT], 50),
            None
        );
    }

    #[test]
    fn aggregate_rows_carry_count_errors_and_percentiles() {
        let mut counts = vec![0_i64; PILOT_BUCKET_COUNT];
        if let Some(slot) = counts.first_mut() {
            *slot = 18;
        }
        if let Some(slot) = counts.last_mut() {
            *slot = 2;
        }
        let row = scorecard_rows("first_preview", "desktop", &counts, 2);
        assert!(row.is_some(), "known metric and dimension must parse");
        if let Some(row) = row {
            assert_eq!(row.count, 20);
            assert_eq!(row.errors, 2);
            assert_eq!(row.p50, Some(5));
            assert_eq!(row.p95, Some(600_000));
        }
        assert!(scorecard_rows("unknown", "desktop", &counts, 0).is_none());
        assert!(scorecard_rows("first_preview", "tablet", &counts, 0).is_none());
    }
}
