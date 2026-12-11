use crate::{
    capture::SessionPurpose,
    diagnostic::{self, DisplayFrame},
    live::{duration_text, pace_text},
    runtime::{Activity, Backend, Command, InputMode, Settings, ViewState},
    training::Summary,
};
use eframe::egui::{self, Color32, FontId, RichText, Stroke, Vec2};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};

const ACCENT: Color32 = Color32::from_rgb(89, 219, 192);
const MUTED: Color32 = Color32::from_rgb(147, 171, 182);
const PANEL: Color32 = Color32::from_rgb(21, 36, 45);
const BACKGROUND: Color32 = Color32::from_rgb(12, 24, 32);

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Workout,
    History,
    Settings,
    Diagnostics,
}

pub struct Desktop {
    backend: Backend,
    tab: Tab,
    settings: Settings,
    loaded: bool,
    saved_baseline: f64,
    export_path: String,
    selected_report: Option<i64>,
    local_error: Option<String>,
    frame_readings: BTreeMap<String, String>,
    pending_frame: Option<DisplayFrame>,
    diagnostic_export_path: String,
    diagnostic_report_id: Option<i64>,
}

impl Desktop {
    pub fn new(ctx: &egui::Context, data_dir: PathBuf) -> Self {
        configure_style(ctx);
        Self {
            backend: Backend::spawn(data_dir),
            tab: Tab::Workout,
            settings: Settings::default(),
            loaded: false,
            saved_baseline: 24.0,
            export_path: String::new(),
            selected_report: None,
            local_error: None,
            frame_readings: BTreeMap::new(),
            pending_frame: None,
            diagnostic_export_path: String::new(),
            diagnostic_report_id: None,
        }
    }

    fn send(&mut self, command: Command) {
        if let Err(error) = self.backend.send(command) {
            self.local_error = Some(error.to_string());
        }
    }

