//! Incremental, bounded decoding. Register meanings are candidate S4 2.10 mappings,
//! not a claim that the attached monitor has been validated.
use serde::{Deserialize, Serialize};

pub const MAX_FRAME: usize = 256;
pub const PROFILE: &str = "s4-candidate-v3";
pub const V2_PROFILE: &str = "s4-candidate-v2";
pub const LEGACY_PROFILE: &str = "s4-candidate-v1";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    Paused {
        reason: String,
    },
    Resumed,
    ModeChanged {
        mode: String,
    },
    Connected,
    Disconnected {
        reason: String,
    },
    Model {
        model: u8,
        firmware: String,
    },
    StrokeStart,
    StrokeEnd,
    Pulses {
        count: u8,
    },
    Measurement {
        metric: String,
        value: f64,
        unit: String,
        address: String,
    },
    ReadResult {
        metric: String,
        raw: String,
        availability: crate::metrics::Availability,
    },
    CounterReset {
        previous_m: f64,
        current_m: f64,
    },
    Ack,
    DeviceError,
    Ping,
    Identity,
    Unknown {
        frame: String,
    },
    Malformed {
        reason: String,
        frame: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub sequence: u64,
    pub offset_us: u64,
    pub source: String,
    pub interpretation: String,
    pub event: Event,
}

#[derive(Default)]
pub struct Decoder {
    buffer: Vec<u8>,
    discarding: bool,
    legacy_speed: bool,
    historical: bool,
}

