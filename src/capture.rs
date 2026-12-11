//! Versioned JSONL captures retain exact serial chunks, directions, and host timing.
use crate::{
    protocol::{Decoder, Event, Observation},
    training::{GAP_TIMEOUT_US, Summary, Training},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, Write};

pub const FORMAT_VERSION: u32 = 4;
pub const MAX_RECORD_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    pub version: u32,
    pub source: Source,
    pub started_unix_ms: u64,
    pub device: String,
    pub baud: u32,
    pub profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware: Option<String>,
    #[serde(default, skip_serializing_if = "SessionPurpose::is_training")]
    pub purpose: SessionPurpose,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calculation_policy: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPurpose {
    #[default]
    Training,
    Diagnostic,
}
impl SessionPurpose {
    pub fn is_training(&self) -> bool {
        *self == Self::Training
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Training => "training",
            Self::Diagnostic => "diagnostic",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    HardwareUnverified,
    Synthetic,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Self::HardwareUnverified => "hardware_unverified",
            Self::Synthetic => "synthetic",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Rx,
    Tx,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Control {
    Pause { reason: String },
    Resume,
    Mode { mode: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Record {
    Header {
        metadata: Metadata,
    },
    Connection {
        offset_us: u64,
        connected: bool,
        reason: String,
    },
    Io {
        offset_us: u64,
        direction: Direction,
        bytes: Vec<u8>,
    },
    ReadResult {
        offset_us: u64,
        metric: String,
        raw: String,
        availability: crate::metrics::Availability,
    },
    Tick {
        offset_us: u64,
    },
    Control {
        offset_us: u64,
        command: Control,
    },
    Abort {
        offset_us: u64,
        reason: String,
    },
    End {
        offset_us: u64,
        reason: String,
    },
}

impl Record {
    pub fn offset_us(&self) -> u64 {
        match self {
            Self::Header { .. } => 0,
            Self::Connection { offset_us, .. }
            | Self::Io { offset_us, .. }
            | Self::ReadResult { offset_us, .. }
            | Self::Tick { offset_us }
            | Self::Control { offset_us, .. }
            | Self::Abort { offset_us, .. }
            | Self::End { offset_us, .. } => *offset_us,
        }
    }
}

pub fn write_record(writer: &mut impl Write, record: &Record) -> Result<()> {
    serde_json::to_writer(&mut *writer, record)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

/// A killed process may leave one partial final line. No complete corrupt record
/// is silently skipped, and each allocation is bounded before parsing JSON.
pub fn read_record(reader: &mut impl BufRead) -> Result<Option<Record>> {
    let mut line = Vec::new();
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            // Partial tail has no durable record boundary.
            return Ok(None);
        }
        let count = chunk
            .iter()
            .position(|&b| b == b'\n')
            .map_or(chunk.len(), |i| i + 1);
        ensure!(
            line.len() + count <= MAX_RECORD_BYTES,
            "capture record exceeds size limit"
        );
        line.extend_from_slice(&chunk[..count]);
        reader.consume(count);
        if line.last() == Some(&b'\n') {
            return Ok(Some(
                serde_json::from_slice(&line).context("invalid complete capture record")?,
            ));
        }
    }
}

pub struct Processor {
    metadata: Metadata,
    decoder: Decoder,
    training: Training,
    sequence: u64,
    last_offset: u64,
    last_rx: Option<u64>,
    distance: Option<f64>,
    connected: bool,
    ended: bool,
    interrupted: bool,
    pub firmware: Option<(u8, String)>,
    pub observed_metrics: std::collections::BTreeSet<String>,
}

impl Processor {
    pub fn new(metadata: Metadata) -> Result<Self> {
        ensure!(
            (1..=FORMAT_VERSION).contains(&metadata.version),
            "unsupported capture version {}",
            metadata.version
        );
        let decoder = Decoder::for_profile(&metadata.profile)
            .context("unsupported interpretation profile")?;
        Ok(Self {
            metadata,
            decoder,
            training: Training::default(),
            sequence: 0,
            last_offset: 0,
            last_rx: None,
            distance: None,
            connected: false,
            ended: false,
            interrupted: false,
            firmware: None,
            observed_metrics: Default::default(),
        })
    }

    fn emit(&mut self, time: u64, event: Event, output: &mut Vec<Observation>) {
        let observation = Observation {
            sequence: self.sequence,
            offset_us: time,
            source: self.metadata.source.label().into(),
            interpretation: "candidate_unverified".into(),
            event,
        };
        self.sequence += 1;
        self.training.consume(&observation);
        output.push(observation);
    }

    fn boundary(
        &mut self,
        time: u64,
        connected: bool,
        reason: &str,
        output: &mut Vec<Observation>,
    ) {
        if let Some(partial) = self.decoder.finish() {
            self.emit(time, partial, output);
        }
        self.distance = None;
        self.last_rx = None;
        self.connected = connected;
        let event = if connected {
            Event::Connected
        } else {
            Event::Disconnected {
                reason: reason.into(),
            }
        };
        self.emit(time, event, output);
    }

    pub fn consume(&mut self, record: &Record) -> Result<Vec<Observation>> {
        ensure!(!self.ended, "record after capture end");
        ensure!(
            !matches!(record, Record::Header { .. }),
            "duplicate capture header"
        );
        let time = record.offset_us();
        ensure!(
            time >= self.last_offset,
            "capture timestamps moved backwards"
        );
        let mut output = Vec::new();
        if self.connected
            && let Some(last_rx) = self.last_rx
            && time > last_rx.saturating_add(GAP_TIMEOUT_US)
        {
            self.boundary(
                last_rx.saturating_add(GAP_TIMEOUT_US),
                false,
                "serial silence exceeded 3 seconds",
                &mut output,
            );
        }
        match record {
            Record::ReadResult {
                metric,
                raw,
                availability,
                ..
            } => {
                self.emit(
                    time,
                    Event::ReadResult {
                        metric: metric.clone(),
                        raw: raw.clone(),
                        availability: *availability,
                    },
                    &mut output,
                );
            }
            Record::Control { command, .. } => {
                let event = match command {
                    Control::Pause { reason } => Event::Paused {
                        reason: reason.clone(),
                    },
                    Control::Resume => Event::Resumed,
                    Control::Mode { mode } => Event::ModeChanged { mode: mode.clone() },
                };
                self.emit(time, event, &mut output);
            }
            Record::Connection {
                connected, reason, ..
            } => {
                if *connected || self.connected {
                    self.boundary(time, *connected, reason, &mut output);
                }
            }
            Record::Io {
                direction: Direction::Rx,
                bytes,
                ..
            } => {
                if !self.connected {
                    self.boundary(time, true, "traffic resumed", &mut output);
                }
                self.last_rx = Some(time);
                for event in self.decoder.push(bytes) {
                    if let Event::Measurement { metric, value, .. } = &event {
                        self.observed_metrics.insert(metric.clone());
                        if metric == "distance" {
                            if let Some(previous) = self.distance
                                && *value < previous
                            {
                                self.emit(
                                    time,
                                    Event::CounterReset {
                                        previous_m: previous,
                                        current_m: *value,
                                    },
                                    &mut output,
                                );
                            }
                            self.distance = Some(*value);
                        }
                    }
                    if let Event::Model { model, firmware } = &event {
                        self.firmware = Some((*model, firmware.clone()));
                    }
                    self.emit(time, event, &mut output);
                }
            }
            Record::End { .. } | Record::Abort { .. } => {
                if let Some(partial) = self.decoder.finish() {
                    self.emit(time, partial, &mut output);
                }
                self.training.finish(time);
                self.ended = true;
                self.interrupted = matches!(record, Record::Abort { .. });
            }
            Record::Io { .. } | Record::Tick { .. } => {}
            Record::Header { .. } => bail!("duplicate capture header"),
        }
        self.training.tick(time);
        self.last_offset = time;
        Ok(output)
    }

    pub fn summary(&self) -> Summary {
        self.training.snapshot()
    }
    pub fn ended(&self) -> bool {
        self.ended
    }
    pub fn interrupted(&self) -> bool {
        self.interrupted
    }

    pub fn interrupt(&mut self) -> Vec<Observation> {
        let mut observations = Vec::new();
        if let Some(partial) = self.decoder.finish() {
            self.emit(self.last_offset, partial, &mut observations);
        }
        self.training.finish(self.last_offset);
        observations
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_tail_is_recoverable_but_complete_corruption_is_not() {
        assert!(read_record(&mut &b"{partial"[..]).unwrap().is_none());
        assert!(read_record(&mut &b"{invalid}\n"[..]).is_err());
        assert!(read_record(&mut &vec![b'x'; MAX_RECORD_BYTES + 1][..]).is_err());
    }
}
