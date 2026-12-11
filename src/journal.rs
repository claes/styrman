//! Incremental desktop session saving. One worker owns both this journal and SQLite.
use crate::{
    capture::{self, Metadata, Processor, Record},
    protocol::Observation,
    storage::Store,
};
use anyhow::Result;
use std::{
    fs::{File, OpenOptions},
    io::BufWriter,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub struct JournalError(pub anyhow::Error);
impl std::fmt::Display for JournalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Session saving failed: {:#}", self.0)
    }
}
impl std::error::Error for JournalError {}

pub struct Journal {
    pub id: i64,
    pub path: PathBuf,
    pub processor: Processor,
    writer: BufWriter<File>,
    pending: Vec<Observation>,
    checkpoint_at: u64,
}

impl Journal {
    pub fn create(store: &mut Store, path: &Path, metadata: Metadata) -> Result<Self> {
        let processor = Processor::new(metadata.clone())?;
        let mut writer =
            BufWriter::new(OpenOptions::new().create_new(true).write(true).open(path)?);
        capture::write_record(
            &mut writer,
            &Record::Header {
                metadata: metadata.clone(),
            },
        )?;
        writer.get_ref().sync_data()?;
        let id = store.start(&metadata, path, false)?;
        Ok(Self {
            id,
            path: path.into(),
            processor,
            writer,
            pending: Vec::new(),
            checkpoint_at: 0,
        })
    }

    pub fn record(&mut self, store: &mut Store, record: Record) -> Result<Vec<Observation>> {
        self.record_inner(store, record)
            .map_err(|error| JournalError(error).into())
    }

    fn record_inner(&mut self, store: &mut Store, record: Record) -> Result<Vec<Observation>> {
        capture::write_record(&mut self.writer, &record)?;
        let observations = self.processor.consume(&record)?;
        self.pending.extend(observations.iter().cloned());
        if record.offset_us().saturating_sub(self.checkpoint_at) >= 1_000_000
            || self.pending.len() >= 1024
            || matches!(
                record,
                Record::Connection { .. }
                    | Record::Control { .. }
                    | Record::End { .. }
                    | Record::Abort { .. }
            )
        {
            self.flush(store)?;
            self.checkpoint_at = record.offset_us();
        }
        Ok(observations)
    }

    pub fn flush(&mut self, store: &mut Store) -> Result<()> {
        self.writer.get_ref().sync_data()?;
        let status = if self.processor.interrupted() {
            "interrupted"
        } else if self.processor.ended() {
            "finished"
        } else {
            "running"
        };
        store.checkpoint(self.id, &self.pending, &self.processor.summary(), status)?;
        self.pending.clear();
        Ok(())
    }
}
