//! Incremental aggregates in the panel's original measurement units. Missing
//! readings have independent counts; offline reports never contribute zero.
use super::models::{Identity, MetricSummary, MinutePoint, PanelSample};
use chrono::{DateTime, Utc};

const MINUTE_MS: i64 = 60_000;

impl MetricSummary {
    fn single(value: impl Into<i64>) -> Self {
        let value = value.into();
        Self {
            count: 1,
            min: value,
            max: value,
            avg: value as f64,
        }
    }

    fn push(&mut self, value: impl Into<i64>) {
        let value = value.into();
        self.count = self.count.saturating_add(1);
        self.min = self.min.min(value);
        self.max = self.max.max(value);
        // Running mean avoids retaining each observation or overflowing an
        // integer sum even for the largest unsigned firmware counters.
        self.avg += (value as f64 - self.avg) / f64::from(self.count);
    }

    fn observe(slot: &mut Option<Self>, value: impl Into<i64>) {
        if let Some(summary) = slot {
            summary.push(value);
        } else {
            *slot = Some(Self::single(value));
        }
    }

    fn optional(slot: &mut Option<Self>, value: Option<impl Into<i64>>) {
        if let Some(value) = value {
            Self::observe(slot, value);
        }
    }

    fn axes(slot: &mut Option<[Self; 3]>, axes: Option<[i32; 3]>) {
        let Some(axes) = axes else {
            return;
        };
        if let Some(summaries) = slot {
            for (summary, value) in summaries.iter_mut().zip(axes) {
                summary.push(value);
            }
        } else {
            *slot = Some(axes.map(Self::single));
        }
    }
}

impl MinutePoint {
    pub(super) fn bucket(now: DateTime<Utc>) -> i64 {
        now.timestamp_millis().div_euclid(MINUTE_MS) * MINUTE_MS
    }

    pub(super) fn new(identity: Identity, now: DateTime<Utc>) -> Self {
        let bucket_start = DateTime::from_timestamp_millis(Self::bucket(now))
            .expect("UTC minute within current datetime range");
        Self {
            id: 0,
            bucket_start,
            first_received_at: now,
            last_received_at: now,
            identity,
            sample_count: 0,
            gap_count: 0,
            watchdog_failures: 0,
            brightness: None,
            light_pct: None,
            mcu_centi_c: None,
            mpu_centi_c: None,
            heap_used: None,
            heap_total: None,
            tasks: None,
            accel_mg: None,
            gyro_mdps: None,
        }
    }

    pub(super) fn record(&mut self, sample: Option<&PanelSample>, now: DateTime<Utc>) {
        self.first_received_at = self.first_received_at.min(now);
        self.last_received_at = self.last_received_at.max(now);
        let Some(sample) = sample else {
            self.gap_count = self.gap_count.saturating_add(1);
            return;
        };
        self.sample_count = self.sample_count.saturating_add(1);
        if !sample.watchdog {
            self.watchdog_failures = self.watchdog_failures.saturating_add(1);
        }
        MetricSummary::observe(&mut self.brightness, sample.brightness);
        MetricSummary::optional(&mut self.light_pct, sample.light_pct);
        MetricSummary::optional(&mut self.mcu_centi_c, sample.mcu_centi_c);
        MetricSummary::optional(&mut self.mpu_centi_c, sample.mpu_centi_c);
        MetricSummary::observe(&mut self.heap_used, sample.heap_used);
        MetricSummary::observe(&mut self.heap_total, sample.heap_total);
        MetricSummary::observe(&mut self.tasks, sample.tasks);
        MetricSummary::axes(&mut self.accel_mg, sample.accel_mg);
        MetricSummary::axes(&mut self.gyro_mdps, sample.gyro_mdps);
    }
}
