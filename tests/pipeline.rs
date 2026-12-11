use serde_json::Value;
use std::{
    fs::{self, File},
    path::Path,
    process::{Command, Output},
};
use waterrower_game::{
    capture::{Direction, Metadata, Record, Source, write_record},
    storage::Store,
};

fn metadata() -> Metadata {
    Metadata {
        version: 1,
        source: Source::Synthetic,
        started_unix_ms: 1000,
        device: "test fixture".into(),
        baud: 115200,
        profile: "s4-candidate-v1".into(),
        firmware: None,
        purpose: Default::default(),
        build_id: None,
        calculation_policy: None,
    }
}
fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_waterrower-game"))
        .args(args)
        .output()
        .unwrap()
}
fn success(args: &[&str]) -> Output {
    let output = run(args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}
fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}
fn rx(seconds: u64, text: &str) -> Record {
    Record::Io {
        offset_us: seconds * 1_000_000,
        direction: Direction::Rx,
        bytes: text.as_bytes().to_vec(),
    }
}
fn connection(seconds: u64, connected: bool) -> Record {
    Record::Connection {
        offset_us: seconds * 1_000_000,
        connected,
        reason: "fixture".into(),
    }
}

#[test]
fn replay_preserves_gaps_resets_units_and_known_totals() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("fixture.jsonl");
    let db = dir.path().join("sessions.sqlite");
    let csv = dir.path().join("session.csv");
    let mut file = File::create(&input).unwrap();
    let records = [
        Record::Header {
            metadata: metadata(),
        },
        connection(0, true),
        rx(0, "IV40210\nIDD0550064\n"),
        rx(1, "SS\nIDD0550067\n"),
        rx(2, "SE\nIDD055006A\n"),
        rx(3, "SS\nIDD055006D\n"),
        connection(4, false),
        connection(10, true),
        rx(10, "IDD05501F4\n"),
        rx(11, "SS\nIDD05501F7\n"),
        rx(12, "IDD0550001\n"),
        rx(13, "IDD0550004\nIDS1A918\nIDD0880064\nPZ\n"),
        Record::End {
            offset_us: 14_000_000,
            reason: "done".into(),
        },
    ];
    for record in records {
        write_record(&mut file, &record).unwrap();
    }
    let output = success(&["replay", path(&input), "--db", path(&db)]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "finished");
    assert_eq!(report["replay"], true);
    assert_eq!(report["metadata"]["source"], "synthetic");
    assert_eq!(report["summary"]["observed_distance_m"], 15.0);
    assert_eq!(report["summary"]["strokes"], 3);
    assert_eq!(report["summary"]["active_s"], 6.0);
    assert_eq!(report["summary"]["elapsed_s"], 14.0);
    assert_eq!(report["summary"]["counter_resets"], 1);
    assert_eq!(report["summary"]["gaps"], 1);
    assert_eq!(report["summary"]["malformed_frames"], 1);
    assert_eq!(report["summary"]["incomplete"], true);
    let second = success(&["replay", path(&input), "--db", path(&db)]);
    let again: Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(again["summary"], report["summary"]);
    success(&["export", "1", "--db", path(&db), "--output", path(&csv)]);
    let mut reader = csv::Reader::from_path(&csv).unwrap();
    let rows: Vec<_> = reader.records().map(Result::unwrap).collect();
    assert!(rows.iter().any(|r| &r[8] == "disconnected"));
    assert!(rows.iter().any(|r| &r[8] == "counter_reset"));
    assert!(
        rows.iter()
            .any(|r| &r[9] == "cadence" && &r[10] == "24" && &r[11] == "spm")
    );
    assert!(
        rows.iter()
            .any(|r| &r[9] == "monitor_estimated_power" && &r[11] == "W")
    );
    assert!(
        !run(&["export", "1", "--db", path(&db), "--output", path(&csv)])
            .status
            .success()
    );
}

#[test]
fn simulation_and_interrupted_capture_are_distinguished() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("synthetic.jsonl");
    let db = dir.path().join("sessions.sqlite");
    success(&["simulate", "--output", path(&input), "--seconds", "12"]);
    let output = success(&["replay", path(&input), "--db", path(&db)]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["summary"]["observed_distance_m"], 36.0);
    assert_eq!(report["summary"]["strokes"], 5);
    assert_eq!(report["summary"]["active_s"], 12.0);
    assert_eq!(report["summary"]["incomplete"], false);

    let text = fs::read_to_string(&input).unwrap();
    let mut lines: Vec<_> = text.lines().collect();
    lines.pop(); // simulate a crash before End, with a torn final write
    fs::write(&input, format!("{}\n{{partial", lines.join("\n"))).unwrap();
    let output = success(&["replay", path(&input), "--db", path(&db)]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "interrupted");
    assert_eq!(report["summary"]["incomplete"], true);
    assert_eq!(report["summary"]["elapsed_s"], 12.0);
}

