//! Documented S4 read registry. Candidate units are deliberately explicit.
use serde::{Deserialize, Serialize};

pub const REGISTRY_ID: &str = "s4-documented-v1";
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub enum Encoding {
    Hex,
    DisplayDecimal,
    Flags,
    Derived,
}
#[derive(Debug, Clone, Serialize)]
pub struct Metric {
    pub id: &'static str,
    pub label: &'static str,
    pub address: &'static str,
    pub width: char,
    pub encoding: Encoding,
    pub scale: f64,
    pub unit: &'static str,
    pub group: &'static str,
    pub core: bool,
    pub verification: &'static str,
}
impl Metric {
    pub fn command(&self) -> Vec<u8> {
        format!("IR{}{}\r\n", self.width, self.address).into_bytes()
    }
    pub fn decode(&self, payload: &str) -> Option<f64> {
        let digits = match self.width {
            'S' => 2,
            'D' => 4,
            'T' => 6,
            _ => return None,
        };
        if payload.len() != digits {
            return None;
        }
        let radix = if self.encoding == Encoding::DisplayDecimal {
            10
        } else {
            16
        };
        if !payload.bytes().all(|b| {
            if radix == 10 {
                b.is_ascii_digit()
            } else {
                b.is_ascii_hexdigit()
            }
        }) {
            return None;
        }
        let n = u32::from_str_radix(payload, radix).ok()?;
        let maximum = match self.id {
            "clock_seconds" | "clock_minutes" => Some(59),
            "clock_fraction" | "clock_hours" | "countdown_fraction" => Some(9),
            _ => None,
        };
        if maximum.is_some_and(|max| n > max) {
            return None;
        }
        Some(n as f64 * self.scale)
    }
}
macro_rules! metric {
    ($id:literal,$label:literal,$addr:literal,$width:literal,$enc:ident,$scale:literal,$unit:literal,$group:literal,$core:literal) => {
        Metric {
            id: $id,
            label: $label,
            address: $addr,
            width: $width,
            encoding: Encoding::$enc,
            scale: $scale,
            unit: $unit,
            group: $group,
            core: $core,
            verification: "Candidate; not verified on attached S4",
        }
    };
}
pub static REGISTRY: &[Metric] = &[
    metric!(
        "pace",
        "Pace",
        "",
        '-',
        Derived,
        1.0,
        "/500 m",
        "Live measurements",
        false
    ),
    metric!(
        "received_starts",
        "Received stroke starts",
        "",
        '-',
        Derived,
        1.0,
        "events",
        "Stroke / pulse information",
        false
    ),
    metric!(
        "received_ends",
        "Received stroke ends",
        "",
        '-',
        Derived,
        1.0,
        "events",
        "Stroke / pulse information",
        false
    ),
    metric!(
        "received_pulses",
        "Received pulses",
        "",
        '-',
        Derived,
        1.0,
        "pulses",
        "Stroke / pulse information",
        false
    ),
    metric!(
        "drive_estimate",
        "Drive estimate",
        "",
        '-',
        Derived,
        1.0,
        "s · event estimate",
        "Stroke / pulse information",
        false
    ),
    metric!(
        "recovery_estimate",
        "Recovery estimate",
        "",
        '-',
        Derived,
        1.0,
        "s · event estimate",
        "Stroke / pulse information",
        false
    ),
    metric!(
        "cadence",
        "Cadence",
        "1A9",
        'S',
        Hex,
        1.0,
        "spm",
        "Live measurements",
        true
    ),
    metric!(
        "speed",
        "Averaged speed",
        "14A",
        'D',
        Hex,
        0.01,
        "m/s",
        "Live measurements",
        true
    ),
    metric!(
        "monitor_estimated_power",
        "Estimated power",
        "088",
        'D',
        Hex,
        1.0,
        "W",
        "Live measurements",
        true
    ),
    metric!(
        "heart_rate",
        "Heart rate",
        "1A0",
        'S',
        Hex,
        1.0,
        "bpm",
        "Live measurements",
        true
    ),
    metric!(
        "instantaneous_speed",
        "Instantaneous speed",
        "148",
        'D',
        Hex,
        0.01,
        "candidate m/s",
        "Live measurements",
        true
    ),
    metric!(
        "monitor_strokes",
        "Monitor strokes",
        "140",
        'D',
        Hex,
        1.0,
        "strokes",
        "Stroke / pulse information",
        true
    ),
    metric!(
        "distance",
        "S4 accumulated distance",
        "055",
        'D',
        Hex,
        1.0,
        "m",
        "Monitor counters / clocks",
        true
    ),
    metric!(
        "calories",
        "Calories",
        "08A",
        'T',
        Hex,
        1.0,
        "candidate kcal raw",
        "Live measurements",
        false
    ),
    metric!(
        "stored_speed",
        "Stored speed values",
        "14C",
        'S',
        Hex,
        1.0,
        "count",
        "Live measurements",
        false
    ),
    metric!(
        "projected_speed",
        "Projected speed",
        "14D",
        'D',
        Hex,
        0.01,
        "candidate m/s",
        "Live measurements",
        false
    ),
    metric!(
        "display_mph",
        "Display speed",
        "1A3",
        'D',
        Hex,
        1.0,
        "raw; candidate mph",
        "Live measurements",
        false
    ),
    metric!(
        "stroke_average",
        "Stroke timing",
        "142",
        'S',
        Hex,
        0.025,
        "candidate s",
        "Stroke / pulse information",
        false
    ),
    metric!(
        "stroke_pull",
        "Pull timing",
        "143",
        'S',
        Hex,
        0.025,
        "candidate s",
        "Stroke / pulse information",
        false
    ),
    metric!(
        "distance_fraction",
        "Distance fraction",
        "054",
        'S',
        Hex,
        0.1,
        "m",
        "Monitor counters / clocks",
        false
    ),
    metric!(
        "display_distance",
        "Displayed distance",
        "057",
        'D',
        Hex,
        1.0,
        "candidate m",
        "Monitor counters / clocks",
        false
    ),
    metric!(
        "test_count",
        "Test count",
        "059",
        'S',
        Hex,
        1.0,
        "raw",
        "Monitor counters / clocks",
        false
    ),
    metric!(
        "countdown_fraction",
        "Countdown fraction",
        "05A",
        'S',
        Hex,
        0.1,
        "candidate s",
        "Monitor counters / clocks",
        false
    ),
    metric!(
        "countdown",
        "Countdown",
        "05B",
        'D',
        Hex,
        1.0,
        "raw; candidate s",
        "Monitor counters / clocks",
        false
    ),
    metric!(
        "total_distance_fraction",
        "Stored distance fraction",
        "080",
        'S',
        Hex,
        0.1,
        "candidate m",
        "Monitor counters / clocks",
        false
    ),
    metric!(
        "total_distance",
        "Stored distance",
        "081",
        'D',
        Hex,
        1.0,
        "candidate m",
        "Monitor counters / clocks",
        false
    ),
    metric!(
        "pins_per_distance",
        "Pins per distance",
        "083",
        'S',
        Hex,
        1.0,
        "raw",
        "Monitor counters / clocks",
        false
    ),
    metric!(
        "pulse_distance",
        "Pulse distance",
        "084",
        'S',
        Hex,
        1.0,
        "raw",
        "Monitor counters / clocks",
        false
    ),
    metric!(
        "clock_fraction",
        "Clock tenths",
        "1E0",
        'S',
        DisplayDecimal,
        0.1,
        "s",
        "Monitor counters / clocks",
        false
    ),
    metric!(
        "clock_seconds",
        "Clock seconds",
        "1E1",
        'S',
        DisplayDecimal,
        1.0,
        "s",
        "Monitor counters / clocks",
        false
    ),
    metric!(
        "clock_minutes",
        "Clock minutes",
        "1E2",
        'S',
        DisplayDecimal,
        1.0,
        "min",
        "Monitor counters / clocks",
        false
    ),
    metric!(
        "clock_hours",
        "Clock hours",
        "1E3",
        'S',
        DisplayDecimal,
        1.0,
        "h",
        "Monitor counters / clocks",
        false
    ),
    metric!(
        "screen_mode",
        "Screen mode",
        "00D",
        'S',
        Hex,
        1.0,
        "raw",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "screen_submode",
        "Screen submode",
        "00E",
        'S',
        Hex,
        1.0,
        "raw",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "screen_interval",
        "Screen interval",
        "00F",
        'S',
        Hex,
        1.0,
        "raw",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "workout_flags",
        "Workout flags",
        "03E",
        'S',
        Flags,
        1.0,
        "bits",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "status_flags",
        "Work / rest / battery / PC flags",
        "049",
        'S',
        Flags,
        1.0,
        "bits",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "tank_volume",
        "Tank volume",
        "0A9",
        'S',
        Hex,
        1.0,
        "candidate L",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "workout_time",
        "Workout time total",
        "1E8",
        'D',
        Hex,
        1.0,
        "raw; candidate 25 ms ticks",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "workout_speed",
        "Workout speed total",
        "1EA",
        'D',
        Hex,
        1.0,
        "raw",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "workout_strokes",
        "Workout stroke total",
        "1EC",
        'D',
        Hex,
        1.0,
        "strokes",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "workout_limit",
        "Workout limit",
        "1EE",
        'D',
        Hex,
        1.0,
        "raw; mode dependent",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "interval_count",
        "Interval count",
        "1D9",
        'S',
        Hex,
        1.0,
        "count",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "work1",
        "Interval 1 work",
        "1B0",
        'D',
        Hex,
        1.0,
        "raw; mode dependent",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "rest1",
        "Interval 1 rest",
        "1B2",
        'D',
        Hex,
        1.0,
        "raw; candidate 25 ms ticks",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "work2",
        "Interval 2 work",
        "1B4",
        'D',
        Hex,
        1.0,
        "raw; mode dependent",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "rest2",
        "Interval 2 rest",
        "1B6",
        'D',
        Hex,
        1.0,
        "raw; candidate 25 ms ticks",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "work3",
        "Interval 3 work",
        "1B8",
        'D',
        Hex,
        1.0,
        "raw; mode dependent",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "rest3",
        "Interval 3 rest",
        "1BA",
        'D',
        Hex,
        1.0,
        "raw; candidate 25 ms ticks",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "work4",
        "Interval 4 work",
        "1BC",
        'D',
        Hex,
        1.0,
        "raw; mode dependent",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "rest4",
        "Interval 4 rest",
        "1BE",
        'D',
        Hex,
        1.0,
        "raw; candidate 25 ms ticks",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "work5",
        "Interval 5 work",
        "1C0",
        'D',
        Hex,
        1.0,
        "raw; mode dependent",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "rest5",
        "Interval 5 rest",
        "1C2",
        'D',
        Hex,
        1.0,
        "raw; candidate 25 ms ticks",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "work6",
        "Interval 6 work",
        "1C4",
        'D',
        Hex,
        1.0,
        "raw; mode dependent",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "rest6",
        "Interval 6 rest",
        "1C6",
        'D',
        Hex,
        1.0,
        "raw; candidate 25 ms ticks",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "work7",
        "Interval 7 work",
        "1C8",
        'D',
        Hex,
        1.0,
        "raw; mode dependent",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "rest7",
        "Interval 7 rest",
        "1CA",
        'D',
        Hex,
        1.0,
        "raw; candidate 25 ms ticks",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "work8",
        "Interval 8 work",
        "1CC",
        'D',
        Hex,
        1.0,
        "raw; mode dependent",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "rest8",
        "Interval 8 rest",
        "1CE",
        'D',
        Hex,
        1.0,
        "raw; candidate 25 ms ticks",
        "Workout / status / configuration",
        false
    ),
    metric!(
        "work9",
        "Interval 9 work",
        "1D0",
        'D',
        Hex,
        1.0,
        "raw; mode dependent",
        "Workout / status / configuration",
        false
    ),
];

