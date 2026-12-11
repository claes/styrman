use crate::{
    capture::Metadata,
    protocol::{Event, Observation},
    training::{POLICY, Summary},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    os::fd::AsRawFd,
    path::Path,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub started_unix_ms: u64,
    pub source: String,
    pub replay: bool,
    pub status: String,
    pub summary: Summary,
    pub purpose: crate::capture::SessionPurpose,
}

pub struct Store {
    connection: Connection,
    _lock: File,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let mut lock_path = path.as_os_str().to_os_string();
        lock_path.push(".lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_path)?;
        // A single CLI owns recovery; another live logger must never be marked interrupted.
        let status = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        ensure!(status == 0, "database is in use by another process");
        let connection = Connection::open(path)?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;",
        )?;
        let version: u32 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
        ensure!(
            version <= 3,
            "database schema is newer than this application"
        );
        if version == 0 {
            connection.execute_batch(include_str!("../migrations/001_initial.sql"))?;
        }
        if version < 2 {
            connection.execute_batch(include_str!("../migrations/002_settings.sql"))?;
        }
        if version < 3 {
            connection.execute_batch(include_str!("../migrations/003_diagnostics.sql"))?;
        }
        connection.execute(
            "UPDATE sessions SET status='interrupted' WHERE status='running'",
            [],
        )?;
        Ok(Self {
            connection,
            _lock: lock,
        })
    }

    pub fn start(&mut self, metadata: &Metadata, capture: &Path, replay: bool) -> Result<i64> {
        self.connection.execute(
            "INSERT INTO sessions (metadata_json,capture_path,source,replay,policy,status,summary_json,purpose) VALUES (?1,?2,?3,?4,?5,'running',?6,?7)",
            params![serde_json::to_string(metadata)?, capture.to_string_lossy(), metadata.source.label(), replay, POLICY, serde_json::to_string(&Summary::default())?,metadata.purpose.label()],
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    pub fn setting<T: serde::de::DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        use rusqlite::OptionalExtension;
        let value: Option<String> = self
            .connection
            .query_row("SELECT value_json FROM settings WHERE key=?1", [key], |r| {
                r.get(0)
            })
            .optional()?;
        value
            .map(|s| serde_json::from_str(&s).map_err(Into::into))
            .transpose()
    }

    pub fn set_setting(&mut self, key: &str, value: &impl Serialize) -> Result<()> {
        self.connection.execute("INSERT INTO settings (key,value_json) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json", params![key,serde_json::to_string(value)?])?;
        Ok(())
    }

    pub fn history(&self, include_development: bool) -> Result<Vec<HistoryEntry>> {
        let mut query = self.connection.prepare("SELECT id FROM sessions WHERE ?1 OR (source != 'synthetic' AND replay=0 AND purpose='training') ORDER BY id DESC LIMIT 200")?;
        let ids = query
            .query_map([include_development], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids.into_iter()
            .map(|id| {
                let report = self.report(id)?;
                let metadata: Metadata = serde_json::from_value(report["metadata"].clone())?;
                Ok(HistoryEntry {
                    id,
                    started_unix_ms: metadata.started_unix_ms,
                    source: metadata.source.label().into(),
                    replay: report["replay"].as_bool().unwrap_or(false),
                    status: report["status"].as_str().unwrap_or("unknown").into(),
                    summary: serde_json::from_value(report["summary"].clone())?,
                    purpose: metadata.purpose,
                })
            })
            .collect()
    }

    pub fn latest_diagnostic(&self) -> Result<Option<serde_json::Value>> {
        use rusqlite::OptionalExtension;
        let id = self
            .connection
            .query_row(
                "SELECT id FROM sessions WHERE purpose='diagnostic' AND replay=0 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        id.map(|id| self.report(id)).transpose()
    }

    pub fn checkpoint(
        &mut self,
        session: i64,
        events: &[Observation],
        summary: &Summary,
        status: &str,
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        for observation in events {
            let sequence = i64::try_from(observation.sequence)
                .context("sequence exceeds SQLite integer range")?;
            let offset_us = i64::try_from(observation.offset_us)
                .context("timestamp exceeds SQLite integer range")?;
            transaction.execute("INSERT INTO observations (session_id,sequence,offset_us,event_json) VALUES (?1,?2,?3,?4)",
                params![session, sequence, offset_us, serde_json::to_string(observation)?])?;
        }
        transaction.execute(
            "UPDATE sessions SET summary_json=?1,status=?2 WHERE id=?3",
            params![serde_json::to_string(summary)?, status, session],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn report(&self, session: i64) -> Result<serde_json::Value> {
        let (metadata, capture, replay, policy, status, summary): (String, String, bool, String, String, String) = self.connection.query_row(
            "SELECT metadata_json,capture_path,replay,policy,status,summary_json FROM sessions WHERE id=?1", [session],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)),
        ).context("session not found")?;
        let mut summary: Summary = serde_json::from_str(&summary)?;
        // Captures started by the initial CLI may predate sample-count summaries.
        // Recover coverage from committed observations rather than assuming zeros.
        if summary.measurement_samples.is_empty() {
            let mut query = self.connection.prepare("SELECT json_extract(event_json,'$.event.metric'),COUNT(*) FROM observations WHERE session_id=?1 AND json_extract(event_json,'$.event.kind')='measurement' GROUP BY json_extract(event_json,'$.event.metric')")?;
            for row in query.query_map([session], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })? {
                let (metric, count) = row?;
                summary
                    .measurement_samples
                    .insert(metric, count.try_into()?);
            }
        }
        if summary
            .measurement_samples
            .get("distance")
            .copied()
            .unwrap_or(0)
            < 2
        {
            summary.incomplete = true;
        }
        if status != "finished" {
            summary.incomplete = true;
        }
        Ok(
            serde_json::json!({"session_id":session,"metadata":serde_json::from_str::<serde_json::Value>(&metadata)?,"capture_path":capture,"replay":replay,"policy":policy,"status":status,"summary":summary}),
        )
    }

    pub fn export(&self, session: i64, writer: impl Write) -> Result<()> {
        let report = self.report(session)?;
        let metadata: Metadata = serde_json::from_value(report["metadata"].clone())?;
        let mut csv = csv::Writer::from_writer(writer);
        csv.write_record([
            "session_id",
            "started_unix_ms",
            "replay",
            "session_status",
            "sequence",
            "offset_us",
            "source",
            "interpretation",
            "event",
            "metric",
            "value",
            "unit",
            "details_json",
            "session_purpose",
        ])?;
        let mut query = self
            .connection
            .prepare("SELECT event_json FROM observations WHERE session_id=?1 ORDER BY sequence")?;
        for row in query.query_map([session], |r| r.get::<_, String>(0))? {
            let observation: Observation = serde_json::from_str(&row?)?;
            let value = serde_json::to_value(&observation.event)?;
            let (metric, number, unit) = match &observation.event {
                Event::Measurement {
                    metric,
                    value,
                    unit,
                    ..
                } => (metric.clone(), value.to_string(), unit.clone()),
                _ => (String::new(), String::new(), String::new()),
            };
            csv.write_record([
                session.to_string(),
                metadata.started_unix_ms.to_string(),
                report["replay"].to_string(),
                report["status"].as_str().unwrap_or("unknown").into(),
                observation.sequence.to_string(),
                observation.offset_us.to_string(),
                observation.source,
                observation.interpretation,
                value["kind"].as_str().unwrap_or("unknown").into(),
                metric,
                number,
                unit,
                serde_json::to_string(&observation.event)?,
                metadata.purpose.label().into(),
            ])?;
        }
        csv.flush()?;
        Ok(())
    }
}
