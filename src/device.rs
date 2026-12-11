//! Linux termios serial transport. No libudev build dependency is needed.
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
};

pub struct Serial {
    file: File,
}

impl Serial {
    pub fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .with_context(|| format!("opening {} (check device permissions)", path.display()))?;
        let fd = file.as_raw_fd();
        // tcgetattr initializes the structure before any fields are accessed.
        let mut settings: libc::termios = unsafe { std::mem::zeroed() };
        ensure!(
            unsafe { libc::tcgetattr(fd, &mut settings) } == 0,
            "tcgetattr: {}",
            io::Error::last_os_error()
        );
        unsafe {
            libc::cfmakeraw(&mut settings);
            libc::cfsetispeed(&mut settings, libc::B115200);
            libc::cfsetospeed(&mut settings, libc::B115200);
        }
        settings.c_cflag &= !(libc::PARENB | libc::CSTOPB | libc::CSIZE | libc::CRTSCTS);
        settings.c_cflag |= libc::CS8 | libc::CLOCAL | libc::CREAD;
        settings.c_cc[libc::VMIN] = 1;
        settings.c_cc[libc::VTIME] = 0;
        ensure!(
            unsafe { libc::tcsetattr(fd, libc::TCSANOW, &settings) } == 0,
            "tcsetattr: {}",
            io::Error::last_os_error()
        );
        // Do not toggle DTR, flush the monitor, or reset its workout.
        Ok(Self { file })
    }

    pub fn read(&mut self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        let mut poll = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut poll, 1, 25) };
        if ready < 0 {
            return Err(io::Error::last_os_error());
        }
        if ready == 0 {
            return Ok(None);
        }
        // Drain bytes delivered with HUP before reporting end-of-stream.
        if poll.revents & libc::POLLIN != 0 {
            return self.file.read(buffer).map(Some);
        }
        if poll.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "serial device disconnected",
            ));
        }
        Ok(None)
    }

    pub fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file.write(bytes)
    }
}

pub fn list_devices() -> Result<Vec<serde_json::Value>> {
    let mut devices = Vec::new();
    for entry in fs::read_dir("/sys/class/tty")? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("ttyACM") && !name.starts_with("ttyUSB") {
            continue;
        }
        let sys_path = fs::canonicalize(entry.path()).unwrap_or_else(|_| entry.path());
        // Stop at the USB device; higher PCI ancestors may have unrelated
        // attributes also named "serial".
        let usb_path = sys_path
            .ancestors()
            .find(|p| p.join("idVendor").exists() && p.join("idProduct").exists());
        let attribute = |key: &str| -> Option<String> {
            usb_path.and_then(|p| {
                fs::read_to_string(p.join(key))
                    .ok()
                    .map(|s| s.trim().to_owned())
            })
        };
        let path = format!("/dev/{name}");
        let vendor = attribute("idVendor");
        let product_id = attribute("idProduct");
        devices.push(serde_json::json!({"path":path,"device_node_visible":Path::new(&path).exists(),"s4_candidate":vendor.as_deref()==Some("04d8") && product_id.as_deref()==Some("000a"),"vendor_id":vendor,"product_id":product_id,"manufacturer":attribute("manufacturer"),"product":attribute("product"),"serial":attribute("serial")}));
    }
    devices.sort_by_key(|v| v["path"].as_str().unwrap_or_default().to_owned());
    Ok(devices)
}
