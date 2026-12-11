//! Presentation smoothing only. Training always receives the original observations.
use crate::protocol::{Event, Observation};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveMetrics {
    #[serde(default)]
    pub speed_m_s: Option<f64>,
    #[serde(default)]
    pub heart_rate_bpm: Option<f64>,
    pub cadence_spm: Option<f64>,
    pub pace_s_per_500m: Option<f64>,
    pub estimated_power_w: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawReading {
    #[serde(default)]
    pub raw: String,
    #[serde(default)]
    pub timestamp_us: Option<u64>,
    #[serde(default)]
    pub availability: crate::metrics::Availability,
    pub value: f64,
    pub unit: String,
    pub address: String,
    pub age_ms: u64,
}

#[derive(Default)]
pub struct LiveValues {
    values: BTreeMap<String, VecDeque<(u64, f64)>>,
    latest: BTreeMap<String, (u64, RawReading)>,
    starts: u64,
    ends: u64,
    pulses: u64,
    stroke_start: Option<u64>,
    stroke_end: Option<u64>,
}

impl LiveValues {
    pub fn clear(&mut self) {
        self.values.clear();
        self.latest.clear();
        self.starts = 0;
        self.ends = 0;
        self.pulses = 0;
        self.stroke_start = None;
        self.stroke_end = None;
    }

    pub fn observe(&mut self, observation: &Observation) {
        match &observation.event {
            Event::ReadResult {
                metric,
                raw,
                availability,
            } => {
                let m = crate::metrics::by_id(metric);
                let entry = self.latest.entry(metric.clone()).or_insert_with(|| {
                    (
                        observation.offset_us,
                        RawReading {
                            value: 0.0,
                            unit: m.map_or("", |m| m.unit).into(),
                            address: m.map_or("", |m| m.address).into(),
                            age_ms: 0,
                            raw: String::new(),
                            timestamp_us: None,
                            availability: *availability,
                        },
                    )
                });
                entry.1.raw = raw.clone();
                entry.1.availability = *availability;
                if *availability != crate::metrics::Availability::Available
                    && *availability != crate::metrics::Availability::NoSignal
                {
                    self.values.remove(metric);
                    if metric == "speed" {
                        self.values.remove("pace");
                        if let Some((_, pace)) = self.latest.get_mut("pace") {
                            pace.availability = *availability;
                        }
                    }
                }
            }
            Event::StrokeStart => {
                self.starts += 1;
                self.derived(observation, "received_starts", self.starts as f64, "events");
                if let Some(end) = self.stroke_end.take()
                    && observation.offset_us > end
                {
                    self.derived(
                        observation,
                        "recovery_estimate",
                        (observation.offset_us - end) as f64 / 1e6,
                        "s · event estimate",
                    );
                }
                self.stroke_start = if self.stroke_start.is_some() {
                    None
                } else {
                    Some(observation.offset_us)
                };
            }
            Event::StrokeEnd => {
                self.ends += 1;
                self.derived(observation, "received_ends", self.ends as f64, "events");
                if let Some(start) = self.stroke_start.take()
                    && observation.offset_us > start
                {
                    self.derived(
                        observation,
                        "drive_estimate",
                        (observation.offset_us - start) as f64 / 1e6,
                        "s · event estimate",
                    );
                    self.stroke_end = Some(observation.offset_us);
                } else {
                    self.stroke_end = None;
                }
            }
            Event::Pulses { count } => {
                self.pulses += *count as u64;
                self.derived(observation, "received_pulses", self.pulses as f64, "pulses");
            }

            Event::Measurement {
                metric,
                value,
                unit,
                address,
            } => {
                self.latest.insert(
                    metric.clone(),
                    (
                        observation.offset_us,
                        RawReading {
                            raw: self
                                .latest
                                .get(metric)
                                .map(|(_, r)| r.raw.clone())
                                .unwrap_or_default(),
                            timestamp_us: Some(observation.offset_us),
                            availability: if metric == "heart_rate" && *value == 0.0 {
                                crate::metrics::Availability::NoSignal
                            } else {
                                crate::metrics::Availability::Available
                            },
                            value: *value,
                            unit: unit.clone(),
                            address: address.clone(),
                            age_ms: 0,
                        },
                    ),
                );
                if metric == "speed" {
                    if *value > 0.0 {
                        self.derived(observation, "pace", 500.0 / value, "/500 m");
                    } else {
                        self.values.remove("pace");
                        self.latest.remove("pace");
                    }
                }
                let samples = self.values.entry(metric.clone()).or_default();
                samples.push_back((observation.offset_us, *value));
                while samples.len() > 128 {
                    samples.pop_front();
                }
            }
            Event::Connected | Event::CounterReset { .. } => self.clear(),
            Event::Disconnected { .. } => {
                self.values.clear();
                self.stroke_start = None;
                self.stroke_end = None;
                for (_, reading) in self.latest.values_mut() {
                    reading.availability = crate::metrics::Availability::Disconnected;
                }
            }
            _ => {}
        }
    }

    fn derived(&mut self, observation: &Observation, metric: &str, value: f64, unit: &str) {
        self.observe(&Observation {
            event: Event::Measurement {
                metric: metric.into(),
                value,
                unit: unit.into(),
                address: "event".into(),
            },
            ..observation.clone()
        });
    }

    pub fn snapshot(&self, now_us: u64, window_s: f64) -> LiveMetrics {
        let average = |metric: &str| {
            let samples = self.values.get(metric)?;
            let latest = samples.back()?;
            if metric == "heart_rate" && latest.1 == 0.0 {
                return None;
            }
            if now_us.saturating_sub(latest.0) > 3_000_000 {
                return None;
            }
            if window_s <= 0.0 {
                return Some(latest.1);
            }
            let window_us = (window_s.clamp(1.0, 10.0) * 1e6) as u64;
            let filtered: Vec<_> = samples
                .iter()
                .filter(|s| now_us.saturating_sub(s.0) <= window_us)
                .collect();
            if filtered.is_empty() {
                return None;
            }
            Some(filtered.iter().map(|s| s.1).sum::<f64>() / filtered.len() as f64)
        };
        LiveMetrics {
            speed_m_s: average("speed"),
            heart_rate_bpm: average("heart_rate").filter(|v| *v > 0.0),
            cadence_spm: average("cadence"),
            pace_s_per_500m: average("speed")
                .filter(|speed| *speed > 0.0)
                .map(|speed| 500.0 / speed),
            estimated_power_w: average("monitor_estimated_power"),
        }
    }

    pub fn raw(&self, now_us: u64) -> BTreeMap<String, RawReading> {
        let mut result: BTreeMap<String, RawReading> = crate::metrics::REGISTRY
            .iter()
            .map(|m| {
                (
                    m.id.into(),
                    RawReading {
                        value: 0.0,
                        unit: m.unit.into(),
                        address: m.address.into(),
                        age_ms: 0,
                        raw: String::new(),
                        timestamp_us: None,
                        availability: crate::metrics::Availability::Awaiting,
                    },
                )
            })
            .collect();
        for (metric, (offset, reading)) in &self.latest {
            let mut reading = reading.clone();
            reading.age_ms = now_us.saturating_sub(*offset) / 1000;
            if reading.age_ms > 3000
                && matches!(
                    reading.availability,
                    crate::metrics::Availability::Available
                        | crate::metrics::Availability::NoSignal
                )
            {
                reading.availability = crate::metrics::Availability::Stale;
            }
            result.insert(metric.clone(), reading);
        }
        result
    }
}

pub fn duration_text(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

pub fn pace_text(pace: Option<f64>) -> String {
    pace.filter(|p| p.is_finite() && *p > 0.0)
        .map(|p| duration_text(p.round()))
        .unwrap_or_else(|| "—".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn smoothing_expires_without_changing_training_samples() {
        let mut values = LiveValues::default();
        for (offset, value) in [(0, 20.0), (1_000_000, 24.0), (2_000_000, 28.0)] {
            values.observe(&Observation {
                sequence: 0,
                offset_us: offset,
                source: "synthetic".into(),
                interpretation: "test".into(),
                event: Event::Measurement {
                    metric: "cadence".into(),
                    value,
                    unit: "spm".into(),
                    address: "1A9".into(),
                },
            });
        }
        assert_eq!(values.snapshot(2_000_000, 3.0).cadence_spm, Some(24.0));
        assert_eq!(values.snapshot(2_000_000, 0.0).cadence_spm, Some(28.0));
        assert_eq!(values.raw(2_100_000)["cadence"].age_ms, 100);
        assert_eq!(values.snapshot(6_000_000, 3.0).cadence_spm, None);
        values.clear();
        assert_eq!(values.snapshot(2_000_000, 3.0).cadence_spm, None);
        assert_eq!(pace_text(Some(119.6)), "2:00");
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphSample {
    pub offset_us: u64,
    pub metrics: LiveMetrics,
    pub paused: bool,
    pub generation: u64,
}
#[derive(Default)]
pub struct GraphHistory {
    pub samples: VecDeque<GraphSample>,
    generation: u64,
}
impl GraphHistory {
    pub fn clear(&mut self) {
        self.samples.clear();
        self.generation += 1;
    }
    pub fn gap(&mut self) {
        self.generation += 1;
    }
    pub fn push(&mut self, offset_us: u64, metrics: LiveMetrics, paused: bool) {
        if self
            .samples
            .back()
            .is_some_and(|s| offset_us.saturating_sub(s.offset_us) < 100_000)
        {
            return;
        }
        self.samples.push_back(GraphSample {
            offset_us,
            metrics,
            paused,
            generation: self.generation,
        });
        while self.samples.len() > 600
            || self
                .samples
                .front()
                .is_some_and(|s| offset_us.saturating_sub(s.offset_us) >= 60_000_000)
        {
            self.samples.pop_front();
        }
    }
}

#[cfg(test)]
mod graph_tests {
    use super::*;
    use crate::metrics::Availability;
    fn event(at: u64, event: Event) -> Observation {
        Observation {
            sequence: 0,
            offset_us: at,
            source: "test".into(),
            interpretation: "test".into(),
            event,
        }
    }
    #[test]
    fn graphs_are_bounded_chronological_and_keep_pauses_and_gaps() {
        let mut graphs = GraphHistory::default();
        for i in 0..1000 {
            graphs.push(
                i * 100_000,
                LiveMetrics {
                    cadence_spm: Some(i as f64),
                    ..Default::default()
                },
                i > 500,
            );
        }
        assert_eq!(graphs.samples.len(), 600);
        assert_eq!(graphs.samples.front().unwrap().offset_us, 40_000_000);
        assert_eq!(
            graphs.samples.back().unwrap().metrics.cadence_spm,
            Some(999.0)
        );
        assert!(graphs.samples.back().unwrap().paused);
        let old = graphs.samples.back().unwrap().generation;
        graphs.gap();
        graphs.push(100_000_000, LiveMetrics::default(), false);
        assert_ne!(graphs.samples.back().unwrap().generation, old);
        graphs.clear();
        assert!(graphs.samples.is_empty());
    }
    #[test]
    fn no_signal_zero_unavailable_and_ordered_stroke_pairs() {
        let mut live = LiveValues::default();
        assert_eq!(
            live.raw(0)["heart_rate"].availability,
            Availability::Awaiting
        );
        for metric in ["heart_rate", "cadence"] {
            live.observe(&event(
                0,
                Event::Measurement {
                    metric: metric.into(),
                    value: 0.0,
                    unit: "test".into(),
                    address: String::new(),
                },
            ));
        }
        assert_eq!(
            live.raw(0)["heart_rate"].availability,
            Availability::NoSignal
        );
        assert_eq!(live.snapshot(0, 0.0).cadence_spm, Some(0.0));
        assert_eq!(live.snapshot(0, 0.0).heart_rate_bpm, None);
        live.observe(&event(1, Event::StrokeEnd));
        assert!(live.raw(1)["drive_estimate"].timestamp_us.is_none());
        live.observe(&event(1_000_000, Event::StrokeStart));
        live.observe(&event(1_700_000, Event::StrokeEnd));
        assert_eq!(live.raw(1_700_000)["drive_estimate"].value, 0.7);
        live.observe(&event(
            2_000_000,
            Event::Disconnected {
                reason: "test".into(),
            },
        ));
        live.observe(&event(3_000_000, Event::StrokeStart));
        assert!(
            live.raw(3_000_000)["recovery_estimate"]
                .timestamp_us
                .is_none()
        );
        live.observe(&event(
            3_100_000,
            Event::ReadResult {
                metric: "cadence".into(),
                raw: "ERROR".into(),
                availability: Availability::Unsupported,
            },
        ));
        assert_eq!(live.snapshot(3_100_000, 0.0).cadence_spm, None);
    }
}
