use crate::protocol::{Event, Observation};
use serde::{Deserialize, Serialize};

pub const POLICY: &str = "s4-candidate-v2/active-stroke-timeout-5s/manual-pause";
const ACTIVE_TIMEOUT_US: u64 = 5_000_000;
// Polls are scheduled every second; longer silence breaks the observation segment.
pub const GAP_TIMEOUT_US: u64 = 3_000_000;

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub elapsed_s: f64,
    pub active_s: f64,
    pub observed_distance_m: f64,
    pub strokes: u64,
    pub average_pace_elapsed_s_per_500m: Option<f64>,
    pub average_cadence_active_spm: Option<f64>,
    pub gaps: u64,
    pub counter_resets: u64,
    pub malformed_frames: u64,
    #[serde(default)]
    pub measurement_samples: std::collections::BTreeMap<String, u64>,
    pub incomplete: bool,
}

#[derive(Default)]
pub struct Training {
    summary: Summary,
    last_time_us: u64,
    active_until_us: u64,
    connected: bool,
    distance_baseline: Option<f64>,
    strokes_available: bool,
    paused: bool,
    active_us: u64,
}

impl Training {
    pub fn tick(&mut self, offset_us: u64) {
        self.advance(offset_us);
    }

    fn advance(&mut self, time: u64) {
        if self.connected && !self.paused {
            let end = time.min(self.active_until_us);
            self.active_us = self
                .active_us
                .saturating_add(end.saturating_sub(self.last_time_us));
        }
        self.last_time_us = time;
        self.summary.elapsed_s = time as f64 / 1e6;
    }

    pub fn consume(&mut self, observation: &Observation) {
        self.advance(observation.offset_us);
        if let Event::Measurement { metric, .. } = &observation.event {
            *self
                .summary
                .measurement_samples
                .entry(metric.clone())
                .or_default() += 1;
        }
        match &observation.event {
            Event::Paused { .. } => {
                self.paused = true;
                self.distance_baseline = None;
                self.active_until_us = 0;
            }
            Event::Resumed => {
                self.paused = false;
                self.distance_baseline = None;
                self.active_until_us = 0;
            }
            Event::Connected => {
                self.connected = true;
                self.distance_baseline = None;
                self.active_until_us = 0;
            }
            Event::Disconnected { .. } => {
                self.connected = false;
                self.distance_baseline = None;
                self.active_until_us = 0;
                self.summary.gaps += 1;
                self.summary.incomplete = true;
            }
            Event::CounterReset { .. } => {
                self.distance_baseline = None;
                self.summary.counter_resets += 1;
                self.summary.incomplete = true;
            }
            Event::StrokeStart if self.connected && !self.paused => {
                self.summary.strokes += 1;
                self.strokes_available = true;
                self.active_until_us = observation.offset_us.saturating_add(ACTIVE_TIMEOUT_US);
            }
            Event::Measurement { metric, value, .. }
                if self.connected && !self.paused && metric == "distance" =>
            {
                if let Some(previous) = self.distance_baseline {
                    let delta = value - previous;
                    if delta >= 0.0 {
                        self.summary.observed_distance_m += delta;
                        if delta > 0.0 && !self.strokes_available {
                            // No retrospective allocation across the polling interval.
                            self.active_until_us =
                                observation.offset_us.saturating_add(ACTIVE_TIMEOUT_US);
                        }
                    }
                }
                self.distance_baseline = Some(*value);
            }
            Event::Malformed { .. } => self.summary.malformed_frames += 1,
            _ => {}
        }
    }

    pub fn snapshot(&self) -> Summary {
        let mut summary = self.summary.clone();
        summary.active_s = self.active_us as f64 / 1e6;
        // A handshake-only capture cannot establish even a stationary distance
        // interval. Keep zero accumulated distance distinguishable from coverage.
        if summary
            .measurement_samples
            .get("distance")
            .copied()
            .unwrap_or(0)
            < 2
        {
            summary.incomplete = true;
        }
        summary.average_pace_elapsed_s_per_500m = (summary.observed_distance_m > 0.0)
            .then(|| summary.elapsed_s * 500.0 / summary.observed_distance_m);
        summary.average_cadence_active_spm = (summary.active_s > 0.0 && self.strokes_available)
            .then(|| summary.strokes as f64 * 60.0 / summary.active_s);
        summary
    }

