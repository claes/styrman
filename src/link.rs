//! Non-destructive S4 connection state machine, polled only by the I/O worker.
use crate::{
    capture::Direction,
    device::Serial,
    metrics::{Availability, Metric, REGISTRY},
    protocol::{Decoder, Event},
};
use std::{
    collections::VecDeque,
    io,
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, PartialEq)]
pub enum LinkStatus {
    Disconnected(String),
    Connecting,
    Ready(String),
}

#[derive(Debug)]
pub enum Input {
    Connection {
        connected: bool,
        reason: String,
    },
    ReadResult {
        metric: String,
        raw: String,
        availability: Availability,
    },
    Bytes {
        direction: Direction,
        bytes: Vec<u8>,
    },
}

pub struct Packet {
    pub at: Instant,
    pub input: Input,
}

pub struct S4Link {
    path: PathBuf,
    port: Option<Serial>,
    decoder: Decoder,
    pub status: LinkStatus,
    queue: VecDeque<Vec<u8>>,
    next_command: Instant,
    retry_at: Instant,
    opened_at: Instant,
    last_rx: Instant,
    model_requested: bool,
    reads: ReadQueue,
    pub diagnostics: bool,
    blocked: bool,
}

impl S4Link {
    pub fn new(path: PathBuf) -> Self {
        let now = Instant::now();
        Self {
            path,
            port: None,
            decoder: Decoder::default(),
            status: LinkStatus::Connecting,
            queue: VecDeque::new(),
            next_command: now,
            retry_at: now,
            opened_at: now,
            last_rx: now,
            model_requested: false,
            reads: ReadQueue::new(now),
            diagnostics: false,
            blocked: false,
        }
    }

    fn lose(&mut self, reason: String, packets: &mut Vec<Packet>) {
        self.port = None;
        self.queue.clear();
        self.reads = ReadQueue::new(Instant::now());
        self.decoder = Decoder::default();
        self.status = LinkStatus::Disconnected(reason.clone());
        self.retry_at = Instant::now() + Duration::from_secs(1);
        packets.push(Packet {
            at: Instant::now(),
            input: Input::Connection {
                connected: false,
                reason,
            },
        });
    }