    pub fn render(&mut self, ui: &mut egui::Ui) {
        let state = self.backend.snapshot();
        self.frame_readings.clear();
        self.pending_frame = None;
        if state.initialized && !self.loaded {
            self.settings = state.settings.clone();
            self.saved_baseline = state.settings.baseline_spm;
            self.loaded = true;
        }
        if self.saved_baseline != state.settings.baseline_spm {
            self.saved_baseline = state.settings.baseline_spm;
            self.settings.baseline_spm = state.settings.baseline_spm;
        }
        ui.ctx().set_zoom_factor(self.settings.text_scale);
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        self.send(Command::DiagnosticVisible(self.tab == Tab::Diagnostics));
        self.shortcuts(ui, &state);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BACKGROUND).inner_margin(20))
            .show(ui, |ui| {
                if ui.available_height() < 500.0 || ui.available_width() < 550.0 {
                    egui::ScrollArea::vertical()
                        .id_salt(("small-window", self.tab as u8))
                        .show(ui, |ui| self.contents(ui, &state, false));
                } else {
                    self.contents(ui, &state, true);
                }
            });
        if let Some(session) = &state.session
            && session.purpose == SessionPurpose::Diagnostic
        {
            self.pending_frame = Some(DisplayFrame {
                session_id: session.id,
                captured_at: Instant::now(),
                displayed_offset_us: session.offset_us,
                page: match self.tab {
                    Tab::Workout => "workout",
                    Tab::History => "history",
                    Tab::Settings => "settings",
                    Tab::Diagnostics => "diagnostics",
                }
                .into(),
                readings: self.frame_readings.clone(),
                metrics: state.metrics.clone(),
                raw: state.raw.clone(),
                smoothing_s: state.settings.smoothing_s,
                connection: state.connection.clone(),
                paused: session.paused,
            });
        }
    }

    fn submit_output_frame(&mut self) {
        if let Some(frame) = self.pending_frame.take() {
            self.send(Command::DisplayFrame(Box::new(frame)));
        }
    }

    fn contents(&mut self, ui: &mut egui::Ui, state: &ViewState, scroll_body: bool) {
        self.header(ui, state);
        ui.add_space(8.0);
        if matches!(self.tab, Tab::Workout | Tab::Diagnostics) {
            self.controls(ui, state);
        } else if let Some(session) = &state.session {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "Session #{} · {}",
                    session.id,
                    if session.paused { "Paused" } else { "Running" }
                ));
                if ui
                    .button(if session.paused { "Resume" } else { "Pause" })
                    .clicked()
                {
                    self.send(if session.paused {
                        Command::Resume
                    } else {
                        Command::Pause
                    });
                }
                if ui.button("Finish").clicked() {
                    self.send(Command::Finish);
                }
            });
        }
        ui.add_space(8.0);
        if let Some(error) = self.local_error.clone().or_else(|| state.error.clone()) {
            egui::Frame::new()
                .fill(Color32::from_rgb(65, 32, 35))
                .inner_margin(10)
                .corner_radius(8)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(Color32::from_rgb(255, 191, 185), &error);
                        if ui.small_button("Dismiss").clicked() {
                            self.local_error = None;
                            self.send(Command::ClearError);
                        }
                    });
                });
            ui.add_space(10.0);
        }
        if !state.notice.is_empty() {
            ui.colored_label(MUTED, &state.notice);
            ui.add_space(8.0);
        }
        if !state.initialized {
            if state.alive {
                ui.spinner();
                ui.label("Opening your training log…");
            } else {
                ui.label("The training log could not be opened. Check the error above and restart the app.");
            }
            return;
        }
        if scroll_body {
            egui::ScrollArea::vertical()
                .id_salt(("main-content", self.tab as u8))
                .auto_shrink([false, false])
                .show(ui, |ui| match self.tab {
                    Tab::Workout => self.workout(ui, state),
                    Tab::History => self.history(ui, state),
                    Tab::Settings => self.settings_view(ui, state),
                    Tab::Diagnostics => self.diagnostics(ui, state),
                });
        } else {
            match self.tab {
                Tab::Workout => self.workout(ui, state),
                Tab::History => self.history(ui, state),
                Tab::Settings => self.settings_view(ui, state),
                Tab::Diagnostics => self.diagnostics(ui, state),
            }
        }
    }

    fn header(&mut self, ui: &mut egui::Ui, state: &ViewState) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("≈").size(38.0).color(ACCENT));
            ui.vertical(|ui| {
                ui.label(RichText::new("WaterRower").size(27.0).strong());
                ui.label(
                    RichText::new("A little rhythm. A little progress.")
                        .size(14.0)
                        .color(MUTED),
                );
            });
            ui.add_space(18.0);
            for (tab, label) in [
                (Tab::Workout, "Workout"),
                (Tab::History, "History"),
                (Tab::Settings, "Settings"),
                (Tab::Diagnostics, "Check S4"),
            ] {
                if ui.selectable_label(self.tab == tab, label).clicked() {
                    self.tab = tab;
                    if tab == Tab::History {
                        self.send(Command::History(state.include_development));
                    }
                }
            }
            ui.add_space(12.0);
            ui.colored_label(
                if state.ready { ACCENT } else { MUTED },
                if state.ready {
                    "Connected"
                } else {
                    "Disconnected"
                },
            )
            .on_hover_text(&state.connection);
        });
    }

    fn controls(&mut self, ui: &mut egui::Ui, state: &ViewState) {
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(state.alive, |ui| {
                let active = state.session.as_ref();
                if ui
                    .add_enabled(
                        state.ready
                            && active.is_none()
                            && self.settings.input == state.settings.input
                            && self.settings.device == state.settings.device,
                        egui::Button::new(
                            RichText::new(if self.tab == Tab::Diagnostics {
                                "Start 90-second diagnostic"
                            } else {
                                "Start workout"
                            })
                            .color(BACKGROUND)
                            .strong(),
                        )
                        .fill(ACCENT)
                        .stroke(Stroke::NONE),
                    )
                    .clicked()
                {
                    self.send(if self.tab == Tab::Diagnostics {
                        Command::StartDiagnostic
                    } else {
                        Command::Start
                    });
                }
                if let Some(session) = active {
                    if session.paused {
                        if ui
                            .add_enabled(state.ready, egui::Button::new("Resume"))
                            .clicked()
                        {
                            self.send(Command::Resume);
                        }
                    } else if ui.button("Pause").clicked() {
                        self.send(Command::Pause);
                    }
                    if ui
                        .button(if session.purpose == SessionPurpose::Diagnostic {
                            "Stop diagnostic"
                        } else {
                            "Finish"
                        })
                        .clicked()
                    {
                        self.send(if session.purpose == SessionPurpose::Diagnostic {
                            Command::StopDiagnostic
                        } else {
                            Command::Finish
                        });
                    }
                    ui.label(RichText::new(format!("Session #{}", session.id)).color(MUTED));
                    if session.purpose == SessionPurpose::Diagnostic {
                        let timecode = diagnostic::timecode(session.offset_us);
                        let response = ui.colored_label(
                            ACCENT,
                            if self.tab == Tab::Diagnostics {
                                "DIAGNOSTIC".into()
                            } else {
                                format!("DIAGNOSTIC {timecode}")
                            },
                        );
                        if self.tab != Tab::Diagnostics && response.rect.intersects(ui.clip_rect())
                        {
                            self.frame_readings
                                .insert("Diagnostic timecode".into(), timecode);
                        }
                    }
                    if session.source == InputMode::Simulator {
                        ui.colored_label(ACCENT, "SIMULATED");
                    }
                    if session.paused {
                        ui.colored_label(Color32::from_rgb(245, 199, 112), &session.pause_reason);
                    }
                }
            });
            if self.tab == Tab::Workout {
                let mut activity = state.settings.activity;
                ui.selectable_value(&mut activity, Activity::Dashboard, "Dashboard");
                ui.selectable_value(&mut activity, Activity::Focus, "Focus");
                if activity != state.settings.activity {
                    self.settings.activity = activity;
                    self.send(Command::Activity(activity));
                }
            }
            if ui.button("Fullscreen · F11").clicked() {
                toggle_fullscreen(ui.ctx());
            }
        });
    }

    fn connection_panel(&mut self, ui: &mut egui::Ui, state: &ViewState) {
        egui::Frame::group(ui.style()).inner_margin(14).corner_radius(10).show(ui,|ui| {
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled_ui(state.session.is_none(),|ui| {
                    egui::ComboBox::from_id_salt("input-source").selected_text(match self.settings.input { InputMode::Monitor=>"S4 monitor",InputMode::Simulator=>"Simulator" }).show_ui(ui,|ui| {
                        ui.selectable_value(&mut self.settings.input,InputMode::Monitor,"S4 monitor");
                        ui.selectable_value(&mut self.settings.input,InputMode::Simulator,"Simulator");
                    });
                    if self.settings.input==InputMode::Monitor {
                        ui.add(egui::TextEdit::singleline(&mut self.settings.device).desired_width(210.0).hint_text("/dev/ttyACM0"));
                    }
                });
                ui.add_enabled_ui(state.alive,|ui| {
                    if ui.button(if state.ready { "Reconnect" } else { "Connect" }).clicked() { self.send(Command::Connect { input:self.settings.input,device:self.settings.device.clone() }); }
                    if ui.button("Disconnect").clicked() { self.send(Command::Disconnect); }
                });
                ui.label(RichText::new(&state.connection).size(14.0).color(MUTED));
            });
            if self.settings.input==InputMode::Simulator {
                let mut cadence=state.simulator_spm;
                ui.add_enabled_ui(state.ready && state.settings.input==InputMode::Simulator, |ui| { ui.horizontal_wrapped(|ui| {
                    ui.label("Simulated rowing");
                    if ui.add(egui::Slider::new(&mut cadence,0.0..=60.0).suffix(" spm").step_by(1.0)).changed() { self.send(Command::SimulatorCadence(cadence)); }
                    if ui.button("Rest").clicked() { self.send(Command::SimulatorCadence(0.0)); }
                    if ui.button("Comfortable cadence").clicked() { self.send(Command::SimulatorCadence(self.settings.baseline_spm)); }
                }); });
                ui.small("Up / Down adjust cadence. Space pauses or resumes the workout. Simulator sessions are labeled separately.");
            }
        });
    }

    fn workout(&mut self, ui: &mut egui::Ui, state: &ViewState) {
        ui.horizontal_wrapped(|ui| {
            let summary = state.session.as_ref().map(|s| &s.summary);
            self.shown_value(
                ui,
                "Elapsed time",
                format!(
                    "Elapsed time  {}",
                    summary
                        .map(|s| duration_text(s.elapsed_s))
                        .unwrap_or_else(|| "—".into())
                ),
            );
            self.shown_value(
                ui,
                "Session distance",
                format!(
                    "Session distance  {} m",
                    summary
                        .map(|s| format!("{:.0}", s.observed_distance_m))
                        .unwrap_or_else(|| "—".into())
                ),
            );
        });
        match state.settings.activity {
            Activity::Dashboard => {
                for (index, label, unit) in [
                    (0, "Cadence", "spm"),
                    (1, "Pace", "/500 m"),
                    (2, "Power", "W"),
                    (3, "Speed", "m/s"),
                    (4, "Heart rate", "bpm"),
                ] {
                    ui.horizontal(|ui| {
                        let number_width = (ui.available_width() * 0.26).clamp(110.0, 230.0);
                        graph(
                            ui,
                            &state.graphs,
                            index,
                            (ui.available_width() - number_width - 12.0).max(120.0),
                        );
                        ui.allocate_ui_with_layout(
                            Vec2::new(number_width, 84.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.colored_label(MUTED, label);
                                let v = graph_value(&state.metrics, index);
                                let value = if index == 1 {
                                    pace_text(v)
                                } else {
                                    v.map(|v| format!("{v:.1}")).unwrap_or_else(|| {
                                        if index == 4 {
                                            "No signal".into()
                                        } else {
                                            "—".into()
                                        }
                                    })
                                };
                                let response = ui.label(
                                    RichText::new(&value)
                                        .size(if value == "No signal" { 23.0 } else { 32.0 })
                                        .color(ACCENT),
                                );
                                if response.rect.intersects(ui.clip_rect()) {
                                    self.frame_readings
                                        .insert(label.into(), format!("{value} {unit}"));
                                }
                                ui.small(unit);
                            },
                        );
                    });
                }
            }
            Activity::Focus => {
                ui.add_space(28.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("JUST ROW").size(16.0).color(MUTED));
                    let cadence = state
                        .metrics
                        .cadence_spm
                        .map(|v| format!("{v:.0}"))
                        .unwrap_or_else(|| "—".into());
                    let response = ui.label(RichText::new(&cadence).size(96.0).color(ACCENT));
                    if response.rect.intersects(ui.clip_rect()) {
                        self.frame_readings
                            .insert("Focus cadence".into(), format!("{cadence} spm"));
                    }
                    ui.label("strokes / minute");
                    let pace = format!("{} /500 m", pace_text(state.metrics.pace_s_per_500m));
                    let response = ui.label(RichText::new(&pace).size(34.0));
                    if response.rect.intersects(ui.clip_rect()) {
                        self.frame_readings.insert("Focus pace".into(), pace);
                    }
                });
            }
        }
        if state.session.is_none() && state.last_report.is_some() {
            ui.horizontal(|ui| {
                ui.label("Workout saved.");
                if ui.link("View in History").clicked() {
                    self.tab = Tab::History;
                    self.send(Command::History(state.include_development));
                }
            });
        }
    }

    fn history(&mut self, ui: &mut egui::Ui, state: &ViewState) {
        ui.heading("Your training log");
        ui.horizontal_wrapped(|ui| {
            let mut include = state.include_development;
            if ui
                .checkbox(
                    &mut include,
                    "Include simulator, replay, and diagnostic sessions",
                )
                .changed()
            {
                self.send(Command::History(include));
            }
            if ui.button("Refresh").clicked() {
                self.send(Command::History(include));
            }
        });
        ui.add_space(12.0);
        if state.history.is_empty() {
            ui.label("Your saved workouts will appear here.");
        }
        egui::ScrollArea::horizontal()
            .id_salt("history-table-scroll")
            .show(ui, |ui| {
                egui::Grid::new("history-table")
                    .striped(true)
                    .spacing([20.0, 10.0])
                    .show(ui, |ui| {
                        for title in [
                            "Session", "Started", "Source", "Duration", "Distance", "Status", "",
                        ] {
                            ui.strong(title);
                        }
                        ui.end_row();
                        for entry in &state.history {
                            ui.label(format!("#{}", entry.id));
                            ui.label(timestamp_text(entry.started_unix_ms));
                            ui.label(if entry.purpose == SessionPurpose::Diagnostic {
                                "Diagnostic"
                            } else if entry.replay {
                                "Replay"
                            } else if entry.source == "synthetic" {
                                "Simulator"
                            } else {
                                "S4 monitor"
                            });
                            ui.label(duration_text(entry.summary.elapsed_s));
                            ui.label(format!("{:.0} m", entry.summary.observed_distance_m));
                            ui.label(if entry.summary.incomplete && entry.status == "finished" {
                                "Finished · gaps"
                            } else {
                                &entry.status
                            });
                            if ui.button("View").clicked() {
                                self.send(Command::Report(entry.id));
                            }
                            ui.end_row();
                        }
                    });
            });
        if let Some(report) = &state.last_report {
            ui.add_space(20.0);
            self.report(ui, report, state);
        }
    }

    fn report(&mut self, ui: &mut egui::Ui, report: &serde_json::Value, state: &ViewState) {
        let Ok(summary) = serde_json::from_value::<Summary>(report["summary"].clone()) else {
            return;
        };
        let Some(id) = report["session_id"].as_i64() else {
            return;
        };
        if self.selected_report != Some(id) {
            self.selected_report = Some(id);
            self.export_path = state
                .data_dir
                .join("exports")
                .join(format!("session-{id}.csv"))
                .to_string_lossy()
                .into_owned();
        }
        egui::Frame::group(ui.style()).inner_margin(16).corner_radius(12).show(ui,|ui| {
            ui.heading(format!("Session #{id}"));
            ui.label(format!("{} · {}",timestamp_text(report["metadata"]["started_unix_ms"].as_u64().unwrap_or_default()),report["status"].as_str().unwrap_or("unknown")));
            if report["metadata"]["source"]=="synthetic" { ui.colored_label(ACCENT,"Simulated workout"); }
            ui.add_space(10.0);
            egui::Grid::new(("summary",id)).num_columns(2).spacing([26.0,8.0]).show(ui,|ui| {
                for (label,value) in [
                    ("Elapsed time",duration_text(summary.elapsed_s)),("Active rowing (estimated)",duration_text(summary.active_s)),
                    ("Observed distance",format!("{:.0} m",summary.observed_distance_m)),("Observed strokes",summary.strokes.to_string()),
                    ("Average pace · elapsed",format!("{} /500 m",pace_text(summary.average_pace_elapsed_s_per_500m))),
                    ("Average cadence · active",summary.average_cadence_active_spm.map(|v|format!("{v:.1} spm")).unwrap_or_else(||"—".into())),
                    ("Connection gaps",summary.gaps.to_string()),("Counter resets",summary.counter_resets.to_string()),
                ] { ui.colored_label(MUTED,label);ui.label(value);ui.end_row(); }
            });
            if summary.incomplete { ui.colored_label(Color32::from_rgb(245,199,112),"Incomplete coverage. Distance excludes unobserved segments; average pace uses full elapsed time."); }
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                ui.label("CSV file");ui.add(egui::TextEdit::singleline(&mut self.export_path).desired_width(380.0));
                if ui.button("Export CSV").clicked() { self.send(Command::Export { session:id,path:self.export_path.clone().into() }); }
            });
            ui.small("Exports include source measurements, units, pauses, mode changes, gaps, and resets. Existing files are preserved.");
            if report["metadata"]["purpose"]=="diagnostic" && report["status"]!="running" {
                ui.add_space(10.0);self.diagnostic_export(ui,report,state);
            }
        });
    }

    fn settings_view(&mut self, ui: &mut egui::Ui, state: &ViewState) {
        ui.heading("Make it comfortable");
        if ui.button("Check S4 readings with a video").clicked() {
            self.tab = Tab::Diagnostics;
        }
        ui.add_space(12.0);
        self.connection_panel(ui, state);
        if self.settings.input == InputMode::Monitor {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label("Serial devices");
                if ui.button("Scan").clicked() {
                    self.send(Command::RefreshDevices);
                }
            });
            for device in &state.devices {
                let path = device["path"].as_str().unwrap_or("unknown");
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!(
                        "{path} · {}",
                        device["product"].as_str().unwrap_or("USB serial device")
                    ));
                    if ui
                        .add_enabled(state.session.is_none(), egui::Button::new("Select"))
                        .clicked()
                    {
                        self.settings.device = path.into();
                    }
                    if device["device_node_visible"] == false {
                        ui.colored_label(MUTED, "not exposed in this environment");
                    }
                });
            }
        }
        ui.add_space(20.0);
        ui.strong("Cadence and display");
        ui.add(
            egui::Slider::new(&mut self.settings.baseline_spm, 5.0..=60.0)
                .suffix(" spm")
                .text("Comfortable cadence"),
        );
        if let Some(progress) = state.calibration_progress {
            ui.add(egui::ProgressBar::new(progress).text("Row comfortably · 20 seconds"));
            if ui.button("Cancel calibration").clicked() {
                self.send(Command::CancelCalibration);
            }
        } else if ui
            .add_enabled(
                state.ready
                    && !state
                        .session
                        .as_ref()
                        .is_some_and(|s| s.purpose == SessionPurpose::Diagnostic),
                egui::Button::new("Calibrate from comfortable rowing"),
            )
            .clicked()
        {
            self.send(Command::Calibrate);
        }
        ui.add_space(8.0);
        ui.add(
            egui::Slider::new(&mut self.settings.smoothing_s, 0.0..=10.0)
                .suffix(" s")
                .text("Display smoothing"),
        );
        ui.add(egui::Slider::new(&mut self.settings.text_scale, 0.8..=2.0).text("Text size"));
        if ui.button("Save settings").clicked() {
            self.send(Command::SaveSettings(self.settings.clone()));
        }
        ui.add_space(16.0);
        ui.colored_label(MUTED,"Smoothing changes the display only. Comfortable cadence is a reference for the activities; it does not alter training measurements.");
        ui.small("Set smoothing to 0 for an unfiltered display. Cadence calibration sets a comfortable reference; it does not correct sensor units or readings.");
        ui.add_space(16.0);
        ui.strong("Local storage");
        ui.label(state.data_dir.display().to_string());
        ui.small("Sessions save incrementally. Closing during a workout keeps it as interrupted; Finish creates a completed workout.");
    }

    fn shortcuts(&mut self, ui: &egui::Ui, state: &ViewState) {
        if ui.ctx().egui_wants_keyboard_input() {
            return;
        }
        if ui.input(|i| i.key_pressed(egui::Key::F11)) {
            toggle_fullscreen(ui.ctx());
        }
        if ui.input(|i| i.key_pressed(egui::Key::Space))
            && let Some(session) = &state.session
        {
            self.send(if session.paused {
                Command::Resume
            } else {
                Command::Pause
            });
        }
        if self.tab == Tab::Settings && state.settings.input == InputMode::Simulator {
            if ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
                self.send(Command::SimulatorCadence(
                    (state.simulator_spm + 1.0).min(60.0),
                ));
            }
            if ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
                self.send(Command::SimulatorCadence(
                    (state.simulator_spm - 1.0).max(0.0),
                ));
            }
        }
    }

    fn shown_value(&mut self, ui: &mut egui::Ui, key: &str, value: String) {
        let response = ui.label(&value);
        if response.rect.intersects(ui.clip_rect()) {
            self.frame_readings.insert(key.into(), value);
        }
    }

    fn diagnostic_export(
        &mut self,
        ui: &mut egui::Ui,
        report: &serde_json::Value,
        state: &ViewState,
    ) {
        let Some(id) = report["session_id"].as_i64() else {
            return;
        };
        if self.diagnostic_report_id != Some(id) {
            self.diagnostic_report_id = Some(id);
            self.diagnostic_export_path = state
                .data_dir
                .join("exports")
                .join(format!("diagnostic-{id}.zip"))
                .to_string_lossy()
                .into_owned();
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("Diagnostic bundle");
            ui.add(
                egui::TextEdit::singleline(&mut self.diagnostic_export_path).desired_width(400.0),
            );
            if ui.button("Export diagnostic bundle").clicked() {
                self.send(Command::ExportDiagnostic {
                    session: id,
                    path: self.diagnostic_export_path.clone().into(),
                });
            }
        });
        ui.small("The ZIP contains raw traffic, UI output snapshots, settings, build identity, summary, and source observations. Existing files are preserved.");
    }

    fn metric_matrix(&mut self, ui: &mut egui::Ui, state: &ViewState) {
        for group in [
            "Live measurements",
            "Stroke / pulse information",
            "Monitor counters / clocks",
            "Workout / status / configuration",
        ] {
            ui.add_space(10.0);
            ui.strong(group);
            let columns = ((ui.available_width() + 10.0) / 250.0).floor().max(1.0) as usize;
            let metrics: Vec<_> = crate::metrics::REGISTRY
                .iter()
                .filter(|m| m.group == group)
                .collect();
            for row in metrics.chunks(columns) {
                ui.columns(columns, |uis| {
                    for (ui, m) in uis.iter_mut().zip(row) {
                        egui::Frame::new()
                            .fill(PANEL)
                            .inner_margin(10)
                            .corner_radius(8)
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(m.label);
                                let reading = state.raw.get(m.id);
                                let availability = reading
                                    .map_or(crate::metrics::Availability::Awaiting, |r| {
                                        r.availability
                                    });
                                let value = if availability
                                    == crate::metrics::Availability::NoSignal
                                {
                                    "No signal".into()
                                } else if let Some(r) = reading.filter(|r| r.timestamp_us.is_some())
                                {
                                    if m.id == "pace" {
                                        pace_text(Some(r.value))
                                    } else {
                                        format!("{:.2}", r.value)
                                    }
                                } else {
                                    "—".into()
                                };
                                let response =
                                    ui.label(RichText::new(&value).size(28.0).color(ACCENT));
                                ui.small(m.unit);
                                let status = reading
                                    .map(|r| {
                                        if r.timestamp_us.is_some() {
                                            format!("{:?} · {} ms", availability, r.age_ms)
                                        } else if availability
                                            == crate::metrics::Availability::Awaiting
                                        {
                                            "Awaiting first response".into()
                                        } else {
                                            format!("{:?} · no sample", availability)
                                        }
                                    })
                                    .unwrap_or_else(|| "Awaiting first response".into());
                                let status_response = ui.small(&status);
                                if response.rect.intersects(ui.clip_rect()) {
                                    self.frame_readings
                                        .insert(m.id.into(), format!("{value} {}", m.unit));
                                }
                                if status_response.rect.intersects(ui.clip_rect()) {
                                    self.frame_readings
                                        .insert(format!("{} availability", m.id), status);
                                }
                                egui::CollapsingHeader::new("Details").id_salt(m.id).show(
                                    ui,
                                    |ui| {
                                        ui.small(format!(
                                            "{} · {} · {:?}",
                                            m.address, m.width, m.encoding
                                        ));
                                        ui.small(m.verification);
                                        if let Some(r) = reading {
                                            ui.monospace(&r.raw);
                                            if m.encoding == crate::metrics::Encoding::Flags {
                                                ui.small(crate::metrics::flags(
                                                    m.id,
                                                    r.value as u32,
                                                ));
                                            }
                                        }
                                        ui.small(format!(
                                            "Presentation smoothing: {} s",
                                            state.settings.smoothing_s
                                        ));
                                        let smoothed = match m.id {
                                            "cadence" => state.metrics.cadence_spm,
                                            "speed" => state.metrics.speed_m_s,
                                            "pace" => state.metrics.pace_s_per_500m,
                                            "monitor_estimated_power" => {
                                                state.metrics.estimated_power_w
                                            }
                                            "heart_rate" => state.metrics.heart_rate_bpm,
                                            _ => None,
                                        };
                                        if let Some(value) = smoothed {
                                            ui.small(format!(
                                                "Presentation: {value:.2} {}",
                                                m.unit
                                            ));
                                        }
                                    },
                                );
                            });
                    }
                });
            }
        }
    }

    fn diagnostics(&mut self, ui: &mut egui::Ui, state: &ViewState) {
        let active = state
            .session
            .as_ref()
            .filter(|s| s.purpose == SessionPurpose::Diagnostic);
        ui.heading("Check S4 readings");
        ui.small(format!(
            "{} · Build {} · {}",
            state.connection,
            crate::BUILD_ID,
            crate::metrics::REGISTRY_ID
        ));
        ui.label(format!(
            "Source: {:?} · {}",
            state.settings.input, state.connection
        ));
        if ui.link("Configure in Settings").clicked() {
            self.tab = Tab::Settings;
        }
        if active.is_none() {
            ui.label("Record a video showing both displays with their numbers and units readable. Start the video first, then start this check. No handwritten readings are needed.");
            ui.small("Use the S4 cadence and /500 m screen initially. If watts need a different S4 screen, an optional second recording can cover it.");
            ui.add_space(10.0);
        }
        ui.add_space(12.0);
        if let Some(session) = active {
            egui::Frame::new().fill(PANEL).inner_margin(16).corner_radius(10).show(ui,|ui|{
                let timecode=diagnostic::timecode(session.offset_us);
                ui.horizontal(|ui|{
                    let on=session.offset_us/1_000_000%2==0;
                    let (rect,_)=ui.allocate_exact_size(Vec2::splat(18.0),egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(),7.0,if on {ACCENT}else{MUTED});
                    let response=ui.label(RichText::new(format!("SYNC {timecode}")).size(34.0).strong().color(ACCENT));
                    if response.rect.intersects(ui.clip_rect()) {self.frame_readings.insert("Diagnostic timecode".into(),timecode);}
                    ui.label(format!("/ 01:30 · {} UI frames",state.diagnostic_frames));
                });
                self.shown_value(ui,"Diagnostic prompt",diagnostic::prompt(session.offset_us).into());
                ui.add(egui::ProgressBar::new((session.offset_us as f32/diagnostic::TRIAL_US as f32).min(1.0)));
                if session.paused {ui.colored_label(Color32::from_rgb(245,199,112),"Workout totals are paused. The diagnostic timer and recording continue.");}
            });
        } else {
            if state.session.is_some() {
                ui.label("Finish the current workout before starting a diagnostic.");
            }
            ui.small("10 s rest · 30 s comfortable rowing · 20 s gentle cadence change · 20 s steady · 10 s rest. The check stops automatically and is excluded from normal training history.");
        }
        ui.add_space(14.0);
        ui.horizontal_wrapped(|ui| {
            ui.strong("Latest received readings · unfiltered");
            if ui.button("Retry unavailable reads").clicked() {
                self.send(Command::RetryReads);
            }
        });
        self.metric_matrix(ui, state);
        ui.add_space(10.0);
        egui::CollapsingHeader::new("Why totals and averages can differ").show(ui,|ui| {
            ui.label("S4 accumulated distance includes rowing before this session. Session distance counts rowing since the app started recording. Average pace uses app elapsed time; average cadence uses estimated active time.");
            ui.small("Live cadence, speed, and power mappings are provisional until compared with the visible S4. This check records evidence; it does not apply correction multipliers.");
        });
        ui.label(format!(
            "Display smoothing: {:.1} s · firmware: {} · build: {}",
            state.settings.smoothing_s,
            state.connection,
            crate::BUILD_ID
        ));
        if active.is_none()
            && let Some(report) = &state.last_diagnostic
        {
            ui.add_space(14.0);
            ui.strong(format!(
                "Last diagnostic #{} · {}",
                report["session_id"],
                report["status"].as_str().unwrap_or("unknown")
            ));
            self.diagnostic_export(ui, report, state);
        }
    }
}

