use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    time::{Duration, Instant},
};
use waterrower_game::{
    capture::{Direction, Metadata, Record, SessionPurpose, Source},
    diagnostic::{self, DisplayFrame, DisplayRow, Manifest, Recording},
    journal::Journal,
    live::{LiveMetrics, RawReading},
    runtime::Settings,
    storage::Store,
};

fn metadata() -> Metadata {
    Metadata {
        version: 3,
        source: Source::HardwareUnverified,
        started_unix_ms: 1000,
        device: "test S4".into(),
        baud: 115200,
        profile: "s4-candidate-v1".into(),
        firmware: Some("02.10".into()),
        purpose: SessionPurpose::Diagnostic,
        build_id: Some(waterrower_game::BUILD_ID.into()),
        calculation_policy: Some(waterrower_game::training::POLICY.into()),
    }
}
fn frame(id: i64, at: Instant) -> DisplayFrame {
    DisplayFrame {
        session_id: id,
        captured_at: at,
        displayed_offset_us: 1_200_000,
        page: "diagnostics".into(),
        readings: BTreeMap::from([
            ("Cadence".into(), "24 spm".into()),
            ("Diagnostic timecode".into(), "00:01.2".into()),
        ]),
        metrics: LiveMetrics {
            speed_m_s: Some(3.0),
            heart_rate_bpm: None,
            cadence_spm: Some(24.0),
            pace_s_per_500m: Some(500.0 / 3.0),
            estimated_power_w: Some(100.0),
        },
        raw: BTreeMap::from([(
            "cadence".into(),
            RawReading {
                raw: "IDS1A918".into(),
                timestamp_us: Some(0),
                availability: waterrower_game::metrics::Availability::Available,
                value: 24.0,
                unit: "spm".into(),
                address: "1A9".into(),
                age_ms: 100,
            },
        )]),
        smoothing_s: 3.0,
        connection: "S4 connected · 02.10".into(),
        paused: false,
    }
}
fn entry(archive: &mut zip::ZipArchive<File>, name: &str) -> String {
    let mut content = String::new();
    archive
        .by_name(name)
        .unwrap()
        .read_to_string(&mut content)
        .unwrap();
    content
}

#[test]
fn bundle_retains_raw_bytes_actual_display_times_and_diagnostic_provenance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("check.jsonl");
    let mut store = Store::open(&dir.path().join("log.sqlite")).unwrap();
    let mut journal = Journal::create(&mut store, &path, metadata()).unwrap();
    let id = journal.id;
    let mut recording =
        Recording::create(id, &path, metadata(), Settings::default(), BTreeMap::new()).unwrap();
    journal
        .record(
            &mut store,
            Record::Connection {
                offset_us: 0,
                connected: true,
                reason: "fixture".into(),
            },
        )
        .unwrap();
    for (second, bytes) in [
        (0, "SS\nIDD0550064\nIDS1A918\nIDD148012C\nIDD0880064\n"),
        (1, "IDD0550067\n"),
        (2, "IDD055006A\n"),
        (3, "SS\nIDD055006D\n"),
    ] {
        journal
            .record(
                &mut store,
                Record::Io {
                    offset_us: second * 1_000_000,
                    direction: Direction::Rx,
                    bytes: bytes.as_bytes().into(),
                },
            )
            .unwrap();
    }
    let origin = Instant::now();
    recording
        .record_frame(origin, frame(id, origin + Duration::from_micros(1_300_000)))
        .unwrap();
    let mut wrong = frame(id + 1, origin + Duration::from_secs(2));
    assert!(recording.record_frame(origin, wrong.clone()).is_err());
    wrong.session_id = id;
    wrong.captured_at = origin;
    assert!(recording.record_frame(origin, wrong).is_err());
    let zip = dir.path().join("check.zip");
    assert!(
        diagnostic::export_bundle(&store, id, &zip).is_err(),
        "active recording cannot be exported"
    );
    journal
        .record(
            &mut store,
            Record::End {
                offset_us: 3_000_000,
                reason: "done".into(),
            },
        )
        .unwrap();
    recording.finish("finished").unwrap();
    let before = store.report(id).unwrap();
    assert!(store.history(false).unwrap().is_empty());
    assert_eq!(
        store.history(true).unwrap()[0].purpose,
        SessionPurpose::Diagnostic
    );
    diagnostic::export_bundle(&store, id, &zip).unwrap();
    assert_eq!(
        before,
        store.report(id).unwrap(),
        "export must not rewrite a saved summary"
    );
    assert!(
        diagnostic::export_bundle(&store, id, &zip).is_err(),
        "existing bundle must not be overwritten"
    );
    let mut archive = zip::ZipArchive::new(File::open(&zip).unwrap()).unwrap();
    assert_eq!(
        entry(&mut archive, "capture.jsonl"),
        fs::read_to_string(&path).unwrap()
    );
    let manifest: Manifest = serde_json::from_str(&entry(&mut archive, "manifest.json")).unwrap();
    assert_eq!(manifest.display_frames, 1);
    assert_eq!(manifest.status, "finished");
    assert_eq!(manifest.build_id, waterrower_game::BUILD_ID);
    assert_eq!(manifest.source_sha256.len(), 64);
    assert_eq!(manifest.metadata.purpose, SessionPurpose::Diagnostic);
    let text = entry(&mut archive, "display.jsonl");
    let row: DisplayRow = serde_json::from_str(text.trim()).unwrap();
    assert_eq!(row.offset_us, 1_300_000);
    assert_eq!(row.displayed_offset_us, 1_200_000);
    assert_eq!(row.readings["Cadence"], "24 spm");
    assert_eq!(row.raw["cadence"].age_ms, 100);
    assert!(entry(&mut archive, "observations.csv").contains("diagnostic"));
    let checks: serde_json::Value =
        serde_json::from_str(&entry(&mut archive, "consistency.json")).unwrap();
    assert_eq!(checks["stroke_starts"], 2);
    assert_eq!(checks["median_interstroke_spm"], 20.0);
    assert_eq!(checks["first_distance_counter_m"], 100.0);
    assert_eq!(checks["last_distance_counter_m"], 109.0);
}