pub fn by_id(id: &str) -> Option<&'static Metric> {
    REGISTRY.iter().find(|m| m.id == id)
}
pub fn by_address(address: &str) -> Option<&'static Metric> {
    REGISTRY.iter().find(|m| m.address == address)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    #[default]
    Awaiting,
    Available,
    NoSignal,
    Stale,
    Unsupported,
    Timeout,
    Malformed,
    Disconnected,
}

pub fn flags(id: &str, value: u32) -> String {
    let names = if id == "status_flags" {
        [
            "work",
            "rest",
            "low battery",
            "PC",
            "line",
            "countdown",
            "count up",
            "count down",
        ]
    } else {
        [
            "HR zone",
            "intensity zone",
            "stroke zone",
            "prognostics",
            "distance",
            "duration",
            "distance interval",
            "duration interval",
        ]
    };
    names
        .iter()
        .enumerate()
        .map(|(bit, name)| format!("{name}={}", (value >> bit) & 1))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn documented_widths_encoding_and_flags() {
        let mut ids = std::collections::BTreeSet::new();
        let mut addresses = std::collections::BTreeSet::new();
        for m in REGISTRY {
            assert!(ids.insert(m.id));
            if m.encoding == Encoding::Derived {
                continue;
            }
            assert!(addresses.insert(m.address));
            assert!(m.command().starts_with(b"IR"));
            assert_eq!(m.decode("0"), None);
            let digits = match m.width {
                'S' => 2,
                'D' => 4,
                'T' => 6,
                _ => panic!("width"),
            };
            assert_eq!(m.decode(&"0".repeat(digits)), Some(0.0));
        }
        assert_eq!(by_id("clock_seconds").unwrap().decode("59"), Some(59.0));
        assert_eq!(by_id("clock_seconds").unwrap().decode("3B"), None);
        assert_eq!(by_id("clock_seconds").unwrap().decode("60"), None);
        assert_eq!(by_id("cadence").unwrap().decode("18"), Some(24.0));
        assert_eq!(by_id("speed").unwrap().decode("012C"), Some(3.0));
        assert_eq!(by_id("calories").unwrap().width, 'T');
        assert!(flags("status_flags", 12).contains("low battery=1, PC=1"));
        assert!(flags("workout_flags", 0).contains("duration interval=0"));
    }
}
