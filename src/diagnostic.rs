//! Evidence for comparing the real monitor with UI output; no correction factors.
use crate::{
    capture::Metadata,
    live::{LiveMetrics, RawReading},
    runtime::Settings,
    storage::Store,
    training::POLICY,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};

pub const TRIAL_US: u64 = 90_000_000;
pub const BUNDLE_VERSION: u32 = 2;

pub fn prompt(offset_us: u64) -> &'static str {
    match offset_us / 1_000_000 {
        0..10 => "Rest. Keep both displays visible in the video.",
        10..40 => "Row steadily at a comfortable rhythm.",
        40..60 => "Gently change your cadence; no hard effort is needed.",
        60..80 => "Return to a comfortable, steady rhythm.",
        80..90 => "Stop rowing and let the monitor settle.",
        _ => "Diagnostic complete.",
    }
}

pub fn timecode(offset_us: u64) -> String {
    let ms = offset_us / 1000;
    format!("{:02}:{:02}.{}", ms / 60_000, ms / 1000 % 60, ms / 100 % 10)
}

#[derive(Debug, Clone)]
pub struct DisplayFrame {
    pub session_id: i64,
    pub captured_at: Instant,
    pub displayed_offset_us: u64,
    pub page: String,
    pub readings: BTreeMap<String, String>,
    pub metrics: LiveMetrics,
    pub raw: BTreeMap<String, RawReading>,
    pub smoothing_s: f64,
    pub connection: String,
    pub paused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayRow {
    pub sequence: u64,
    pub offset_us: u64,
    pub displayed_offset_us: u64,
    pub page: String,
    pub readings: BTreeMap<String, String>,
    pub metrics: LiveMetrics,
    pub raw: BTreeMap<String, RawReading>,
    pub smoothing_s: f64,
    pub connection: String,
    pub paused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub bundle_version: u32,
    #[serde(default)]
    pub registry_identity: String,
    pub session_id: i64,
    pub build_id: String,
    pub source_sha256: String,
    pub app_version: String,
    pub metadata: Metadata,
    pub settings_at_start: Settings,
    pub initial_readings: BTreeMap<String, RawReading>,
    pub calculation_policy: String,
    pub planned_duration_s: u64,
    pub status: String,
    pub display_frames: u64,
    pub comparison_notes: Vec<String>,
}

pub struct Recording {
    pub manifest: Manifest,
    pub display_path: PathBuf,
    manifest_path: PathBuf,
    writer: BufWriter<File>,
    last_sync_us: u64,
    last_frame_us: u64,
}

impl Recording {
    pub fn create(
        session_id: i64,
        capture: &Path,
        metadata: Metadata,
        settings: Settings,
        raw: BTreeMap<String, RawReading>,
    ) -> Result<Self> {
        let manifest_path = capture.with_extension("diagnostic.json");
        let display_path = capture.with_extension("display.jsonl");
        let manifest=Manifest { registry_identity:crate::metrics::REGISTRY_ID.into(),bundle_version:BUNDLE_VERSION,session_id,build_id:crate::BUILD_ID.into(),source_sha256:crate::SOURCE_SHA256.into(),app_version:env!("CARGO_PKG_VERSION").into(),metadata,settings_at_start:settings,initial_readings:raw,calculation_policy:POLICY.into(),planned_duration_s:90,status:"running".into(),display_frames:0,comparison_notes:vec![
            "Video analysis is performed separately; no measurements have been calibrated by this recording.".into(),
            "Monitor accumulated distance and app session distance have different baselines.".into(),
            "App average pace uses elapsed time; average cadence uses estimated active time.".into(),
            "Register 055 is a candidate metre counter; 1A9 is candidate spm; 088 is candidate estimated watts; 14A is candidate averaged cm/s, converted to m/s in profile v2; legacy profile v1 used 148. Widths are D/S/D/D. Verify live metrics against visible S4 units.".into(),
            "UI output snapshots describe rendered strings and sample age. Actual presentation and monitor update timing are established by the video.".into(),
        ] };
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&manifest_path)?;
        serde_json::to_writer_pretty(&mut file, &manifest)?;
        file.sync_data()?;
        let writer = BufWriter::new(
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&display_path)?,
        );
        Ok(Self {
            manifest,
            manifest_path,
            display_path,
            writer,
            last_sync_us: 0,
            last_frame_us: 0,
        })
    }

    pub fn record_frame(&mut self, origin: Instant, frame: DisplayFrame) -> Result<()> {
        ensure!(
            frame.session_id == self.manifest.session_id,
            "Display frame belongs to another diagnostic"
        );
        let offset_us = frame
            .captured_at
            .saturating_duration_since(origin)
            .as_micros() as u64;
        ensure!(
            frame.captured_at >= origin && frame.displayed_offset_us <= offset_us,
            "UI and capture clocks have different origins"
        );
        ensure!(
            offset_us >= self.last_frame_us,
            "Display frame time moved backwards"
        );
        let row = DisplayRow {
            sequence: self.manifest.display_frames,
            offset_us,
            displayed_offset_us: frame.displayed_offset_us,
            page: frame.page,
            readings: frame.readings,
            metrics: frame.metrics,
            raw: frame.raw,
            smoothing_s: frame.smoothing_s,
            connection: frame.connection,
            paused: frame.paused,
        };
        serde_json::to_writer(&mut self.writer, &row)?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()?;
        self.manifest.display_frames += 1;
        self.last_frame_us = offset_us;
        if offset_us.saturating_sub(self.last_sync_us) >= 1_000_000 {
            self.sync()?;
            self.last_sync_us = offset_us;
        }
        Ok(())
    }

    pub fn sync(&mut self) -> Result<()> {
        self.writer.flush()?;
        self.writer.get_ref().sync_data()?;
        Ok(())
    }

    pub fn finish(&mut self, status: &str) -> Result<()> {
        self.sync()?;
        self.manifest.status = status.into();
        // The raw files remain authoritative if exit interrupts this summary update.
        let temporary = self.manifest_path.with_extension("json.tmp");
        let mut file = File::create(&temporary)?;
        serde_json::to_writer_pretty(&mut file, &self.manifest)?;
        file.sync_data()?;
        fs::rename(temporary, &self.manifest_path)?;
        Ok(())
    }
}

