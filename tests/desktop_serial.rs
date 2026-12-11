use std::{
    ffi::CStr,
    fs::File,
    io::{Read, Write},
    os::fd::FromRawFd,
    time::{Duration, Instant},
};
use waterrower_game::{
    capture::Direction,
    link::{Input, LinkStatus, S4Link},
};

fn pty() -> (File, File, String) {
    let mut master = 0;
    let mut slave = 0;
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        0
    );
    let mut name = [0_i8; 256];
    assert_eq!(
        unsafe { libc::ttyname_r(slave, name.as_mut_ptr(), name.len()) },
        0
    );
    let path = unsafe { CStr::from_ptr(name.as_ptr()) }
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        unsafe { libc::fcntl(master, libc::F_SETFL, libc::O_NONBLOCK) },
        0
    );
    unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave), path) }
}

fn serve(master: &mut File, pending: &mut Vec<u8>, commands: &mut Vec<String>, firmware: &str) {
    let mut bytes = [0; 512];
    match master.read(&mut bytes) {
        Ok(count) => pending.extend_from_slice(&bytes[..count]),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        Err(e) => panic!("monitor emulator read: {e}"),
    }
    while let Some(end) = pending.iter().position(|&b| b == b'\n') {
        let line: Vec<_> = pending.drain(..=end).collect();
        let command = std::str::from_utf8(&line).unwrap().trim().to_owned();
        assert_ne!(command, "RESET");
        let response = match command.as_str() {
            "USB" => "_WR_\r\n".to_owned(),
            "IV?" => format!("{firmware}\r\n"),
            "IRD055" => "IDD0550075\r\n".into(),
            "IRS1A9" => "IDS1A918\r\n".into(),
            "IRD088" => "IDD0880064\r\n".into(),
            "IRD14A" => "IDD14A012C\r\n".into(),
            "IRS1A0" | "IRD148" | "IRD140" => "ERROR\r\n".into(),
            "EXIT" => String::new(),
            _ => panic!("unexpected serial command: {command}"),
        };
        commands.push(command);
        master.write_all(response.as_bytes()).unwrap();
    }
}

#[test]
fn desktop_transport_identifies_polls_and_reports_physical_disconnect() {
    let (mut master, slave, path) = pty();
    let mut link = S4Link::new(path.into());
    let mut pending = Vec::new();
    let mut commands = Vec::new();
    let mut received = Vec::new();
    let start = Instant::now();
    while !commands.iter().any(|c| c == "IRD14A") {
        assert!(start.elapsed() < Duration::from_secs(5));
        for packet in link.poll() {
            if let Input::Bytes {
                direction: Direction::Rx,
                bytes,
            } = packet.input
            {
                received.extend(bytes);
            }
        }
        serve(&mut master, &mut pending, &mut commands, "IV40210");
    }
    assert_eq!(link.status, LinkStatus::Ready("02.10".into()));
    assert!(String::from_utf8(received).unwrap().contains("IDS1A918"));
    drop(master);
    drop(slave);
    let packets = link.poll();
    assert!(matches!(link.status, LinkStatus::Disconnected(_)));
    assert!(packets.iter().any(|p| matches!(
        p.input,
        Input::Connection {
            connected: false,
            ..
        }
    )));
}

#[test]
fn desktop_transport_does_not_poll_unrecognized_firmware() {
    let (mut master, _slave, path) = pty();
    let mut link = S4Link::new(path.into());
    let mut pending = Vec::new();
    let mut commands = Vec::new();
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < Duration::from_secs(5));
        link.poll();
        serve(&mut master, &mut pending, &mut commands, "IV40300");
        if matches!(link.status, LinkStatus::Disconnected(_)) {
            break;
        }
    }
    assert_eq!(commands, vec!["USB", "IV?"]);
    assert!(
        matches!(link.status,LinkStatus::Disconnected(ref reason) if reason.contains("not supported"))
    );
}

#[test]
fn optional_failures_preserve_core_polling_and_retire_rejected_reads() {
    let (mut master, _slave, path) = pty();
    let mut link = S4Link::new(path.into());
    link.diagnostics = true;
    let mut pending = Vec::new();
    let mut times = std::collections::BTreeMap::<String, Vec<Instant>>::new();
    let mut results = Vec::new();
    let start = Instant::now();
    let mut previous = None;
    while start.elapsed() < Duration::from_secs(6) {
        for packet in link.poll() {
            if let Input::ReadResult {
                metric,
                availability,
                ..
            } = packet.input
            {
                results.push((metric, availability));
            }
        }
        let mut bytes = [0; 512];
        match master.read(&mut bytes) {
            Ok(n) => pending.extend_from_slice(&bytes[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => panic!("{e}"),
        }
        while let Some(end) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<_> = pending.drain(..=end).collect();
            let command = std::str::from_utf8(&line).unwrap().trim();
            let now = Instant::now();
            if let Some(previous) = previous {
                assert!(now.duration_since(previous) >= Duration::from_millis(95));
            }
            previous = Some(now);
            let response = match command {
                "USB" => "_WR_\r\n".to_owned(),
                "IV?" => "IV40210\r\n".into(),
                command if command.starts_with("IR") => {
                    let m = waterrower_game::metrics::by_address(&command[3..]).unwrap();
                    times.entry(m.id.into()).or_default().push(now);
                    if m.core {
                        format!(
                            "ID{}{}{}\r\n",
                            m.width,
                            m.address,
                            if m.width == 'S' { "18" } else { "012C" }
                        )
                    } else if m.id == "calories" {
                        String::new()
                    }
                    // timeout
                    else {
                        "ERROR\r\n".into()
                    }
                }
                other => panic!("unexpected {other}"),
            };
            master.write_all(response.as_bytes()).unwrap();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    for m in waterrower_game::metrics::REGISTRY.iter().filter(|m| m.core) {
        let ts = &times[m.id];
        assert!(ts.len() >= 4, "{}: {}", m.id, ts.len());
        for pair in ts.windows(2) {
            assert!(
                pair[1].duration_since(pair[0]) < Duration::from_millis(1500),
                "{} core delayed",
                m.id
            );
        }
    }
    use waterrower_game::metrics::Availability;
    assert!(
        results
            .iter()
            .any(|(id, a)| id == "calories" && *a == Availability::Timeout)
    );
    assert!(results.iter().any(|(_, a)| *a == Availability::Unsupported));
    for (id, ts) in &times {
        if !waterrower_game::metrics::by_id(id).unwrap().core {
            assert_eq!(ts.len(), 1, "repeated rejected optional {id}");
        }
    }
    link.close();
}
