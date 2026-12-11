use crate::{
    capture::Direction,
    link::{Input, Packet},
};
use std::time::{Duration, Instant};

pub struct Simulator {
    pub cadence: f64,
    distance: f64,
    last_tick: Instant,
    next_sample: Instant,
    next_stroke: Instant,
    stroke_end: Option<Instant>,
}

impl Default for Simulator {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            cadence: 24.0,
            distance: 100.0,
            last_tick: now,
            next_sample: now,
            next_stroke: now,
            stroke_end: None,
        }
    }
}

impl Simulator {
    pub fn poll(&mut self) -> Vec<Packet> {
        let now = Instant::now();
        let speed = self.cadence / 8.0;
        self.distance += speed * now.duration_since(self.last_tick).as_secs_f64();
        self.last_tick = now;
        let mut bytes = Vec::new();
        if self.stroke_end.is_some_and(|end| now >= end) {
            bytes.extend_from_slice(b"SE\r\n");
            self.stroke_end = None;
        }
        if self.cadence > 0.0 && now >= self.next_stroke {
            bytes.extend_from_slice(b"SS\r\n");
            self.next_stroke = now + Duration::from_secs_f64(60.0 / self.cadence);
            self.stroke_end = Some(now + Duration::from_millis(700));
        }
        if now >= self.next_sample {
            bytes.extend_from_slice(
                format!(
                    "IDD055{:04X}\r\nIDS1A9{:02X}\r\nIDD14A{:04X}\r\nIDD088{:04X}\r\n",
                    (self.distance as u64 % 65536) as u16,
                    self.cadence.round() as u8,
                    (speed * 100.0).round() as u16,
                    (speed.powi(3) * 3.0).round() as u16
                )
                .as_bytes(),
            );
            self.next_sample = now + Duration::from_millis(250);
        }
        if bytes.is_empty() {
            Vec::new()
        } else {
            vec![Packet {
                at: now,
                input: Input::Bytes {
                    direction: Direction::Rx,
                    bytes,
                },
            }]
        }
    }
}
