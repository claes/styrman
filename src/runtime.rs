//! Desktop actor: serial I/O, session clocks, calibration, and SQLite live here,
//! independent of repaint frequency or the selected activity view.
use crate::{
    capture::{Control, FORMAT_VERSION, Metadata, Processor, Record, SessionPurpose, Source},
    device,
    diagnostic::{self, DisplayFrame, Recording},
    journal::Journal,
    link::{Input, LinkStatus, Packet, S4Link},
    live::{GraphHistory, GraphSample, LiveMetrics, LiveValues, RawReading},
    protocol::Event,
    simulator::Simulator,
    storage::{HistoryEntry, Store},
    training::Summary,
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum InputMode {
    #[default]
    Monitor,
    Simulator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Activity {
    #[default]
    Dashboard,
    Focus,
}
impl Activity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Dashboard => "Dashboard",
            Self::Focus => "Focus",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub input: InputMode,
    pub device: String,
    pub baseline_spm: f64,
    pub smoothing_s: f64,
    pub text_scale: f32,
    pub activity: Activity,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            input: InputMode::Monitor,
            device: "/dev/ttyACM0".into(),
            baseline_spm: 24.0,
            smoothing_s: 0.0,
            text_scale: 1.0,
            activity: Activity::Dashboard,
        }
    }
}
impl Settings {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.baseline_spm.is_finite() && (5.0..=60.0).contains(&self.baseline_spm),
            "Comfortable cadence must be between 5 and 60 spm"
        );
        ensure!(
            self.smoothing_s.is_finite() && (0.0..=10.0).contains(&self.smoothing_s),
            "Smoothing must be between 0 and 10 seconds"
        );
        ensure!(
            self.text_scale.is_finite() && (0.8..=2.0).contains(&self.text_scale),
            "Text scale must be between 80% and 200%"
        );
        ensure!(!self.device.trim().is_empty(), "Enter a serial device path");
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct SessionView {
    pub id: i64,
    pub summary: Summary,
    pub paused: bool,
    pub pause_reason: String,
    pub activity_s: f64,
    pub source: InputMode,
    pub capture_path: PathBuf,
    pub purpose: SessionPurpose,
    pub offset_us: u64,
}

#[derive(Debug, Clone)]
pub struct ViewState {
    pub initialized: bool,
    pub alive: bool,
    pub ready: bool,
    pub connection: String,
    pub settings: Settings,
    pub metrics: LiveMetrics,
    pub graphs: Vec<GraphSample>,
    pub raw: BTreeMap<String, RawReading>,
    pub devices: Vec<serde_json::Value>,
    pub session: Option<SessionView>,
    pub last_report: Option<serde_json::Value>,
    pub last_diagnostic: Option<serde_json::Value>,
    pub diagnostic_frames: u64,
    pub history: Vec<HistoryEntry>,
    pub include_development: bool,
    pub calibration_progress: Option<f32>,
    pub simulator_spm: f64,
    pub notice: String,
    pub error: Option<String>,
    pub data_dir: PathBuf,
}
impl ViewState {
    fn new(data_dir: PathBuf) -> Self {
        Self {
            initialized: false,
            alive: true,
            ready: false,
            connection: "Not connected".into(),
            settings: Settings::default(),
            metrics: LiveMetrics::default(),
            graphs: Vec::new(),
            raw: BTreeMap::new(),
            devices: Vec::new(),
            session: None,
            last_report: None,
            last_diagnostic: None,
            diagnostic_frames: 0,
            history: Vec::new(),
            include_development: false,
            calibration_progress: None,
            simulator_spm: 24.0,
            notice: String::new(),
            error: None,
            data_dir,
        }
    }
}

pub enum Command {
    Connect { input: InputMode, device: String },
    Disconnect,
    Start,
    StartDiagnostic,
    DiagnosticVisible(bool),
    RetryReads,
    StopDiagnostic,
    DisplayFrame(Box<DisplayFrame>),
    ExportDiagnostic { session: i64, path: PathBuf },
    Pause,
    Resume,
    Finish,
    Activity(Activity),
    SimulatorCadence(f64),
    SaveSettings(Settings),
    Calibrate,
    CancelCalibration,
    RefreshDevices,
    History(bool),
    Report(i64),
    Export { session: i64, path: PathBuf },
    ClearError,
    Shutdown,
}