    pub fn finish(&mut self, offset_us: u64) {
        self.advance(offset_us);
        self.connected = false;
        self.active_until_us = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn feed(training: &mut Training, seconds: u64, event: Event) {
        training.consume(&Observation {
            sequence: 0,
            offset_us: seconds * 1_000_000,
            source: "synthetic".into(),
            interpretation: "candidate".into(),
            event,
        });
    }
    fn distance(value: f64) -> Event {
        Event::Measurement {
            metric: "distance".into(),
            value,
            unit: "m".into(),
            address: "055".into(),
        }
    }

    #[test]
    fn time_distance_and_gaps_are_independent() {
        let mut training = Training::default();
        feed(&mut training, 0, Event::Connected);
        feed(&mut training, 0, distance(100.0));
        feed(&mut training, 1, Event::StrokeStart);
        feed(&mut training, 4, Event::StrokeStart);
        feed(&mut training, 5, distance(120.0));
        feed(
            &mut training,
            6,
            Event::Disconnected {
                reason: "test".into(),
            },
        );
        feed(&mut training, 20, Event::Connected);
        feed(&mut training, 20, distance(200.0));
        feed(&mut training, 21, distance(210.0));
        training.finish(30_000_000);
        let summary = training.snapshot();
        assert_eq!(summary.observed_distance_m, 30.0);
        assert_eq!(summary.elapsed_s, 30.0);
        assert_eq!(summary.active_s, 5.0);
        assert_eq!(summary.strokes, 2);
        assert_eq!(summary.average_pace_elapsed_s_per_500m, Some(500.0));
        assert!(summary.incomplete);
    }

    #[test]
    fn inactivity_caps_active_time_and_stationary_pace_is_missing() {
        let mut training = Training::default();
        feed(&mut training, 0, Event::Connected);
        feed(&mut training, 2, Event::StrokeStart);
        training.finish(100_000_000);
        assert_eq!(training.snapshot().active_s, 5.0);
        assert_eq!(training.snapshot().average_pace_elapsed_s_per_500m, None);
        assert!(training.snapshot().incomplete);
        assert!(training.snapshot().measurement_samples.is_empty());
    }

    #[test]
    fn pauses_keep_elapsed_time_but_exclude_rowing_and_rebase_distance() {
        let mut training = Training::default();
        feed(&mut training, 0, Event::Connected);
        feed(&mut training, 0, distance(100.0));
        feed(&mut training, 1, Event::StrokeStart);
        feed(&mut training, 1, distance(103.0));
        feed(
            &mut training,
            2,
            Event::Paused {
                reason: "manual".into(),
            },
        );
        feed(&mut training, 3, Event::StrokeStart);
        feed(&mut training, 4, distance(160.0));
        feed(
            &mut training,
            5,
            Event::ModeChanged {
                mode: "Focus".into(),
            },
        );
        feed(&mut training, 6, Event::Resumed);
        feed(&mut training, 6, distance(200.0));
        feed(&mut training, 7, Event::StrokeStart);
        feed(&mut training, 7, distance(203.0));
        training.finish(10_000_000);
        let summary = training.snapshot();
        assert_eq!(summary.observed_distance_m, 6.0);
        assert_eq!(summary.strokes, 2);
        assert_eq!(summary.elapsed_s, 10.0);
        assert_eq!(summary.active_s, 4.0);
        assert_eq!(summary.measurement_samples["distance"], 5);
    }

    #[test]
    fn mode_markers_do_not_change_summary_even_at_fractional_timestamps() {
        let rows = vec![
            (0, Event::Connected),
            (0, distance(100.0)),
            (100_001, Event::StrokeStart),
            (1_217_319, distance(110.0)),
        ];
        let mut with_modes = rows.clone();
        for offset in [200_003, 327_413, 1_000_017, 2_674_031, 3_499_931] {
            with_modes.push((
                offset,
                Event::ModeChanged {
                    mode: "Focus".into(),
                },
            ));
        }
        with_modes.sort_by_key(|row| row.0);
        let run = |rows: Vec<(u64, Event)>| {
            let mut training = Training::default();
            for (offset_us, event) in rows {
                training.consume(&Observation {
                    sequence: 0,
                    offset_us,
                    event,
                    source: "synthetic".into(),
                    interpretation: "test".into(),
                });
            }
            training.finish(3_951_259);
            training.snapshot()
        };
        assert_eq!(run(rows), run(with_modes));
    }
}