pub fn export_bundle(store: &Store, session: i64, output: &Path) -> Result<()> {
    let report = store.report(session)?;
    ensure!(
        report["replay"] == false,
        "Export GUI evidence from the original recording database, rather than a raw-data replay"
    );
    let metadata: Metadata = serde_json::from_value(report["metadata"].clone())?;
    ensure!(
        metadata.purpose == crate::capture::SessionPurpose::Diagnostic,
        "This is not a diagnostic session"
    );
    ensure!(
        report["status"] != "running",
        "Stop the diagnostic before exporting"
    );
    let capture = PathBuf::from(
        report["capture_path"]
            .as_str()
            .context("missing capture path")?,
    );
    let mut raw = File::open(&capture)?;
    let mut manifest: Manifest =
        serde_json::from_reader(File::open(capture.with_extension("diagnostic.json"))?)?;
    manifest.status = report["status"].as_str().unwrap_or("interrupted").into();
    // Recover complete UI frames after a crash, ignoring only an incomplete tail.
    let mut display = Vec::new();
    let mut frames = 0;
    let mut previous_us = 0;
    let mut reader = BufReader::new(File::open(capture.with_extension("display.jsonl"))?);
    loop {
        let mut line = String::new();
        let count = reader.by_ref().take(1024 * 1024 + 1).read_line(&mut line)?;
        ensure!(
            line.len() <= 1024 * 1024,
            "display frame exceeds size limit"
        );
        if count == 0 || !line.ends_with('\n') {
            break;
        }
        let row: DisplayRow = serde_json::from_str(&line)?;
        ensure!(
            row.sequence == frames && row.offset_us >= previous_us,
            "invalid UI frame sequence"
        );
        frames += 1;
        previous_us = row.offset_us;
        display.extend_from_slice(line.as_bytes());
    }
    manifest.display_frames = frames;
    let mut csv = Vec::new();
    store.export(session, &mut csv)?;
    let checks = consistency(&capture)?;
    // Construct the complete archive before publishing a new destination file.
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    archive.start_file("capture.jsonl", options)?;
    std::io::copy(&mut raw, &mut archive)?;
    for (name, bytes) in [
        (
            "registry.json",
            serde_json::to_vec_pretty(crate::metrics::REGISTRY)?,
        ),
        ("display.jsonl", display),
        ("manifest.json", serde_json::to_vec_pretty(&manifest)?),
        ("summary.json", serde_json::to_vec_pretty(&report)?),
        ("observations.csv", csv),
        ("consistency.json", serde_json::to_vec_pretty(&checks)?),
    ] {
        archive.start_file(name, options)?;
        archive.write_all(&bytes)?;
    }
    let bytes = archive.finish()?.into_inner();
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(output)?;
    if let Err(error) = file.write_all(&bytes).and_then(|_| file.sync_data()) {
        drop(file);
        let _ = fs::remove_file(output);
        return Err(error.into());
    }
    Ok(())
}