#[test]
fn corrupt_and_out_of_order_records_fail_without_losing_committed_data() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("bad.jsonl");
    let db = dir.path().join("sessions.sqlite");
    let mut file = File::create(&input).unwrap();
    for record in [
        Record::Header {
            metadata: metadata(),
        },
        connection(0, true),
        rx(2, "SS\n"),
        rx(1, "SE\n"),
    ] {
        write_record(&mut file, &record).unwrap();
    }
    assert!(
        !run(&["replay", path(&input), "--db", path(&db)])
            .status
            .success()
    );
    let report = Store::open(&db).unwrap().report(1).unwrap();
    assert_eq!(report["status"], "interrupted");
    assert_eq!(report["summary"]["strokes"], 1);
    assert_eq!(report["summary"]["elapsed_s"], 2.0);
}

#[test]
fn silence_breaks_counter_baseline_and_caps_active_time() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("gap.jsonl");
    let db = dir.path().join("sessions.sqlite");
    let mut file = File::create(&input).unwrap();
    for record in [
        Record::Header {
            metadata: metadata(),
        },
        connection(0, true),
        rx(0, "SS\nIDD0550000\n"),
        rx(1, "IDD0550003\n"),
        rx(10, "IDD055001E\n"),
        rx(11, "IDD0550021\n"),
        Record::End {
            offset_us: 11_000_000,
            reason: "done".into(),
        },
    ] {
        write_record(&mut file, &record).unwrap();
    }
    let output = success(&["replay", path(&input), "--db", path(&db)]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["summary"]["observed_distance_m"], 6.0);
    assert_eq!(report["summary"]["active_s"], 4.0);
    assert_eq!(report["summary"]["gaps"], 1);
}

#[test]
fn reopening_store_recovers_running_sessions_and_rejects_concurrent_owner() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("sessions.sqlite");
    {
        let mut store = Store::open(&db).unwrap();
        store
            .start(&metadata(), Path::new("capture.jsonl"), false)
            .unwrap();
        assert!(Store::open(&db).is_err());
    }
    let store = Store::open(&db).unwrap();
    let report = store.report(1).unwrap();
    assert_eq!(report["status"], "interrupted");
    assert_eq!(report["summary"]["incomplete"], true);
}

#[test]
fn real_s4_210_excerpt_replays_with_known_decoding_results() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("real.sqlite");
    let input = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/s4-2.10-first20s.jsonl");
    let output = success(&["replay", path(&input), "--db", path(&db)]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["metadata"]["source"], "hardware_unverified");
    // This is an excerpt without End, not an independently validated workout.
    assert_eq!(report["status"], "interrupted");
    assert_eq!(report["summary"]["observed_distance_m"], 12.0);
    assert_eq!(report["summary"]["strokes"], 5);
    assert_eq!(report["summary"]["measurement_samples"]["distance"], 19);
    assert_eq!(report["summary"]["malformed_frames"], 0);
    assert_eq!(report["summary"]["counter_resets"], 0);
    assert_eq!(report["summary"]["gaps"], 0);
    assert_eq!(report["summary"]["elapsed_s"], 19.987353);
}

#[test]
fn desktop_controls_survive_replay_and_abort_is_not_a_completed_workout() {
    use waterrower_game::capture::Control;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("controls.sqlite");
    let input = dir.path().join("controls.jsonl");
    let mut metadata = metadata();
    metadata.version = 2;
    let mut file = File::create(&input).unwrap();
    for record in [
        Record::Header { metadata },
        connection(0, true),
        rx(0, "IDD0550064\nSS\n"),
        Record::Control {
            offset_us: 2_000_000,
            command: Control::Pause {
                reason: "manual".into(),
            },
        },
        rx(3, "IDD05500C8\nSS\n"),
        Record::Control {
            offset_us: 4_000_000,
            command: Control::Mode {
                mode: "Focus".into(),
            },
        },
        Record::Control {
            offset_us: 6_000_000,
            command: Control::Resume,
        },
        rx(6, "IDD055012C\n"),
        rx(7, "IDD0550136\nSS\n"),
        Record::Abort {
            offset_us: 8_000_000,
            reason: "application closed".into(),
        },
    ] {
        write_record(&mut file, &record).unwrap();
    }
    let output = success(&["replay", path(&input), "--db", path(&db)]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "interrupted");
    assert_eq!(report["summary"]["observed_distance_m"], 10.0);
    assert_eq!(report["summary"]["strokes"], 2);
    assert_eq!(report["summary"]["active_s"], 3.0);
    assert_eq!(report["summary"]["elapsed_s"], 8.0);
    let csv = dir.path().join("controls.csv");
    success(&["export", "1", "--db", path(&db), "--output", path(&csv)]);
    let csv = fs::read_to_string(csv).unwrap();
    assert!(csv.contains("paused"));
    assert!(csv.contains("resumed"));
    assert!(csv.contains("mode_changed"));
}
