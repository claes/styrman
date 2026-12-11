use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, BufWriter},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use waterrower_game::{
    capture::{self, Direction, FORMAT_VERSION, Metadata, Processor, Record, Source},
    device::{self, Serial},
    link::ReadQueue,
    protocol::Event,
    storage::Store,
};

#[derive(Parser)]
#[command(
    version=concat!(env!("CARGO_PKG_VERSION")," (build ",env!("WATERROWER_BUILD_ID"),")"),
    about = "WaterRower desktop companion, non-destructive S4 capture, and deterministic replay"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Open the native Wayland workout application (also the default command).
    Gui {
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// List USB serial candidates; never opens or changes them.
    Devices,
    /// Capture an S4 session at 115200 baud, 8N1, without resetting its workout.
    Capture {
        #[arg(long)]
        device: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long, default_value = "waterrower.sqlite")]
        db: PathBuf,
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=86400))]
        seconds: u64,
        /// Only handshake and listen; do not read candidate metric registers.
        #[arg(long)]
        passive: bool,
    },
    /// Import a raw JSONL capture through the same decoder and training engine.
    Replay {
        input: PathBuf,
        #[arg(long, default_value = "waterrower.sqlite")]
        db: PathBuf,
    },
    /// Print persisted metadata, provenance, completeness, and training summary.
    Summary {
        session: i64,
        #[arg(long, default_value = "waterrower.sqlite")]
        db: PathBuf,
    },
    /// Export observations, units, gaps, resets, and provenance to a new CSV file.
    Export {
        session: i64,
        #[arg(long, default_value = "waterrower.sqlite")]
        db: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Generate synthetic protocol traffic for development without an S4.
    Simulate {
        #[arg(long)]
        output: PathBuf,
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=86400))]
        seconds: u64,
    },
}

fn new_file(path: &Path) -> Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| {
            format!(
                "creating {} (existing files are never overwritten)",
                path.display()
            )
        })
}

fn metadata(source: Source, device: String) -> Result<Metadata> {
    Ok(Metadata {
        version: FORMAT_VERSION,
        source,
        started_unix_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_millis()
            .try_into()?,
        device,
        baud: 115200,
        profile: waterrower_game::protocol::PROFILE.into(),
        firmware: None,
        purpose: Default::default(),
        build_id: Some(waterrower_game::BUILD_ID.into()),
        calculation_policy: Some(waterrower_game::training::POLICY.into()),
    })
}

fn print_report(store: &Store, session: i64) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(&store.report(session)?)?);
    Ok(())
}

fn replay(input: &Path, db: &Path) -> Result<()> {
    let mut reader = BufReader::new(File::open(input)?);
    let Some(Record::Header { metadata }) = capture::read_record(&mut reader)? else {
        bail!("capture must start with a header");
    };
    let mut processor = Processor::new(metadata.clone())?;
    let mut store = Store::open(db)?;
    let session = store.start(&metadata, input, true)?;
    let mut pending = Vec::new();
    let mut checkpoint_at = 0;
    let import = (|| -> Result<()> {
        while let Some(record) = capture::read_record(&mut reader)? {
            pending.extend(processor.consume(&record)?);
            // End is not marked finished until EOF confirms no trailing records.
            // Batch dense pulse traffic instead of issuing an fsync per packet.
            if record.offset_us().saturating_sub(checkpoint_at) >= 1_000_000
                || pending.len() >= 1024
                || matches!(
                    record,
                    Record::Connection { .. }
                        | Record::End { .. }
                        | Record::Abort { .. }
                        | Record::Control { .. }
                )
            {
                store.checkpoint(session, &pending, &processor.summary(), "running")?;
                pending.clear();
                checkpoint_at = record.offset_us();
            }
            if processor.ended() {
                ensure!(reader.fill_buf()?.is_empty(), "data after capture end");
            }
        }
        Ok(())
    })();
    let status = if import.is_ok() && processor.ended() && !processor.interrupted() {
        "finished"
    } else {
        "interrupted"
    };
    pending.extend(processor.interrupt());
    store.checkpoint(session, &pending, &processor.summary(), status)?;
    print_report(&store, session)?;
    import
}

struct Recorder {
    writer: BufWriter<File>,
    store: Store,
    session: i64,
    processor: Processor,
}

impl Recorder {
    fn new(output: &Path, db: &Path, metadata: Metadata) -> Result<Self> {
        let processor = Processor::new(metadata.clone())?;
        let mut store = Store::open(db)?;
        let mut writer = BufWriter::new(new_file(output)?);
        capture::write_record(
            &mut writer,
            &Record::Header {
                metadata: metadata.clone(),
            },
        )?;
        writer.get_ref().sync_data()?;
        let session = store.start(&metadata, output, false)?;
        eprintln!("Recording session {session} to {}", output.display());
        Ok(Self {
            writer,
            store,
            session,
            processor,
        })
    }

