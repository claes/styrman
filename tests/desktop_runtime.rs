use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};
use waterrower_game::{
    runtime::{Activity, Backend, Command, InputMode, Settings, ViewState},
    storage::Store,
};

fn wait(backend: &Backend, condition: impl Fn(&ViewState) -> bool) -> ViewState {
    let start = Instant::now();
    loop {
        let state = backend.snapshot();
        assert!(state.error.is_none(), "{:?}", state.error);
        if condition(&state) {
            return state;
        }
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "Timed out: {state:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn simulator_workout_runs_without_repaints_and_requires_resume_after_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let mut backend = Backend::spawn(dir.path().into());
    wait(&backend, |s| s.initialized);
    backend
        .send(Command::Connect {
            input: InputMode::Simulator,
            device: "/dev/ttyACM0".into(),
        })
        .unwrap();
    wait(&backend, |s| s.ready);
    backend.send(Command::Start).unwrap();
    let initial = wait(&backend, |s| {
        s.session
            .as_ref()
            .is_some_and(|s| s.summary.observed_distance_m >= 2.0)
    });
    let id = initial.session.as_ref().unwrap().id;
    backend.send(Command::Pause).unwrap();
    let paused = wait(&backend, |s| s.session.as_ref().is_some_and(|s| s.paused));
    let distance = paused.session.as_ref().unwrap().summary.observed_distance_m;
    let time = paused.session.as_ref().unwrap().summary.elapsed_s;
    let activity_time = paused.session.as_ref().unwrap().activity_s;
    let later = wait(&backend, |s| {
        s.session
            .as_ref()
            .is_some_and(|s| s.summary.elapsed_s > time + 0.4)
    });
    assert_eq!(
        later.session.as_ref().unwrap().summary.observed_distance_m,
        distance
    );
    assert_eq!(later.session.as_ref().unwrap().activity_s, activity_time);
    backend.send(Command::Activity(Activity::Focus)).unwrap();
    let changed = wait(&backend, |s| s.settings.activity == Activity::Focus);
    assert_eq!(changed.session.as_ref().unwrap().id, id);
    backend.send(Command::Disconnect).unwrap();
    wait(&backend, |s| !s.ready);
    backend
        .send(Command::Connect {
            input: InputMode::Simulator,
            device: "/dev/ttyACM0".into(),
        })
        .unwrap();
    let connected = wait(&backend, |s| s.ready);
    assert!(connected.session.as_ref().unwrap().paused);
    backend.send(Command::Resume).unwrap();
    wait(&backend, |s| s.session.as_ref().is_some_and(|s| !s.paused));
    backend.send(Command::Finish).unwrap();
    let finished = wait(&backend, |s| {
        s.last_report
            .as_ref()
            .is_some_and(|r| r["status"] == "finished")
    });
    assert_eq!(finished.last_report.as_ref().unwrap()["session_id"], id);
    assert!(
        finished.history.is_empty(),
        "simulator sessions hidden by default"
    );
    backend.send(Command::History(true)).unwrap();
    wait(&backend, |s| s.history.len() == 1);
    let export = dir.path().join("workout.csv");
    backend
        .send(Command::Export {
            session: id,
            path: export.clone(),
        })
        .unwrap();
    wait(&backend, |s| s.notice.starts_with("CSV saved"));
    let csv = std::fs::read_to_string(export).unwrap();
    assert!(csv.contains("paused"));
    assert!(csv.contains("resumed"));
    assert!(csv.contains("mode_changed"));
    backend.shutdown();
    let store = Store::open(&dir.path().join("waterrower.sqlite")).unwrap();
    assert_eq!(store.history(false).unwrap().len(), 0);
    assert_eq!(store.history(true).unwrap().len(), 1);
    let settings: Settings = store.setting("desktop").unwrap().unwrap();
    assert_eq!(settings.activity, Activity::Focus);
}

#[test]
fn closing_app_preserves_an_interrupted_workout() {
    let dir = tempfile::tempdir().unwrap();
    let mut backend = Backend::spawn(dir.path().into());
    wait(&backend, |s| s.initialized);
    backend
        .send(Command::Connect {
            input: InputMode::Simulator,
            device: "/dev/ttyACM0".into(),
        })
        .unwrap();
    wait(&backend, |s| s.ready);
    backend.send(Command::Start).unwrap();
    wait(&backend, |s| s.session.is_some());
    backend.shutdown();
    let store = Store::open(&dir.path().join("waterrower.sqlite")).unwrap();
    let report = store.report(1).unwrap();
    assert_eq!(report["status"], "interrupted");
    assert_eq!(report["summary"]["incomplete"], true);
    let capture = std::fs::read_to_string(report["capture_path"].as_str().unwrap()).unwrap();
    assert!(
        capture
            .lines()
            .last()
            .unwrap()
            .contains("\"type\":\"abort\"")
    );
}

#[test]
fn schema_one_migrates_without_losing_old_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.sqlite");
    {
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(include_str!("../migrations/001_initial.sql"))
            .unwrap();
        let metadata = serde_json::json!({"version":1,"source":"hardware_unverified","started_unix_ms":1,"device":"/dev/ttyACM0","baud":115200,"profile":"s4-candidate-v1"});
        connection.execute("INSERT INTO sessions (metadata_json,capture_path,source,replay,policy,status,summary_json) VALUES (?1,'old.jsonl','hardware_unverified',0,'v1','running',?2)",rusqlite::params![metadata.to_string(),serde_json::to_string(&waterrower_game::training::Summary::default()).unwrap()]).unwrap();
    }
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.history(false).unwrap().len(), 1);
    assert_eq!(store.report(1).unwrap()["status"], "interrupted");
    store.set_setting("desktop", &Settings::default()).unwrap();
    assert!(store.setting::<Settings>("desktop").unwrap().is_some());
    assert!(
        Path::new(store.report(1).unwrap()["capture_path"].as_str().unwrap())
            .ends_with("old.jsonl")
    );
}