impl eframe::App for Desktop {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render(ui);
    }
    fn on_exit(&mut self) {
        self.backend.shutdown();
    }
    fn output_hook(&mut self, _ctx: &egui::Context, _output: &mut egui::FullOutput) {
        self.submit_output_frame();
    }
}

fn configure_style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals(egui::Visuals::dark());
    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.spacing.item_spacing = Vec2::new(10.0, 10.0);
    style.spacing.button_padding = Vec2::new(14.0, 9.0);
    style.visuals.panel_fill = BACKGROUND;
    style.visuals.selection.bg_fill = Color32::from_rgb(38, 95, 89);
    style
        .text_styles
        .insert(egui::TextStyle::Heading, FontId::proportional(27.0));
    style
        .text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(17.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(17.0));
    style
        .text_styles
        .insert(egui::TextStyle::Small, FontId::proportional(13.0));
    ctx.set_style_of(egui::Theme::Dark, style);
}

fn toggle_fullscreen(ctx: &egui::Context) {
    let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen));
}

fn graph_value(metrics: &crate::live::LiveMetrics, index: usize) -> Option<f64> {
    match index {
        0 => metrics.cadence_spm,
        1 => metrics.pace_s_per_500m,
        2 => metrics.estimated_power_w,
        3 => metrics.speed_m_s,
        _ => metrics.heart_rate_bpm,
    }
}
fn graph(ui: &mut egui::Ui, samples: &[crate::live::GraphSample], index: usize, width: f32) {
    let (response, painter) = ui.allocate_painter(Vec2::new(width, 84.0), egui::Sense::hover());
    let rect = response.rect;
    let plot = egui::Rect::from_min_max(
        rect.min + Vec2::new(45.0, 5.0),
        rect.max - Vec2::new(8.0, 19.0),
    );
    let now = samples.last().map_or(0, |s| s.offset_us);
    let maximum = samples
        .iter()
        .filter_map(|s| graph_value(&s.metrics, index))
        .fold(1.0_f64, f64::max)
        * 1.1;
    let x = |t: u64| plot.right() - (now.saturating_sub(t) as f32 / 60_000_000.0) * plot.width();
    let y = |v: f64| plot.bottom() - (v / maximum) as f32 * plot.height();
    let label = |v: f64| {
        if index == 1 {
            pace_text(Some(v))
        } else {
            format!("{v:.0}")
        }
    };
    painter.rect_filled(plot, 0.0, PANEL);
    painter.text(
        egui::pos2(plot.left() - 4.0, plot.top()),
        egui::Align2::RIGHT_TOP,
        label(maximum),
        FontId::proportional(11.0),
        MUTED,
    );
    painter.text(
        egui::pos2(plot.left() - 4.0, plot.bottom()),
        egui::Align2::RIGHT_BOTTOM,
        "0",
        FontId::proportional(11.0),
        MUTED,
    );
    for (fraction, label) in [(0.0, "−60 s"), (0.5, "−30 s"), (1.0, "now")] {
        let at = plot.left() + fraction * plot.width();
        painter.line_segment(
            [egui::pos2(at, plot.top()), egui::pos2(at, plot.bottom())],
            Stroke::new(0.5, MUTED.gamma_multiply(0.3)),
        );
        painter.text(
            egui::pos2(at, plot.bottom() + 3.0),
            if fraction == 0.0 {
                egui::Align2::LEFT_TOP
            } else if fraction == 1.0 {
                egui::Align2::RIGHT_TOP
            } else {
                egui::Align2::CENTER_TOP
            },
            label,
            FontId::proportional(10.0),
            MUTED,
        );
    }
    for pair in samples.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if a.paused {
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(x(a.offset_us), plot.top()),
                    egui::pos2(x(b.offset_us), plot.bottom()),
                ),
                0.0,
                Color32::from_rgba_unmultiplied(245, 199, 112, 35),
            );
        }
        if a.generation == b.generation
            && b.offset_us - a.offset_us <= 300_000
            && let (Some(av), Some(bv)) = (
                graph_value(&a.metrics, index),
                graph_value(&b.metrics, index),
            )
        {
            painter.line_segment(
                [
                    egui::pos2(x(a.offset_us), y(av)),
                    egui::pos2(x(b.offset_us), y(bv)),
                ],
                Stroke::new(1.8, ACCENT),
            );
        }
    }
}