#[test]
fn interrupted_diagnostics_recover_complete_frames_and_preserve_corruption_errors() {
    let dir = tempfile::tempdir().unwrap();
    let capture = dir.path().join("crash.jsonl");
    let db = dir.path().join("log.sqlite");
    let display = capture.with_extension("display.jsonl");
    {
        let mut store = Store::open(&db).unwrap();
        let mut journal = Journal::create(&mut store, &capture, metadata()).unwrap();
        let mut recording = Recording::create(
            journal.id,
            &capture,
            metadata(),
            Settings::default(),
            BTreeMap::new(),
        )
        .unwrap();
        journal
            .record(
                &mut store,
                Record::Connection {
                    offset_us: 0,
                    connected: true,
                    reason: "fixture".into(),
                },
            )
            .unwrap();
        let origin = Instant::now();
        recording
            .record_frame(origin, frame(journal.id, origin + Duration::from_secs(2)))
            .unwrap();
        recording.sync().unwrap(); // no End or final manifest, like an unexpected exit
    }
    OpenOptions::new()
        .append(true)
        .open(&display)
        .unwrap()
        .write_all(b"{partial")
        .unwrap();
    let store = Store::open(&db).unwrap();
    let latest = store.latest_diagnostic().unwrap().unwrap();
    assert_eq!(latest["status"], "interrupted");
    assert!(store.history(false).unwrap().is_empty());
    let zip = dir.path().join("recovered.zip");
    diagnostic::export_bundle(&store, 1, &zip).unwrap();
    let mut archive = zip::ZipArchive::new(File::open(zip).unwrap()).unwrap();
    let manifest: Manifest = serde_json::from_str(&entry(&mut archive, "manifest.json")).unwrap();
    assert_eq!(manifest.status, "interrupted");
    assert_eq!(manifest.display_frames, 1);
    assert!(!entry(&mut archive, "display.jsonl").contains("partial"));
    OpenOptions::new()
        .append(true)
        .open(&display)
        .unwrap()
        .write_all(b"}\n")
        .unwrap();
    let bad = dir.path().join("bad.zip");
    assert!(diagnostic::export_bundle(&store, 1, &bad).is_err());
    assert!(!bad.exists());
}

#[test]
fn prompts_and_timecode_use_the_capture_time_origin() {
    for (seconds, word) in [
        (0, "Rest"),
        (10, "steadily"),
        (40, "change"),
        (60, "Return"),
        (80, "Stop"),
        (90, "complete"),
    ] {
        assert!(diagnostic::prompt(seconds * 1_000_000).contains(word));
    }
    assert_eq!(diagnostic::timecode(65_345_678), "01:05.3");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let checks =
        diagnostic::consistency(&root.join("tests/fixtures/s4-2.10-first20s.jsonl")).unwrap();
    assert_eq!(checks["stroke_starts"], 5);
    assert_eq!(checks["stroke_ends"], 5);
    assert_eq!(checks["capture_has_end"], false);
}