    fn record(&mut self, record: Record) -> Result<Vec<Event>> {
        capture::write_record(&mut self.writer, &record)?;
        let observations = self.processor.consume(&record)?;
        let status = if self.processor.ended() {
            "finished"
        } else {
            "running"
        };
        self.store.checkpoint(
            self.session,
            &observations,
            &self.processor.summary(),
            status,
        )?;
        Ok(observations.into_iter().map(|o| o.event).collect())
    }

    fn sync(&self) -> Result<()> {
        self.writer.get_ref().sync_data().map_err(Into::into)
    }

    fn interrupt(&mut self) -> Result<()> {
        let tail = self.processor.interrupt();
        self.store.checkpoint(
            self.session,
            &tail,
            &self.processor.summary(),
            "interrupted",
        )?;
        self.sync()
    }
}

static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

fn offset(start: Instant) -> u64 {
    start.elapsed().as_micros().try_into().unwrap_or(u64::MAX)
}

fn send(
    serial: &mut Serial,
    recorder: &mut Recorder,
    start: Instant,
    command: &[u8],
) -> Result<Option<String>> {
    let mut written = 0;
    let deadline = Instant::now() + Duration::from_secs(1);
    while written < command.len() {
        match serial.write(&command[written..]) {
            Ok(0) => return Ok(Some("serial write returned zero".into())),
            Ok(count) => {
                recorder.record(Record::Io {
                    offset_us: offset(start),
                    direction: Direction::Tx,
                    bytes: command[written..written + count].to_vec(),
                })?;
                written += count;
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Ok(Some(error.to_string())),
        }
    }
    Ok(None)
}

fn capture_device(
    path: &Path,
    output: &Path,
    db: &Path,
    seconds: u64,
    passive: bool,
) -> Result<()> {
    // Fail immediately for an unavailable path rather than silently recording an empty workout.
    let initial = Serial::open(path)?;
    let mut recorder = Recorder::new(
        output,
        db,
        metadata(
            Source::HardwareUnverified,
            path.to_string_lossy().into_owned(),
        )?,
    )?;
    unsafe {
        libc::signal(libc::SIGINT, stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t);
    }
    let start = Instant::now();
    let run = (|| -> Result<()> {
        let mut serial = Some(initial);
        let mut retry_at = Instant::now();
        let mut next_command = Instant::now();
        let mut connected_at = Instant::now();
        let mut queue: VecDeque<Vec<u8>> = VecDeque::from([b"USB\r\n".to_vec()]);
        let mut model_requested = false;
        let mut identified = false;
        let mut reads = ReadQueue::new(Instant::now());
        let mut last_sync = Instant::now();
        recorder.record(Record::Connection {
            offset_us: offset(start),
            connected: true,
            reason: "serial opened".into(),
        })?;
        while start.elapsed() < Duration::from_secs(seconds) && !STOP.load(Ordering::Relaxed) {
            if serial.is_none() {
                if Instant::now() >= retry_at {
                    match Serial::open(path) {
                        Ok(port) => {
                            serial = Some(port);
                            recorder.record(Record::Connection {
                                offset_us: offset(start),
                                connected: true,
                                reason: "serial reopened".into(),
                            })?;
                            queue = VecDeque::from([b"USB\r\n".to_vec()]);
                            model_requested = false;
                            identified = false;
                            reads = ReadQueue::new(Instant::now());
                            connected_at = Instant::now();
                            next_command = Instant::now();
                            eprintln!("Serial reopened; identifying monitor");
                        }
                        Err(error) => {
                            eprintln!("Waiting for reconnect: {error:#}");
                            retry_at = Instant::now() + Duration::from_secs(1);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            let mut lost = None;
            if let Some(port) = serial.as_mut() {
                if Instant::now() >= next_command
                    && let Some(command) = queue.pop_front()
                {
                    // Persistence errors propagate; only transport errors trigger reconnect.
                    lost = send(port, &mut recorder, start, &command)?;
                    if lost.is_none() && command.starts_with(b"IR") {
                        reads.sent(Instant::now());
                    }
                    next_command = Instant::now() + Duration::from_millis(100);
                }
                let mut bytes = [0; 4096];
                if lost.is_none() {
                    match port.read(&mut bytes) {
                        Ok(Some(0)) => lost = Some("end of serial stream".into()),
                        Ok(Some(count)) => {
                            let events = recorder.record(Record::Io {
                                offset_us: offset(start),
                                direction: Direction::Rx,
                                bytes: bytes[..count].to_vec(),
                            })?;
                            for event in events {
                                if let Some((metric, raw, availability)) = reads.reply(&event) {
                                    recorder.record(Record::ReadResult {
                                        offset_us: offset(start),
                                        metric,
                                        raw,
                                        availability,
                                    })?;
                                }
                                match event {
                                    Event::Identity if !model_requested => {
                                        queue.push_back(b"IV?\r\n".to_vec());
                                        model_requested = true;
                                    }
                                    Event::Model { model, firmware } => {
                                        eprintln!(
                                            "Monitor S{model}, firmware {firmware}; register meanings remain unverified"
                                        );
                                        ensure!(
                                            model == 4,
                                            "only the S4 monitor profile is implemented"
                                        );
                                        ensure!(
                                            passive || firmware == "02.10",
                                            "unrecognized firmware: use --passive to capture without register polling"
                                        );
                                        identified = true;
                                    }
                                    Event::DeviceError => {
                                        eprintln!("Monitor returned ERROR; retained in capture")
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
                if let Some(metric) = reads.expire(Instant::now()) {
                    recorder.record(Record::ReadResult {
                        offset_us: offset(start),
                        metric: metric.id.into(),
                        raw: String::new(),
                        availability: waterrower_game::metrics::Availability::Timeout,
                    })?;
                }
                if identified
                    && !passive
                    && queue.is_empty()
                    && let Some(metric) = reads.next(Instant::now(), false)
                {
                    queue.push_back(metric.command());
                }
                if !identified && connected_at.elapsed() > Duration::from_secs(5) {
                    lost = Some("identification timed out after 5 seconds".into());
                }
            }
            if let Some(reason) = lost {
                eprintln!("Disconnected: {reason}");
                recorder.record(Record::Connection {
                    offset_us: offset(start),
                    connected: false,
                    reason,
                })?;
                recorder.sync()?;
                serial = None;
                queue.clear();
                retry_at = Instant::now() + Duration::from_secs(1);
            }
            if last_sync.elapsed() >= Duration::from_secs(1) {
                recorder.record(Record::Tick {
                    offset_us: offset(start),
                })?;
                recorder.sync()?;
                last_sync = Instant::now();
            }
        }
        if let Some(port) = serial.as_mut() {
            // Respect the same command spacing on graceful shutdown.
            let delay = next_command.saturating_duration_since(Instant::now());
            std::thread::sleep(delay);
            if let Some(error) = send(port, &mut recorder, start, b"EXIT\r\n")? {
                eprintln!("EXIT failed: {error}");
            }
        }
        recorder.record(Record::End {
            offset_us: offset(start),
            reason: if STOP.load(Ordering::Relaxed) {
                "signal"
            } else {
                "duration reached"
            }
            .into(),
        })?;
        recorder.sync()?;
        Ok(())
    })();
    if run.is_err() {
        recorder.interrupt()?;
    }
    eprintln!(
        "Observed metric responses: {:?}",
        recorder.processor.observed_metrics
    );
    print_report(&recorder.store, recorder.session)?;
    run
}

fn simulate(output: &Path, seconds: u64) -> Result<()> {
    let mut writer = BufWriter::new(new_file(output)?);
    capture::write_record(
        &mut writer,
        &Record::Header {
            metadata: metadata(Source::Synthetic, "synthetic S4 2.10".into())?,
        },
    )?;
    capture::write_record(
        &mut writer,
        &Record::Connection {
            offset_us: 0,
            connected: true,
            reason: "synthetic".into(),
        },
    )?;
    for second in 0..=seconds {
        let mut bytes = if second == 0 {
            b"_WR_\r\nIV40210\r\n".to_vec()
        } else {
            Vec::new()
        };
        if second % 3 == 0 {
            bytes.extend_from_slice(b"SS\r\n");
        }
        if second % 3 == 1 {
            bytes.extend_from_slice(b"SE\r\n");
        }
        // Counter is deliberately nonzero at connection to exercise baselining.
        bytes.extend_from_slice(
            format!(
                "IDD055{:04X}\r\nIDS1A914\r\nIDD0880064\r\nIDD14A012C\r\n",
                (100 + 3 * second) % 65536
            )
            .as_bytes(),
        );
        capture::write_record(
            &mut writer,
            &Record::Io {
                offset_us: second * 1_000_000,
                direction: Direction::Rx,
                bytes,
            },
        )?;
    }
    capture::write_record(
        &mut writer,
        &Record::End {
            offset_us: seconds * 1_000_000,
            reason: "synthetic complete".into(),
        },
    )?;
    writer.get_ref().sync_data()?;
    Ok(())
}

fn main() -> Result<()> {
    match Cli::parse()
        .command
        .unwrap_or(Command::Gui { data_dir: None })
    {
        Command::Gui { data_dir } => waterrower_game::desktop::run(
            data_dir.unwrap_or_else(waterrower_game::runtime::default_data_dir),
        )?,
        Command::Devices => println!(
            "{}",
            serde_json::to_string_pretty(&device::list_devices()?)?
        ),
        Command::Capture {
            device,
            output,
            db,
            seconds,
            passive,
        } => capture_device(&device, &output, &db, seconds, passive)?,
        Command::Replay { input, db } => replay(&input, &db)?,
        Command::Summary { session, db } => print_report(&Store::open(&db)?, session)?,
        Command::Export {
            session,
            db,
            output,
        } => Store::open(&db)?.export(session, new_file(&output)?)?,
        Command::Simulate { output, seconds } => simulate(&output, seconds)?,
    }
    Ok(())
}