fn timestamp_text(ms: u64) -> String {
    let seconds = (ms / 1000).min(i64::MAX as u64) as libc::time_t;
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&seconds, &mut local) }.is_null() {
        return ms.to_string();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.tm_year + 1900,
        local.tm_mon + 1,
        local.tm_mday,
        local.tm_hour,
        local.tm_min
    )
}

pub fn run(data_dir: PathBuf) -> anyhow::Result<()> {
    let has_display = ["WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DISPLAY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    anyhow::ensure!(
        has_display,
        "No graphical desktop connection is available. Open a terminal from your graphical desktop (for example Konsole) and run the GUI there. This process needs WAYLAND_DISPLAY or WAYLAND_SOCKET for Wayland, or DISPLAY for X11. Check with: printenv WAYLAND_DISPLAY DISPLAY XDG_RUNTIME_DIR. SSH, text consoles, and isolated coding terminals may not inherit these variables."
    );
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("se.waterrower.companion")
            .with_inner_size([1100.0, 820.0])
            .with_min_inner_size([640.0, 580.0]),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        "WaterRower",
        options,
        Box::new(move |cc| Ok(Box::new(Desktop::new(&cc.egui_ctx, data_dir)))),
    )
    .map_err(|error| anyhow::anyhow!("Desktop window could not open: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{thread, time::Instant};

    fn wait(app: &Desktop, condition: impl Fn(&ViewState) -> bool) {
        let start = Instant::now();
        loop {
            let state = app.backend.snapshot();
            assert!(state.error.is_none(), "{:?}", state.error);
            if condition(&state) {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "desktop worker did not respond"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn frame(
        app: &mut Desktop,
        ctx: &egui::Context,
        size: [f32; 2],
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size.into())),
                events,
                ..Default::default()
            },
            |ui| app.render(ui),
        )
    }

    fn text(output: &egui::FullOutput) -> String {
        fn append(shape: &egui::epaint::Shape, text: &mut String) {
            match shape {
                egui::epaint::Shape::Text(t) => {
                    text.push_str(&t.galley.job.text);
                    text.push('\n');
                }
                egui::epaint::Shape::Vec(shapes) => {
                    for shape in shapes {
                        append(shape, text);
                    }
                }
                _ => {}
            }
        }
        let mut text = String::new();
        for shape in &output.shapes {
            append(&shape.shape, &mut text);
        }
        text
    }

    #[test]
    fn graph_time_axis_moves_from_old_on_left_to_new_on_right() {
        let ctx = egui::Context::default();
        let samples: Vec<_> = [0, 100_000, 200_000]
            .into_iter()
            .map(|offset_us| crate::live::GraphSample {
                offset_us,
                metrics: crate::live::LiveMetrics {
                    cadence_spm: Some(offset_us as f64 / 1e6),
                    ..Default::default()
                },
                paused: false,
                generation: 0,
            })
            .collect();
        let output = ctx.run_ui(Default::default(), |ui| graph(ui, &samples, 0, 500.0));
        let lines: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|s| {
                if let egui::epaint::Shape::LineSegment { points, stroke } = s.shape {
                    if stroke.color == ACCENT {
                        Some(points)
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .collect();
        output.drop_without_applying_deltas();
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|points| points[0].x < points[1].x));
        assert_eq!(lines[0][1].x, lines[1][0].x);
    }

    #[test]
    fn layouts_resize_and_keyboard_pause_uses_the_same_session() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Desktop::new(&ctx, dir.path().into());
        wait(&app, |s| s.initialized);
        app.backend
            .send(Command::Connect {
                input: InputMode::Simulator,
                device: "/dev/ttyACM0".into(),
            })
            .unwrap();
        wait(&app, |s| s.ready);
        app.backend.send(Command::Start).unwrap();
        wait(&app, |s| s.session.is_some());
        for size in [[1100.0, 820.0], [640.0, 580.0], [1600.0, 1000.0]] {
            let output = frame(&mut app, &ctx, size, Vec::new());
            let labels = text(&output);
            assert!(labels.contains("Elapsed"));
            assert!(labels.contains("Session distance"));
            if size[1] >= 820.0 {
                assert!(labels.contains("Heart rate"));
            }
            assert!(!labels.contains("input-source"));
            assert!(labels.contains("Pause"));
            output.drop_without_applying_deltas();
        }
        let key = egui::Event::Key {
            key: egui::Key::Space,
            physical_key: Some(egui::Key::Space),
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        frame(&mut app, &ctx, [1100.0, 820.0], vec![key]).drop_without_applying_deltas();
        wait(&app, |s| s.session.as_ref().is_some_and(|s| s.paused));
        app.backend
            .send(Command::Activity(Activity::Focus))
            .unwrap();
        wait(&app, |s| s.settings.activity == Activity::Focus);
        let output = frame(&mut app, &ctx, [1100.0, 820.0], Vec::new());
        assert!(text(&output).contains("JUST ROW"));
        output.drop_without_applying_deltas();
        for tab in [Tab::History, Tab::Settings] {
            app.tab = tab;
            let output = frame(&mut app, &ctx, [640.0, 580.0], Vec::new());
            assert!(text(&output).contains("Session #"));
            assert!(!text(&output).contains("Session distance"));
            output.drop_without_applying_deltas();
        }
        app.backend.shutdown();
    }

    #[test]
    fn every_diagnostic_card_is_reachable_and_source_controls_stay_in_settings() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Desktop::new(&ctx, dir.path().into());
        wait(&app, |s| s.initialized);
        app.backend
            .send(Command::Connect {
                input: InputMode::Simulator,
                device: "/dev/ttyACM0".into(),
            })
            .unwrap();
        wait(&app, |s| s.ready);
        app.backend.send(Command::StartDiagnostic).unwrap();
        wait(&app, |s| s.session.is_some());
        app.tab = Tab::Diagnostics;
        let mut seen = std::collections::BTreeSet::new();
        for i in 0..100 {
            let events = if i < 2 {
                Vec::new()
            } else {
                vec![
                    egui::Event::PointerMoved(egui::pos2(320.0, 450.0)),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Unknown,
                        delta: Vec2::new(0.0, -160.0),
                        modifiers: Default::default(),
                    },
                ]
            };
            let output = frame(&mut app, &ctx, [640.0, 580.0], events);
            let labels = text(&output);
            assert!(!labels.contains("Reconnect"));
            seen.extend(app.frame_readings.keys().cloned());
            output.drop_without_applying_deltas();
        }
        for metric in crate::metrics::REGISTRY {
            assert!(seen.contains(metric.id), "unreachable card {}", metric.id);
        }
        app.tab = Tab::Settings;
        let output = frame(&mut app, &ctx, [1100.0, 820.0], Vec::new());
        let labels = text(&output);
        output.drop_without_applying_deltas();
        assert!(labels.contains("Reconnect"));
        assert!(!labels.contains("Latest received readings"));
        app.backend.shutdown();
    }

    #[test]
    #[ignore = "requires a Vulkan adapter; writes target/desktop-preview.png"]
    fn render_desktop_with_vulkan() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Desktop::new(&ctx, dir.path().into());
        wait(&app, |s| s.initialized);
        app.backend
            .send(Command::Connect {
                input: InputMode::Simulator,
                device: "/dev/ttyACM0".into(),
            })
            .unwrap();
        wait(&app, |s| s.ready);
        let diagnostic = std::env::var_os("WATERROWER_PREVIEW_DIAGNOSTIC").is_some();
        if diagnostic {
            app.tab = Tab::Diagnostics;
        }
        app.backend
            .send(if diagnostic {
                Command::StartDiagnostic
            } else {
                Command::Start
            })
            .unwrap();
        wait(&app, |s| {
            s.session
                .as_ref()
                .is_some_and(|s| s.summary.observed_distance_m >= 3.0)
        });
        if std::env::var_os("WATERROWER_PREVIEW_FOCUS").is_some() {
            app.backend
                .send(Command::Activity(Activity::Focus))
                .unwrap();
            wait(&app, |s| s.settings.activity == Activity::Focus);
        }
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .unwrap();
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut renderer = eframe::egui_wgpu::Renderer::new(&device, format, Default::default());
        let small = std::env::var_os("WATERROWER_PREVIEW_SMALL").is_some();
        let width: u32 = if small { 640 } else { 1100 };
        let height: u32 = if small { 580 } else { 820 };
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("desktop preview"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        for _ in 0..3 {
            let mut output = frame(&mut app, &ctx, [width as f32, height as f32], Vec::new());
            let jobs = ctx.tessellate(std::mem::take(&mut output.shapes), output.pixels_per_point);
            for (id, deltas) in &output.textures_delta.set {
                for delta in deltas {
                    renderer.update_texture(&device, &queue, *id, delta);
                }
            }
            let screen = eframe::egui_wgpu::ScreenDescriptor {
                size_in_pixels: [width, height],
                pixels_per_point: output.pixels_per_point,
            };
            let mut encoder = device.create_command_encoder(&Default::default());
            let commands = renderer.update_buffers(&device, &queue, &mut encoder, &jobs, &screen);
            {
                let attachments = [Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })];
                let mut pass = encoder
                    .begin_render_pass(&wgpu::RenderPassDescriptor {
                        color_attachments: &attachments,
                        ..Default::default()
                    })
                    .forget_lifetime();
                renderer.render(&mut pass, &jobs, &screen);
            }
            queue.submit(commands.into_iter().chain([encoder.finish()]));
            for id in &output.textures_delta.free {
                renderer.free_texture(id);
            }
            output.drop_without_applying_deltas();
            app.submit_output_frame();
        }
        let stride = (width * 4).div_ceil(256) * 256;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("preview readback"),
            size: u64::from(stride * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            extent,
        );
        queue.submit([encoder.finish()]);
        let (sender, receiver) = std::sync::mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                sender.send(result).unwrap();
            });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(Duration::from_secs(30)),
            })
            .unwrap();
        receiver.recv().unwrap().unwrap();
        let mapped = buffer.slice(..).get_mapped_range().unwrap();
        let rgba: Vec<u8> = mapped
            .chunks(stride as usize)
            .flat_map(|row| row[..width as usize * 4].iter().copied())
            .collect();
        assert!(
            rgba.chunks(4).any(|pixel| pixel[1] > 150 && pixel[0] < 150),
            "expected accent-colored UI pixels"
        );
        std::fs::create_dir_all("target").unwrap();
        image::save_buffer(
            std::env::var("WATERROWER_PREVIEW_PATH").unwrap_or_else(|_| {
                if diagnostic {
                    "target/diagnostic-preview.png".into()
                } else {
                    "target/desktop-preview.png".into()
                }
            }),
            &rgba,
            width,
            height,
            image::ColorType::Rgba8,
        )
        .unwrap();
        drop(mapped);
        buffer.unmap();
        app.backend.shutdown();
    }

    #[test]
    fn diagnostic_output_records_the_same_strings_as_the_rendered_widgets() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Desktop::new(&ctx, dir.path().into());
        wait(&app, |s| s.initialized);
        app.backend
            .send(Command::Connect {
                input: InputMode::Simulator,
                device: "/dev/ttyACM0".into(),
            })
            .unwrap();
        wait(&app, |s| s.ready && s.metrics.cadence_spm.is_some());
        app.backend.send(Command::StartDiagnostic).unwrap();
        wait(&app, |s| s.session.is_some());
        app.tab = Tab::Diagnostics;
        let output = frame(&mut app, &ctx, [1100.0, 820.0], Vec::new());
        let labels = text(&output);
        assert!(labels.contains("SYNC"));
        assert!(labels.contains(crate::BUILD_ID));
        assert!(labels.contains("Latest received readings"));
        let expected = app.pending_frame.as_ref().unwrap().readings.clone();
        assert_eq!(expected["cadence"], "24.00 spm");
        assert!(expected.contains_key("monitor_estimated_power"));
        assert!(expected.contains_key("cadence availability"));
        assert!(labels.contains(&expected["Diagnostic timecode"]));
        output.drop_without_applying_deltas();
        app.submit_output_frame();
        wait(&app, |s| s.diagnostic_frames >= 1);
        app.backend.send(Command::StopDiagnostic).unwrap();
        wait(&app, |s| s.last_diagnostic.is_some());
        let report = app.backend.snapshot().last_diagnostic.unwrap();
        let capture = PathBuf::from(report["capture_path"].as_str().unwrap());
        let display = std::fs::read_to_string(capture.with_extension("display.jsonl")).unwrap();
        let row: crate::diagnostic::DisplayRow =
            serde_json::from_str(display.lines().next().unwrap()).unwrap();
        assert_eq!(row.readings, expected);
        assert!(row.offset_us >= row.displayed_offset_us);
        app.backend.shutdown();
    }
}