/// Coarse independent checks, deliberately not a calibration or pass/fail score.
pub fn consistency(path: &Path) -> Result<serde_json::Value> {
    use crate::{
        capture::{self, Processor, Record},
        protocol::Event,
    };
    let mut reader = BufReader::new(File::open(path)?);
    let Some(Record::Header { metadata }) = capture::read_record(&mut reader)? else {
        anyhow::bail!("Missing capture header")
    };
    let mut processor = Processor::new(metadata)?;
    let mut starts = 0;
    let mut ends = 0;
    let mut previous_stroke = None;
    let mut rates = Vec::<f64>::new();
    let mut first_distance = None;
    let mut last_distance = None;
    let mut windows = BTreeMap::<u64, Window>::new();
    while let Some(record) = capture::read_record(&mut reader)? {
        for observation in processor.consume(&record)? {
            let bucket = observation.offset_us / 10_000_000;
            let window = windows.entry(bucket).or_default();
            match observation.event {
                Event::Connected
                | Event::Disconnected { .. }
                | Event::CounterReset { .. }
                | Event::Paused { .. }
                | Event::Resumed => {
                    previous_stroke = None;
                    window.boundary = true;
                }
                Event::StrokeStart => {
                    starts += 1;
                    if let Some(previous) = previous_stroke
                        && observation.offset_us > previous
                    {
                        rates.push(60_000_000.0 / (observation.offset_us - previous) as f64);
                    }
                    previous_stroke = Some(observation.offset_us);
                }
                Event::StrokeEnd => ends += 1,
                Event::Measurement { metric, value, .. } if metric == "distance" => {
                    first_distance.get_or_insert(value);
                    last_distance = Some(value);
                    window.distance.push((observation.offset_us, value));
                }
                Event::Measurement { metric, value, .. } if metric == "speed" => {
                    window.speed.push(value)
                }
                Event::Measurement { metric, value, .. } if metric == "cadence" => {
                    window.cadence.push(value)
                }
                _ => {}
            }
        }
    }
    processor.interrupt();
    rates.sort_by(f64::total_cmp);
    let median = if rates.is_empty() {
        None
    } else {
        Some((rates[(rates.len() - 1) / 2] + rates[rates.len() / 2]) / 2.0)
    };
    let windows:Vec<_>=windows.into_iter().map(|(bucket,w)|{
        let derived=if !w.boundary && let (Some(first),Some(last))=(w.distance.first(),w.distance.last()) && last.0>first.0 && last.1>=first.1 {Some((last.1-first.1)/((last.0-first.0) as f64/1e6))}else{None};
        let mean=|samples:&Vec<f64>|if samples.is_empty(){None}else{Some(samples.iter().sum::<f64>()/samples.len() as f64)};
        serde_json::json!({"start_s":bucket*10,"distance_sample_count":w.distance.len(),"speed_sample_count":w.speed.len(),"segment_boundary":w.boundary,"distance_derived_m_s":derived,"candidate_speed_mean_m_s":mean(&w.speed),"candidate_cadence_mean_spm":mean(&w.cadence)})
    }).collect();
    Ok(
        serde_json::json!({"analysis_build_id":crate::BUILD_ID,"analyzer_version":1,"note":"Coarse checks only. Quantized distance, irregular sampling, stroke phase, and monitor filtering can differ from instantaneous readings; compare against the video before changing units or calculations.","stroke_starts":starts,"stroke_ends":ends,"median_interstroke_spm":median,"first_distance_counter_m":first_distance,"last_distance_counter_m":last_distance,"windows":windows,"capture_has_end":processor.ended(),"summary":processor.summary()}),
    )
}

#[derive(Default)]
struct Window {
    distance: Vec<(u64, f64)>,
    speed: Vec<f64>,
    cadence: Vec<f64>,
    boundary: bool,
}