impl Decoder {
    /// Keep the recorded interpretation when replaying earlier captures.
    pub fn for_profile(profile: &str) -> Option<Self> {
        match profile {
            PROFILE => Some(Self::default()),
            V2_PROFILE => Some(Self {
                historical: true,
                ..Self::default()
            }),
            LEGACY_PROFILE => Some(Self {
                legacy_speed: true,
                historical: true,
                ..Self::default()
            }),
            _ => None,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<Event> {
        let mut events = Vec::new();
        for &byte in bytes {
            if byte == b'\r' || byte == b'\n' {
                if !self.buffer.is_empty() && !self.discarding {
                    let event = parse(&self.buffer, self.legacy_speed, self.historical);
                    if !self.historical
                        && let Event::Measurement { metric, value, .. } = &event
                    {
                        events.push(Event::ReadResult {
                            metric: metric.clone(),
                            raw: String::from_utf8_lossy(&self.buffer).into_owned(),
                            availability: if metric == "heart_rate" && *value == 0.0 {
                                crate::metrics::Availability::NoSignal
                            } else {
                                crate::metrics::Availability::Available
                            },
                        });
                    }
                    events.push(event);
                }
                self.buffer.clear();
                self.discarding = false;
            } else if !self.discarding {
                if self.buffer.len() == MAX_FRAME {
                    events.push(Event::Malformed {
                        reason: "frame exceeds 256 bytes; discarded until delimiter".into(),
                        frame: String::from_utf8_lossy(&self.buffer).into_owned(),
                    });
                    self.buffer.clear();
                    self.discarding = true;
                } else {
                    self.buffer.push(byte);
                }
            }
        }
        events
    }

    pub fn finish(&mut self) -> Option<Event> {
        let result = if self.buffer.is_empty() {
            None
        } else {
            Some(Event::Malformed {
                reason: "unterminated frame at stream boundary".into(),
                frame: String::from_utf8_lossy(&self.buffer).into_owned(),
            })
        };
        self.buffer.clear();
        self.discarding = false;
        result
    }
}

fn parse(bytes: &[u8], legacy_speed: bool, historical: bool) -> Event {
    let bad = |reason: &str| Event::Malformed {
        reason: reason.into(),
        frame: String::from_utf8_lossy(bytes).into_owned(),
    };
    if !bytes.is_ascii() || bytes.iter().any(|b| b.is_ascii_control()) {
        return bad("non-ASCII or control byte in frame");
    }
    let frame = std::str::from_utf8(bytes).expect("ASCII checked");
    match frame {
        "_WR_" => Event::Identity,
        "OK" => Event::Ack,
        "ERROR" => Event::DeviceError,
        "PING" => Event::Ping,
        "SS" => Event::StrokeStart,
        "SE" => Event::StrokeEnd,
        _ if frame.starts_with("IV") => {
            if bytes.len() != 7 || !bytes[2..].iter().all(u8::is_ascii_digit) {
                return bad("expected IV plus model digit and four firmware digits");
            }
            Event::Model {
                model: bytes[2] - b'0',
                firmware: format!("{}.{}", &frame[3..5], &frame[5..7]),
            }
        }
        _ if frame.starts_with("ID") => {
            let digits = match bytes.get(2) {
                Some(b'S') => 2,
                Some(b'D') => 4,
                Some(b'T') => 6,
                _ => return bad("invalid memory width"),
            };
            if bytes.len() != 6 + digits || !bytes[3..].iter().all(u8::is_ascii_hexdigit) {
                return bad("invalid memory address, value, or length");
            }
            let value = u32::from_str_radix(&frame[6..], 16).expect("hex checked") as f64;
            let address = frame[3..6].to_ascii_uppercase();
            if !historical && let Some(metric) = crate::metrics::by_address(&address) {
                if metric.width as u8 != bytes[2] {
                    return bad("registered read width mismatch");
                }
                return match metric.decode(&frame[6..]) {
                    Some(value) => Event::Measurement {
                        metric: metric.id.into(),
                        value,
                        unit: metric.unit.into(),
                        address,
                    },
                    None => bad("invalid registered payload encoding"),
                };
            }
            let mapping = match (address.as_str(), bytes[2]) {
                ("055", b'D') => Some(("distance", "m", 1.0)),
                ("1A9", b'S') => Some(("cadence", "spm", 1.0)),
                ("088", b'D') => Some(("monitor_estimated_power", "W", 1.0)),
                ("148", b'D') if legacy_speed => Some(("speed", "m/s", 0.01)),
                ("14A", b'D') if !legacy_speed => Some(("speed", "m/s", 0.01)),
                _ => None,
            };
            match mapping {
                Some((metric, unit, scale)) => Event::Measurement {
                    metric: metric.into(),
                    value: value * scale,
                    unit: unit.into(),
                    address,
                },
                None => Event::Unknown {
                    frame: frame.into(),
                },
            }
        }
        _ if frame.starts_with('P') => {
            if bytes.len() != 3 || !bytes[1..].iter().all(u8::is_ascii_hexdigit) {
                return bad("expected P plus two hexadecimal pulse digits");
            }
            Event::Pulses {
                count: u8::from_str_radix(&frame[1..], 16).expect("hex checked"),
            }
        }
        _ => Event::Unknown {
            frame: frame.into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v3_decodes_documented_payloads_without_reinterpreting_v2() {
        let mut decoder = Decoder::default();
        let events =
            decoder.push(b"IDS1E159\r\nIDS1E13B\r\nIDT08A001234\r\nIDS1A000\r\nIDS05500\r\n");
        assert!(events.iter().any(|e|matches!(e,Event::Measurement{metric,value,..} if metric=="clock_seconds" && *value==59.0)));
        assert!(events.iter().any(|e|matches!(e,Event::Measurement{metric,value,..} if metric=="calories" && *value==4660.0)));
        assert!(events.iter().any(|e|matches!(e,Event::ReadResult{metric,raw,availability:crate::metrics::Availability::NoSignal} if metric=="heart_rate" && raw=="IDS1A000")));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, Event::Malformed { .. }))
                .count(),
            2
        );
        let old = Decoder::for_profile(V2_PROFILE)
            .unwrap()
            .push(b"IDS1E159\nIDD148012C\nIDD14A012C\n");
        assert_eq!(
            old.iter()
                .filter(|e| matches!(e, Event::Unknown { .. }))
                .count(),
            2
        );
        assert!(!old.iter().any(|e| matches!(e, Event::ReadResult { .. })));
    }

    #[test]
    fn fragmentation_and_delimiters_do_not_change_events() {
        let traffic = b"_WR_\r\nIV40210\nSS\rSE\nP0A\nIDD0550064\nIDS1A918\nIDD14A012C\n";
        let expected = Decoder::default().push(traffic);
        for size in 1..traffic.len() {
            let mut decoder = Decoder::default();
            let actual: Vec<_> = traffic
                .chunks(size)
                .flat_map(|part| decoder.push(part))
                .collect();
            assert_eq!(actual, expected);
            assert!(decoder.finish().is_none());
        }
        assert!(expected.contains(&Event::Measurement {
            metric: "distance".into(),
            value: 100.0,
            unit: "m".into(),
            address: "055".into()
        }));
        assert!(expected.contains(&Event::Measurement {
            metric: "speed".into(),
            value: 3.0,
            unit: "m/s".into(),
            address: "14A".into()
        }));
    }

    #[test]
    fn speed_profile_selects_average_register_and_preserves_legacy_replays() {
        let traffic = b"IDD1480023\r\nIDD14A0097\r\n";
        for (profile, address, centimetres_per_second) in
            [(V2_PROFILE, "14A", 151.0), (LEGACY_PROFILE, "148", 35.0)]
        {
            let events = Decoder::for_profile(profile).unwrap().push(traffic);
            let measurements: Vec<_> = events
                .iter()
                .filter(|e| matches!(e, Event::Measurement { .. }))
                .collect();
            assert_eq!(
                measurements,
                vec![&Event::Measurement {
                    metric: "speed".into(),
                    value: centimetres_per_second * 0.01,
                    unit: "m/s".into(),
                    address: address.into()
                }]
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|e| matches!(e, Event::Unknown { .. }))
                    .count(),
                1
            );
        }
        assert!(Decoder::for_profile("unsupported").is_none());
    }

    #[test]
    fn corrupt_frames_recover_without_unbounded_buffering() {
        let mut decoder = Decoder::default();
        let mut bytes = vec![b'X'; 100_000];
        bytes.extend_from_slice(b"\nP\nIDS1A9ZZ\nIV4\n\xff\nSS\nNEW\nSE");
        let events = decoder.push(&bytes);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, Event::Malformed { .. }))
                .count(),
            5
        );
        assert!(events.contains(&Event::StrokeStart));
        assert!(events.contains(&Event::Unknown {
            frame: "NEW".into()
        }));
        assert!(matches!(decoder.finish(), Some(Event::Malformed { .. })));
        assert!(decoder.finish().is_none());
    }
}