    pub fn poll(&mut self) -> Vec<Packet> {
        let mut packets = Vec::new();
        if self.port.is_none() {
            if self.blocked || Instant::now() < self.retry_at {
                return packets;
            }
            match Serial::open(&self.path) {
                Ok(port) => {
                    self.port = Some(port);
                    self.status = LinkStatus::Connecting;
                    self.opened_at = Instant::now();
                    self.last_rx = self.opened_at;
                    self.next_command = self.opened_at;
                    self.queue = VecDeque::from([b"USB\r\n".to_vec()]);
                    self.model_requested = false;
                    self.reads = ReadQueue::new(self.opened_at);
                    packets.push(Packet {
                        at: Instant::now(),
                        input: Input::Connection {
                            connected: true,
                            reason: "serial opened".into(),
                        },
                    });
                }
                Err(error) => {
                    self.status = LinkStatus::Disconnected(format!("{error:#}"));
                    self.retry_at = Instant::now() + Duration::from_secs(1);
                    return packets;
                }
            }
        }
        let mut lost = None;
        if let Some(port) = self.port.as_mut() {
            if Instant::now() >= self.next_command
                && let Some(mut command) = self.queue.pop_front()
            {
                match port.write(&command) {
                    Ok(0) => lost = Some("serial write returned zero".into()),
                    Ok(count) => {
                        if count == command.len() && self.reads.pending.is_some() {
                            self.reads.sent(Instant::now());
                        }
                        packets.push(Packet {
                            at: Instant::now(),
                            input: Input::Bytes {
                                direction: Direction::Tx,
                                bytes: command[..count].to_vec(),
                            },
                        });
                        if count < command.len() {
                            command.drain(..count);
                            self.queue.push_front(command);
                        }
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) =>
                    {
                        self.queue.push_front(command)
                    }
                    Err(error) => lost = Some(error.to_string()),
                }
                self.next_command = Instant::now() + Duration::from_millis(100);
            }
            if lost.is_none() {
                let mut bytes = [0; 4096];
                match port.read(&mut bytes) {
                    Ok(Some(0)) => lost = Some("end of serial stream".into()),
                    Ok(Some(count)) => {
                        self.last_rx = Instant::now();
                        packets.push(Packet {
                            at: self.last_rx,
                            input: Input::Bytes {
                                direction: Direction::Rx,
                                bytes: bytes[..count].to_vec(),
                            },
                        });
                        for event in self.decoder.push(&bytes[..count]) {
                            if let Some((metric, raw, availability)) = self.reads.reply(&event) {
                                packets.push(Packet {
                                    at: Instant::now(),
                                    input: Input::ReadResult {
                                        metric,
                                        raw,
                                        availability,
                                    },
                                });
                            }
                            match event {
                                Event::Identity if !self.model_requested => {
                                    self.queue.push_back(b"IV?\r\n".to_vec());
                                    self.model_requested = true;
                                }
                                Event::Model { model, firmware }
                                    if model == 4 && firmware == "02.10" =>
                                {
                                    self.status = LinkStatus::Ready(firmware);
                                }
                                Event::Model { model, firmware } => {
                                    self.blocked = true;
                                    lost = Some(format!(
                                        "S{model} firmware {firmware} is not supported for workouts"
                                    ));
                                }
                                _ => {}
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) => {}
                    Err(error) => lost = Some(error.to_string()),
                }
            }
        }
        if let Some(metric) = self.reads.expire(Instant::now()) {
            packets.push(Packet {
                at: Instant::now(),
                input: Input::ReadResult {
                    metric: metric.id.into(),
                    raw: String::new(),
                    availability: Availability::Timeout,
                },
            });
        }
        if matches!(self.status, LinkStatus::Ready(_))
            && self.queue.is_empty()
            && let Some(metric) = self.reads.next(Instant::now(), self.diagnostics)
        {
            self.queue.push_back(metric.command());
        }
        if self.status == LinkStatus::Connecting
            && self.opened_at.elapsed() > Duration::from_secs(5)
        {
            lost = Some("monitor identification timed out".into());
        } else if matches!(self.status, LinkStatus::Ready(_))
            && self.last_rx.elapsed() > Duration::from_secs(3)
        {
            lost = Some("no serial traffic for 3 seconds".into());
        }
        if let Some(reason) = lost {
            self.lose(reason, &mut packets);
        }
        packets
    }

    pub fn close(&mut self) -> Vec<Packet> {
        let mut packets = Vec::new();
        if let Some(port) = self.port.as_mut() {
            std::thread::sleep(self.next_command.saturating_duration_since(Instant::now()));
            let mut remaining = &b"EXIT\r\n"[..];
            let deadline = Instant::now() + Duration::from_millis(500);
            while !remaining.is_empty() && Instant::now() < deadline {
                match port.write(remaining) {
                    Ok(0) => break,
                    Ok(count) => {
                        packets.push(Packet {
                            at: Instant::now(),
                            input: Input::Bytes {
                                direction: Direction::Tx,
                                bytes: remaining[..count].to_vec(),
                            },
                        });
                        remaining = &remaining[count..];
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) =>
                    {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(_) => break,
                }
            }
        }
        self.port = None;
        self.status = LinkStatus::Disconnected("Disconnected".into());
        packets
    }
}

/// One outstanding read. Core deadlines take precedence over the optional queue.
pub struct ReadQueue {
    due: Vec<Instant>,
    pending: Option<(usize, Option<Instant>)>,
    retired: std::collections::BTreeSet<usize>,
    optional_index: usize,
    next_optional: Instant,
}
impl ReadQueue {
    pub fn new(now: Instant) -> Self {
        Self {
            due: vec![now; REGISTRY.len()],
            pending: None,
            retired: Default::default(),
            optional_index: 0,
            next_optional: now,
        }
    }
    pub fn next(&mut self, now: Instant, diagnostics: bool) -> Option<&'static Metric> {
        if self.pending.is_some() {
            return None;
        }
        let core = REGISTRY
            .iter()
            .enumerate()
            .filter(|(i, m)| m.core && !self.retired.contains(i) && self.due[*i] <= now)
            .min_by_key(|(i, _)| self.due[*i])
            .map(|(i, _)| i);
        let index = core.or_else(|| {
            if !diagnostics || now < self.next_optional {
                return None;
            }
            for _ in 0..REGISTRY.len() {
                let i = self.optional_index;
                self.optional_index = (i + 1) % REGISTRY.len();
                if !REGISTRY[i].core && REGISTRY[i].width != '-' && !self.retired.contains(&i) {
                    return Some(i);
                }
            }
            None
        })?;
        self.pending = Some((index, None));
        Some(&REGISTRY[index])
    }
    pub fn sent(&mut self, now: Instant) {
        if let Some((i, at)) = self.pending.as_mut() {
            *at = Some(now);
            self.due[*i] = now + Duration::from_secs(1);
            if !REGISTRY[*i].core {
                self.next_optional = now + Duration::from_millis(500);
            }
        }
    }
    pub fn reply(&mut self, event: &Event) -> Option<(String, String, Availability)> {
        let (i, _) = self.pending?;
        let metric = &REGISTRY[i];
        let result = match event {
            Event::ReadResult {
                metric: id,
                raw,
                availability,
            } if id == metric.id => (raw.clone(), *availability),
            Event::DeviceError => ("ERROR".into(), Availability::Unsupported),
            Event::Malformed { frame, .. }
                if frame.starts_with(&format!("ID{}{}", metric.width, metric.address)) =>
            {
                (frame.clone(), Availability::Malformed)
            }
            _ => return None,
        };
        self.pending = None;
        if result.1 == Availability::Unsupported {
            self.retired.insert(i);
        }
        Some((metric.id.into(), result.0, result.1))
    }
    pub fn expire(&mut self, now: Instant) -> Option<&'static Metric> {
        let (i, Some(at)) = self.pending? else {
            return None;
        };
        if now.duration_since(at) < Duration::from_millis(300) {
            return None;
        }
        self.pending = None;
        // Missing optional responses are retired as well; reconnect or Retry re-enables them.
        if !REGISTRY[i].core {
            self.retired.insert(i);
        }
        Some(&REGISTRY[i])
    }
}
impl S4Link {
    pub fn retry_reads(&mut self) {
        self.reads.retired.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn correlation_timeout_retirement_and_core_priority() {
        let now = Instant::now();
        let mut q = ReadQueue::new(now);
        let first = q.next(now, true).unwrap();
        assert!(first.core);
        q.sent(now);
        assert!(q.next(now, true).is_none());
        assert!(
            q.reply(&Event::ReadResult {
                metric: "wrong".into(),
                raw: String::new(),
                availability: Availability::Available
            })
            .is_none()
        );
        assert!(q.expire(now + Duration::from_millis(299)).is_none());
        assert_eq!(
            q.expire(now + Duration::from_millis(300)).unwrap().id,
            first.id
        );
        let next = q.next(now + Duration::from_millis(300), true).unwrap();
        q.sent(now + Duration::from_millis(300));
        let result = q.reply(&Event::DeviceError).unwrap();
        assert_eq!(result.0, next.id);
        assert_eq!(result.2, Availability::Unsupported);
        for _ in 0..REGISTRY.iter().filter(|m| m.core).count() - 2 {
            q.next(now, true).unwrap();
            q.sent(now);
            q.reply(&Event::DeviceError);
        }
        let optional = q.next(now, true).unwrap();
        assert!(!optional.core);
        q.sent(now);
        assert!(q.expire(now + Duration::from_millis(300)).is_some());
        assert!(q.next(now + Duration::from_millis(400), true).is_none());
        assert!(q.next(now + Duration::from_millis(500), false).is_none());
        assert!(q.next(now + Duration::from_secs(1), true).unwrap().core);
    }
}