pub struct Backend {
    sender: mpsc::Sender<Command>,
    state: Arc<Mutex<ViewState>>,
    thread: Option<JoinHandle<()>>,
}
impl Backend {
    pub fn spawn(data_dir: PathBuf) -> Self {
        let state = Arc::new(Mutex::new(ViewState::new(data_dir.clone())));
        let shared = state.clone();
        let (sender, receiver) = mpsc::channel();
        let thread = thread::spawn(move || {
            let result =
                Worker::open(data_dir, shared.clone()).and_then(|mut worker| worker.run(receiver));
            if let Ok(mut state) = shared.lock() {
                state.alive = false;
                if let Err(error) = result {
                    state.error = Some(format!("{error:#}"));
                }
            }
        });
        Self {
            sender,
            state,
            thread: Some(thread),
        }
    }
    pub fn snapshot(&self) -> ViewState {
        self.state
            .lock()
            .expect("desktop state lock poisoned")
            .clone()
    }
    pub fn send(&self, command: Command) -> Result<()> {
        self.sender
            .send(command)
            .map_err(|_| anyhow::anyhow!("The session worker has stopped"))
    }
    pub fn shutdown(&mut self) {
        let _ = self.sender.send(Command::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Drop for Backend {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum InputSource {
    Monitor(S4Link),
    Simulator(Simulator),
}
impl InputSource {
    fn mode(&self) -> InputMode {
        match self {
            Self::Monitor(_) => InputMode::Monitor,
            Self::Simulator(_) => InputMode::Simulator,
        }
    }
    fn poll(&mut self) -> Vec<Packet> {
        match self {
            Self::Monitor(link) => link.poll(),
            Self::Simulator(sim) => sim.poll(),
        }
    }
    fn ready(&self) -> bool {
        match self {
            Self::Monitor(link) => matches!(link.status, LinkStatus::Ready(_)),
            Self::Simulator(_) => true,
        }
    }
    fn status(&self) -> String {
        match self {
            Self::Simulator(_) => "Simulator connected".into(),
            Self::Monitor(link) => match &link.status {
                LinkStatus::Ready(firmware) => format!("S4 connected · {firmware}"),
                LinkStatus::Connecting => "Identifying S4…".into(),
                LinkStatus::Disconnected(reason) => format!("Disconnected · {reason}"),
            },
        }
    }
    fn firmware(&self) -> Option<String> {
        match self {
            Self::Monitor(link) => match &link.status {
                LinkStatus::Ready(firmware) => Some(firmware.clone()),
                _ => None,
            },
            Self::Simulator(_) => None,
        }
    }
    fn close(&mut self) -> Vec<Packet> {
        match self {
            Self::Monitor(link) => link.close(),
            Self::Simulator(_) => Vec::new(),
        }
    }
}

struct ActiveSession {
    journal: Journal,
    origin: Instant,
    clock_at: Instant,
    activity_s: f64,
    paused: bool,
    pause_reason: String,
    source: InputMode,
    purpose: SessionPurpose,
}
impl ActiveSession {
    fn clock(&mut self, now: Instant, ready: bool) {
        if !self.paused && ready {
            self.activity_s += now.saturating_duration_since(self.clock_at).as_secs_f64();
        }
        self.clock_at = now;
    }
    fn offset(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.origin).as_micros() as u64
    }
    fn view(&self) -> SessionView {
        SessionView {
            id: self.journal.id,
            summary: self.journal.processor.summary(),
            paused: self.paused,
            pause_reason: self.pause_reason.clone(),
            activity_s: self.activity_s,
            source: self.source,
            capture_path: self.journal.path.clone(),
            purpose: self.purpose,
            offset_us: (self.journal.processor.summary().elapsed_s * 1e6).round() as u64,
        }
    }
}

struct Calibration {
    origin: Instant,
    samples: Vec<f64>,
    strokes: u32,
}

struct Worker {
    store: Store,
    state: ViewState,
    shared: Arc<Mutex<ViewState>>,
    source: Option<InputSource>,
    preview: Processor,
    preview_origin: Instant,
    live: LiveValues,
    graphs: GraphHistory,
    diagnostic_visible: bool,
    active: Option<ActiveSession>,
    calibration: Option<Calibration>,
    last_tick: Instant,
    file_counter: u64,
    diagnostic: Option<Recording>,
}

fn unix_ms() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}
fn metadata(mode: InputMode, device: String, firmware: Option<String>) -> Result<Metadata> {
    Ok(Metadata {
        version: FORMAT_VERSION,
        source: match mode {
            InputMode::Monitor => Source::HardwareUnverified,
            InputMode::Simulator => Source::Synthetic,
        },
        started_unix_ms: unix_ms()?,
        device,
        baud: 115200,
        profile: crate::protocol::PROFILE.into(),
        firmware,
        purpose: SessionPurpose::Training,
        build_id: Some(crate::BUILD_ID.into()),
        calculation_policy: Some(crate::training::POLICY.into()),
    })
}

impl Worker {
    fn open(data_dir: PathBuf, shared: Arc<Mutex<ViewState>>) -> Result<Self> {
        fs::create_dir_all(data_dir.join("sessions"))?;
        fs::create_dir_all(data_dir.join("exports"))?;
        let mut store = Store::open(&data_dir.join("waterrower.sqlite"))?;
        let mut settings = store.setting::<Settings>("desktop")?.unwrap_or_default();
        if !store
            .setting::<bool>("smoothing_off_migration_v3")?
            .unwrap_or(false)
        {
            settings.smoothing_s = 0.0;
            store.set_setting("desktop", &settings)?;
            store.set_setting("smoothing_off_migration_v3", &true)?;
        }
        settings.validate()?;
        let mut state = ViewState::new(data_dir);
        state.settings = settings;
        state.devices = device::list_devices().unwrap_or_default();
        state.history = store.history(false)?;
        state.last_diagnostic = store.latest_diagnostic()?;
        state.initialized = true;
        let preview = Processor::new(metadata(
            state.settings.input,
            state.settings.device.clone(),
            None,
        )?)?;
        let now = Instant::now();
        Ok(Self {
            store,
            state,
            shared,
            source: None,
            preview,
            preview_origin: now,
            live: LiveValues::default(),
            graphs: GraphHistory::default(),
            diagnostic_visible: false,
            active: None,
            calibration: None,
            last_tick: now,
            file_counter: 0,
            diagnostic: None,
        })
    }

    fn publish(&mut self) {
        let now = Instant::now();
        if let Some(active) = self.active.as_mut() {
            active.clock(now, self.state.ready);
        }
        self.state.session = self.active.as_ref().map(ActiveSession::view);
        self.state.metrics = self.live.snapshot(
            now.saturating_duration_since(self.preview_origin)
                .as_micros() as u64,
            self.state.settings.smoothing_s,
        );
        self.graphs.push(
            now.saturating_duration_since(self.preview_origin)
                .as_micros() as u64,
            self.state.metrics.clone(),
            self.active.as_ref().is_some_and(|s| s.paused),
        );
        if let Some(sample) = self.graphs.samples.back() {
            self.state.metrics = sample.metrics.clone();
        }
        self.state.graphs = self.graphs.samples.iter().cloned().collect();
        self.state.raw = self.live.raw(
            now.saturating_duration_since(self.preview_origin)
                .as_micros() as u64,
        );
        self.state.diagnostic_frames = self
            .diagnostic
            .as_ref()
            .map_or(0, |d| d.manifest.display_frames);
        if let Ok(mut shared) = self.shared.lock() {
            *shared = self.state.clone();
        }
    }

    fn input_record(&self, packet: &Packet, origin: Instant) -> Record {
        let offset_us = packet.at.saturating_duration_since(origin).as_micros() as u64;
        match &packet.input {
            Input::Connection { connected, reason } => Record::Connection {
                offset_us,
                connected: *connected,
                reason: reason.clone(),
            },
            Input::ReadResult {
                metric,
                raw,
                availability,
            } => Record::ReadResult {
                offset_us,
                metric: metric.clone(),
                raw: raw.clone(),
                availability: *availability,
            },
            Input::Bytes { direction, bytes } => Record::Io {
                offset_us,
                direction: *direction,
                bytes: bytes.clone(),
            },
        }
    }

    fn record(&mut self, record: Record) -> Result<()> {
        if let Some(active) = self.active.as_mut() {
            let at = active.origin + Duration::from_micros(record.offset_us());
            let observations = active.journal.record(&mut self.store, record)?;
            if observations
                .iter()
                .any(|o| matches!(o.event, Event::Disconnected { .. }))
                && !active.paused
            {
                active.clock(at, true);
                active.paused = true;
                active.pause_reason = "Connection lost. Resume after reconnection.".into();
                active.journal.record(
                    &mut self.store,
                    Record::Control {
                        offset_us: active.offset(at),
                        command: Control::Pause {
                            reason: active.pause_reason.clone(),
                        },
                    },
                )?;
            }
        }
        Ok(())
    }

    fn packet(&mut self, packet: Packet) -> Result<()> {
        let preview_record = self.input_record(&packet, self.preview_origin);
        let observations = self.preview.consume(&preview_record)?;
        let gap = observations
            .iter()
            .any(|o| matches!(o.event, Event::Disconnected { .. }));
        for observation in observations {
            match observation.event {
                Event::Connected => self.graphs.clear(),
                Event::Disconnected { .. } | Event::CounterReset { .. } => self.graphs.gap(),
                _ => {}
            }
            self.live.observe(&observation);
            if let Some(calibration) = self.calibration.as_mut() {
                match observation.event {
                    Event::StrokeStart => calibration.strokes += 1,
                    Event::Measurement { metric, value, .. }
                        if metric == "cadence" && (5.0..=60.0).contains(&value) =>
                    {
                        calibration.samples.push(value)
                    }
                    _ => {}
                }
            }
        }
        if gap {
            // Pause before feeding a resumed RX chunk to the workout processor;
            // a stroke in that first chunk must not bypass explicit Resume.
            if let Some(active) = self.active.as_mut()
                && !active.paused
            {
                active.clock(packet.at, true);
                active.paused = true;
                active.pause_reason = "Connection lost. Resume after reconnection.".into();
                active.journal.record(
                    &mut self.store,
                    Record::Control {
                        offset_us: active.offset(packet.at),
                        command: Control::Pause {
                            reason: active.pause_reason.clone(),
                        },
                    },
                )?;
            }
            if self.calibration.take().is_some() {
                self.state.calibration_progress = None;
                self.state.error =
                    Some("Calibration stopped because the connection was lost".into());
            }
        }
        if let Some(active) = self.active.as_ref() {
            let record = self.input_record(&packet, active.origin);
            self.record(record)?;
        }
        Ok(())
    }

    fn pause(&mut self, reason: &str) -> Result<()> {
        let ready = self.state.ready;
        if let Some(active) = self.active.as_mut()
            && !active.paused
        {
            let now = Instant::now();
            active.clock(now, ready);
            let record = Record::Control {
                offset_us: active.offset(now),
                command: Control::Pause {
                    reason: reason.into(),
                },
            };
            active.journal.record(&mut self.store, record)?;
            active.paused = true;
            active.pause_reason = reason.into();
        }
        Ok(())
    }

    fn disconnect(&mut self) -> Result<()> {
        self.pause("Disconnected. Reconnect and press Resume.")?;
        if let Some(source) = self.source.as_mut() {
            let packets = source.close();
            for packet in packets {
                self.packet(packet)?;
            }
        }
        self.source = None;
        self.packet(Packet {
            at: Instant::now(),
            input: Input::Connection {
                connected: false,
                reason: "Disconnected by user".into(),
            },
        })?;
        self.state.ready = false;
        self.state.connection = "Not connected".into();
        self.state.notice = "Disconnected".into();
        self.calibration = None;
        self.state.calibration_progress = None;
        Ok(())
    }

    fn start(&mut self, purpose: SessionPurpose) -> Result<()> {
        ensure!(
            self.active.is_none(),
            "Finish the current workout before starting another session"
        );
        ensure!(self.state.ready, "Connect an input before starting");
        ensure!(
            self.calibration.is_none(),
            "Finish or cancel cadence calibration first"
        );
        let source = self.state.settings.input;
        ensure!(
            self.source.as_ref().is_some_and(|s| s.mode() == source),
            "Reconnect after changing the input source"
        );
        self.graphs.clear();
        let origin = Instant::now();
        let mut metadata = metadata(
            source,
            self.state.settings.device.clone(),
            self.source.as_ref().and_then(InputSource::firmware),
        )?;
        metadata.purpose = purpose;
        self.file_counter += 1;
        let path = self.state.data_dir.join("sessions").join(format!(
            "session-{}-{}-{}.jsonl",
            metadata.started_unix_ms,
            std::process::id(),
            self.file_counter
        ));
        let mut journal = Journal::create(&mut self.store, &path, metadata.clone())?;
        journal.record(
            &mut self.store,
            Record::Connection {
                offset_us: 0,
                connected: true,
                reason: "Session started on connected input".into(),
            },
        )?;
        journal.record(
            &mut self.store,
            Record::Control {
                offset_us: 0,
                command: Control::Mode {
                    mode: self.state.settings.activity.label().into(),
                },
            },
        )?;
        let id = journal.id;
        self.active = Some(ActiveSession {
            journal,
            origin,
            clock_at: origin,
            activity_s: 0.0,
            paused: false,
            pause_reason: String::new(),
            source,
            purpose,
        });
        self.state.last_report = None;
        if purpose == SessionPurpose::Diagnostic {
            let raw = self.live.raw(
                origin
                    .saturating_duration_since(self.preview_origin)
                    .as_micros() as u64,
            );
            match Recording::create(id, &path, metadata, self.state.settings.clone(), raw) {
                Ok(recording) => self.diagnostic = Some(recording),
                Err(error) => {
                    self.finish(true)?;
                    return Err(error);
                }
            }
            self.state.last_diagnostic = None;
            self.state.notice =
                "Diagnostic started. Record both displays; follow the on-screen prompts.".into();
        } else {
            self.state.notice = "Workout started".into();
        }
        Ok(())
    }

    fn finish(&mut self, interrupted: bool) -> Result<()> {
        self.finish_at(interrupted, Instant::now())
    }

    fn finish_at(&mut self, interrupted: bool, now: Instant) -> Result<()> {
        if let Some(active) = self.active.as_mut() {
            active.clock(now, self.state.ready);
            let offset_us = active.offset(now);
            let record = if interrupted {
                Record::Abort {
                    offset_us,
                    reason: "Application closed before Finish".into(),
                }
            } else {
                Record::End {
                    offset_us,
                    reason: "Finished by user".into(),
                }
            };
            active.journal.record(&mut self.store, record)?;
            let id = active.journal.id;
            let purpose = active.purpose;
            self.active = None;
            self.graphs.clear();
            let report = self.store.report(id)?;
            if purpose == SessionPurpose::Diagnostic {
                self.state.last_diagnostic = Some(report.clone());
                if let Some(mut recording) = self.diagnostic.take() {
                    recording.finish(if interrupted {
                        "interrupted"
                    } else {
                        "finished"
                    })?;
                }
            }
            self.state.last_report = Some(report);
            self.state.notice = if purpose == SessionPurpose::Diagnostic {
                "Diagnostic saved. Export the bundle to compare with your video."
            } else if interrupted {
                "Session saved as interrupted"
            } else {
                "Workout saved"
            }
            .into();
            self.state.history = self.store.history(self.state.include_development)?;
        }
        Ok(())
    }

    fn command(&mut self, command: Command) -> Result<bool> {
        match command {
            Command::DiagnosticVisible(visible) => self.diagnostic_visible = visible,
            Command::RetryReads => {
                if let Some(InputSource::Monitor(link)) = self.source.as_mut() {
                    link.retry_reads();
                }
            }
            Command::Connect { input, device } => {
                ensure!(
                    self.active
                        .as_ref()
                        .is_none_or(|a| a.source == input && device == self.state.settings.device),
                    "Finish the workout before changing its input source"
                );
                self.disconnect()?;
                self.state.settings.input = input;
                self.state.settings.device = device;
                self.store.set_setting("desktop", &self.state.settings)?;
                self.preview =
                    Processor::new(metadata(input, self.state.settings.device.clone(), None)?)?;
                self.preview_origin = Instant::now();
                self.live.clear();
                self.source = Some(match input {
                    InputMode::Monitor => {
                        InputSource::Monitor(S4Link::new(self.state.settings.device.clone().into()))
                    }
                    InputMode::Simulator => InputSource::Simulator(Simulator::default()),
                });
                if input == InputMode::Simulator {
                    self.packet(Packet {
                        at: Instant::now(),
                        input: Input::Connection {
                            connected: true,
                            reason: "Simulator connected".into(),
                        },
                    })?;
                }
                self.state.notice = "Connecting…".into();
            }
            Command::Disconnect => self.disconnect()?,
            Command::Start => self.start(SessionPurpose::Training)?,
            Command::StartDiagnostic => self.start(SessionPurpose::Diagnostic)?,
            Command::StopDiagnostic => {
                ensure!(
                    self.active
                        .as_ref()
                        .is_some_and(|s| s.purpose == SessionPurpose::Diagnostic),
                    "No diagnostic is running"
                );
                self.finish(false)?;
            }
            Command::DisplayFrame(frame) => {
                if let (Some(active), Some(recording)) =
                    (self.active.as_ref(), self.diagnostic.as_mut())
                    && active.journal.id == frame.session_id
                    && let Err(error) = recording.record_frame(active.origin, *frame)
                {
                    let _ = self.finish(true);
                    return Err(error.context("Diagnostic display recording stopped"));
                }
            }
            Command::ExportDiagnostic { session, path } => {
                ensure!(
                    self.active.as_ref().is_none_or(|s| s.journal.id != session),
                    "Stop the diagnostic before exporting"
                );
                diagnostic::export_bundle(&self.store, session, &path)?;
                self.state.notice = format!("Diagnostic bundle saved to {}", path.display());
            }
            Command::Pause => self.pause("Paused by user")?,
            Command::Resume => {
                ensure!(self.state.ready, "Wait for the connection before resuming");
                if let Some(active) = self.active.as_mut()
                    && active.paused
                {
                    let now = Instant::now();
                    active.clock(now, false);
                    active.journal.record(
                        &mut self.store,
                        Record::Control {
                            offset_us: active.offset(now),
                            command: Control::Resume,
                        },
                    )?;
                    active.paused = false;
                    active.pause_reason.clear();
                    self.state.notice = "Workout resumed".into();
                }
            }
            Command::Finish => self.finish(false)?,
            Command::Activity(activity) => {
                self.state.settings.activity = activity;
                self.store.set_setting("desktop", &self.state.settings)?;
                if let Some(active) = self.active.as_mut() {
                    active.journal.record(
                        &mut self.store,
                        Record::Control {
                            offset_us: active.offset(Instant::now()),
                            command: Control::Mode {
                                mode: activity.label().into(),
                            },
                        },
                    )?;
                }
            }
            Command::SimulatorCadence(cadence) => {
                ensure!(
                    cadence.is_finite() && (0.0..=60.0).contains(&cadence),
                    "Simulator cadence must be between 0 and 60 spm"
                );
                if let Some(InputSource::Simulator(sim)) = self.source.as_mut() {
                    sim.cadence = cadence;
                    self.state.simulator_spm = cadence;
                }
            }
            Command::SaveSettings(settings) => {
                settings.validate()?;
                ensure!(
                    self.active.is_none()
                        || (settings.input == self.state.settings.input
                            && settings.device == self.state.settings.device),
                    "Finish the workout before changing its input source"
                );
                if self.source.is_some()
                    && (settings.input != self.state.settings.input
                        || settings.device != self.state.settings.device)
                {
                    self.disconnect()?;
                }
                self.store.set_setting("desktop", &settings)?;
                self.state.settings = settings;
                self.state.notice = "Settings saved".into();
            }
            Command::Calibrate => {
                ensure!(self.state.ready, "Connect before calibrating");
                ensure!(
                    !self
                        .active
                        .as_ref()
                        .is_some_and(|s| s.purpose == SessionPurpose::Diagnostic),
                    "Finish the diagnostic before calibrating comfortable cadence"
                );
                self.calibration = Some(Calibration {
                    origin: Instant::now(),
                    samples: Vec::new(),
                    strokes: 0,
                });
                self.state.calibration_progress = Some(0.0);
                self.state.notice = "Row comfortably for 20 seconds".into();
            }
            Command::CancelCalibration => {
                self.calibration = None;
                self.state.calibration_progress = None;
                self.state.notice = "Calibration cancelled".into();
            }
            Command::RefreshDevices => self.state.devices = device::list_devices()?,
            Command::History(include) => {
                self.state.include_development = include;
                self.state.history = self.store.history(include)?;
            }
            Command::Report(id) => self.state.last_report = Some(self.store.report(id)?),
            Command::Export { session, path } => {
                if let Some(active) = self.active.as_mut()
                    && active.journal.id == session
                {
                    active.journal.flush(&mut self.store)?;
                }
                self.store.export(
                    session,
                    OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(&path)?,
                )?;
                self.state.notice = format!("CSV saved to {}", path.display());
            }
            Command::ClearError => self.state.error = None,
            Command::Shutdown => {
                if let Some(source) = self.source.as_mut() {
                    let packets = source.close();
                    for packet in packets {
                        self.packet(packet)?;
                    }
                }
                self.finish(true)?;
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn tick(&mut self) -> Result<()> {
        if let Some(InputSource::Monitor(link)) = self.source.as_mut() {
            link.diagnostics = self.diagnostic_visible || self.diagnostic.is_some();
        }
        if let Some(source) = self.source.as_mut() {
            let packets = source.poll();
            for packet in packets {
                self.packet(packet)?;
            }
        }
        let was_ready = self.state.ready;
        self.state.ready = self.source.as_ref().is_some_and(InputSource::ready);
        if self.state.ready && !was_ready {
            self.state.notice = if self.active.as_ref().is_some_and(|s| s.paused) {
                "Connected. Press Resume to continue."
            } else {
                "Connected. Ready when you are."
            }
            .into();
        } else if was_ready && !self.state.ready && self.active.is_some() {
            self.state.notice = "Connection lost. Workout paused.".into();
        }
        self.state.connection = self
            .source
            .as_ref()
            .map(InputSource::status)
            .unwrap_or_else(|| "Not connected".into());
        if self.last_tick.elapsed() >= Duration::from_millis(100) {
            let now = Instant::now();
            let record = Record::Tick {
                offset_us: now
                    .saturating_duration_since(self.preview_origin)
                    .as_micros() as u64,
            };
            for observation in self.preview.consume(&record)? {
                if matches!(observation.event, Event::Disconnected { .. }) {
                    self.graphs.gap();
                }
                self.live.observe(&observation);
            }
            if let Some(active) = self.active.as_ref() {
                self.record(Record::Tick {
                    offset_us: active.offset(now),
                })?;
            }
            self.last_tick = now;
        }
        if let Some(calibration) = self.calibration.as_ref() {
            if !self.state.ready {
                self.calibration = None;
                self.state.calibration_progress = None;
                self.state.error =
                    Some("Calibration stopped because the connection was lost".into());
            } else if calibration.origin.elapsed() >= Duration::from_secs(20) {
                let calibration = self.calibration.take().expect("calibration exists");
                self.state.calibration_progress = None;
                if calibration.samples.len() >= 5 && calibration.strokes >= 3 {
                    let baseline =
                        calibration.samples.iter().sum::<f64>() / calibration.samples.len() as f64;
                    self.state.settings.baseline_spm = (baseline * 10.0).round() / 10.0;
                    self.store.set_setting("desktop", &self.state.settings)?;
                    self.state.notice = format!(
                        "Comfortable cadence saved: {:.1} spm",
                        self.state.settings.baseline_spm
                    );
                } else {
                    self.state.error = Some(
                        "Not enough rowing samples to calibrate. Try again while rowing.".into(),
                    );
                }
            } else {
                self.state.calibration_progress =
                    Some((calibration.origin.elapsed().as_secs_f32() / 20.0).min(1.0));
            }
        }
        self.check_diagnostic_deadline(Instant::now())?;
        Ok(())
    }

    fn check_diagnostic_deadline(&mut self, now: Instant) -> Result<()> {
        if self.active.as_ref().is_some_and(|s| {
            s.purpose == SessionPurpose::Diagnostic && s.offset(now) >= diagnostic::TRIAL_US
        }) {
            self.finish_at(false, now)?;
        }
        Ok(())
    }

    fn run(&mut self, receiver: mpsc::Receiver<Command>) -> Result<()> {
        self.publish();
        loop {
            loop {
                match receiver.try_recv() {
                    Ok(command) => match self.command(command) {
                        Ok(false) => return Ok(()),
                        Ok(true) => {}
                        Err(error) => {
                            if error
                                .downcast_ref::<crate::journal::JournalError>()
                                .is_some()
                            {
                                self.state.error = Some(format!("{error:#}"));
                                self.publish();
                                return Err(error);
                            }
                            self.state.error = Some(format!("{error:#}"));
                        }
                    },
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.command(Command::Shutdown)?;
                        return Ok(());
                    }
                }
            }
            if let Err(error) = self.tick() {
                self.state.error = Some(format!("Session logging stopped: {error:#}"));
                let _ = self.finish(true);
                self.publish();
                return Err(error);
            }
            self.publish();
            thread::sleep(Duration::from_millis(10));
        }
    }
}

pub fn default_data_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("XDG_DATA_HOME") {
        PathBuf::from(path).join("waterrower-game")
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home).join(".local/share/waterrower-game")
    } else {
        Path::new(".").join("waterrower-data")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoothing_migration_runs_once_and_preserves_later_choices() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(Mutex::new(ViewState::new(dir.path().into())));
        fs::create_dir_all(dir.path()).unwrap();
        {
            let mut store = Store::open(&dir.path().join("waterrower.sqlite")).unwrap();
            store
                .set_setting(
                    "desktop",
                    &Settings {
                        smoothing_s: 6.0,
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        {
            let mut worker = Worker::open(dir.path().into(), shared.clone()).unwrap();
            assert_eq!(worker.state.settings.smoothing_s, 0.0);
            worker
                .command(Command::SaveSettings(Settings {
                    smoothing_s: 2.0,
                    ..Default::default()
                }))
                .unwrap();
        }
        let worker = Worker::open(dir.path().into(), shared).unwrap();
        assert_eq!(worker.state.settings.smoothing_s, 2.0);
    }

    #[test]
    fn first_stroke_after_silent_gap_is_held_until_explicit_resume() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(Mutex::new(ViewState::new(dir.path().into())));
        let mut worker = Worker::open(dir.path().into(), shared).unwrap();
        worker
            .command(Command::Connect {
                input: InputMode::Simulator,
                device: "/dev/ttyACM0".into(),
            })
            .unwrap();
        worker.state.ready = true;
        worker.command(Command::Start).unwrap();
        let start = worker.active.as_ref().unwrap().origin + Duration::from_millis(1);
        worker
            .packet(Packet {
                at: start,
                input: Input::Bytes {
                    direction: crate::capture::Direction::Rx,
                    bytes: b"IDD0550064\nSS\n".to_vec(),
                },
            })
            .unwrap();
        worker
            .packet(Packet {
                at: start + Duration::from_secs(4),
                input: Input::Bytes {
                    direction: crate::capture::Direction::Rx,
                    bytes: b"SS\nIDD05500C8\n".to_vec(),
                },
            })
            .unwrap();
        let active = worker.active.as_ref().unwrap();
        assert!(active.paused);
        assert_eq!(active.journal.processor.summary().strokes, 1);
        assert_eq!(active.journal.processor.summary().observed_distance_m, 0.0);
        assert_eq!(active.journal.processor.summary().gaps, 1);
    }

    #[test]
    fn diagnostics_use_the_normal_session_pipeline_and_stop_at_ninety_seconds() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(Mutex::new(ViewState::new(dir.path().into())));
        let mut worker = Worker::open(dir.path().into(), shared).unwrap();
        worker
            .command(Command::Connect {
                input: InputMode::Simulator,
                device: "/dev/ttyACM0".into(),
            })
            .unwrap();
        worker.state.ready = true;
        worker.command(Command::StartDiagnostic).unwrap();
        let origin = worker.active.as_ref().unwrap().origin;
        worker
            .check_diagnostic_deadline(origin + Duration::from_secs(89))
            .unwrap();
        assert!(worker.active.is_some());
        worker
            .check_diagnostic_deadline(origin + Duration::from_secs(90))
            .unwrap();
        assert!(worker.active.is_none());
        assert_eq!(
            worker.state.last_diagnostic.as_ref().unwrap()["status"],
            "finished"
        );
        assert!(worker.store.history(false).unwrap().is_empty());
        worker.command(Command::Start).unwrap();
        let id = worker.active.as_ref().unwrap().journal.id;
        let origin = worker.active.as_ref().unwrap().origin;
        assert!(worker.command(Command::StartDiagnostic).is_err());
        assert_eq!(worker.active.as_ref().unwrap().journal.id, id);
        worker
            .check_diagnostic_deadline(origin + Duration::from_secs(120))
            .unwrap();
        assert!(worker.active.is_some(), "normal workouts do not auto-stop");
    }
}
