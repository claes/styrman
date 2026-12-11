"""Exercise the real termios transport using a pseudo-terminal, without hardware.

Run: python3 tests/serial.py target/debug/waterrower-game
"""
import errno
import json
import os
from pathlib import Path
import pty
import select
import subprocess
import sys
import tempfile
import time


BINARY = str(Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/waterrower-game").resolve())


def monitor_case(*, passive=False, reconnect=False, firmware="IV40210", reject=False):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        master, slave = pty.openpty()
        handles = [master, slave]
        device = root / "monitor"
        device.symlink_to(os.ttyname(slave))
        capture = root / "capture.jsonl"
        database = root / "sessions.sqlite"
        args = [BINARY, "capture", "--device", str(device), "--output", str(capture),
                "--db", str(database), "--seconds", "6" if reconnect else "2"]
        if passive:
            args.append("--passive")
        process = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        commands = []
        pending = b""
        start = time.monotonic()
        replaced = False
        distance = 100
        try:
            while process.poll() is None:
                assert time.monotonic() - start < 15, "capture did not stop"
                if reconnect and not replaced and time.monotonic() - start > 1.1:
                    # A different PTY under the same stable path models re-enumeration.
                    os.close(master)
                    os.close(slave)
                    handles = []
                    master, slave = pty.openpty()
                    handles = [master, slave]
                    device.unlink()
                    device.symlink_to(os.ttyname(slave))
                    pending = b""
                    replaced = True
                if not select.select([master], [], [], 0.02)[0]:
                    continue
                try:
                    chunk = os.read(master, 8192)
                except OSError as error:
                    if error.errno == errno.EIO:
                        continue
                    raise
                pending += chunk
                while b"\n" in pending:
                    line, pending = pending.split(b"\n", 1)
                    command = line.strip(b"\r")
                    commands.append((time.monotonic(), command))
                    assert command != b"RESET", "capture reset the monitor"
                    if command == b"USB":
                        os.write(master, b"_WR_\r\n")
                    elif command == b"IV?":
                        os.write(master, firmware.encode() + b"\r\nSS\r\n")
                    elif command == b"IRD055":
                        distance += 3
                        # Deliberately split one response across two serial reads.
                        os.write(master, b"IDD")
                        time.sleep(0.005)
                        os.write(master, f"055{distance:04X}\r\n".encode())
                    elif command == b"IRS1A9":
                        os.write(master, b"IDS1A918\r\n")
                    elif command == b"IRD088":
                        os.write(master, b"IDD0880064\r\n")
                    elif command == b"IRD14A":
                        os.write(master, b"IDD14A012C\r\n")
                    elif command in (b"IRS1A0", b"IRD148", b"IRD140"):
                        os.write(master, b"ERROR\r\n")
                    elif command != b"EXIT":
                        raise AssertionError(f"unexpected command: {command!r}")
            stdout, stderr = process.communicate(timeout=2)
            assert (process.returncode != 0) == reject, stderr
            report = json.loads(stdout)
            assert report["status"] == ("interrupted" if reject else "finished"), report
            assert report["metadata"]["source"] == "hardware_unverified"
            if reject:
                assert "unrecognized firmware" in stderr
            names = [name for _, name in commands]
            assert b"USB" in names and b"IV?" in names
            if passive or reject:
                assert not any(name.startswith(b"IR") for name in names), names
            else:
                assert all(command.strip() in names for command in [b"IRD055", b"IRS1A9", b"IRD088", b"IRD14A"]), names
            if reconnect:
                assert names.count(b"USB") >= 2, names
                assert report["summary"]["gaps"] >= 1, report
                assert report["summary"]["incomplete"] is True
            # Commands are separated even during handshake and shutdown.
            assert all(right[0] - left[0] >= 0.095 for left, right in zip(commands, commands[1:])), commands
            replay = subprocess.run([BINARY, "replay", str(capture), "--db", str(root / "replay.sqlite")],
                                    capture_output=True, text=True, check=True)
            replay_report = json.loads(replay.stdout)
            assert report["summary"] == replay_report["summary"], (report, replay_report)
            records = [json.loads(line) for line in capture.read_text().splitlines()]
            assert any(row.get("direction") == "tx" for row in records)
            assert any(row.get("direction") == "rx" for row in records)
        finally:
            if process.poll() is None:
                process.kill()
                process.communicate()
            for handle in handles:
                os.close(handle)


monitor_case(reconnect=True)
monitor_case(passive=True, firmware="IV40300")
monitor_case(firmware="IV40300", reject=True)
print("Serial integration checks passed: handshake, polling, reconnect, passive mode, firmware gate, replay agreement.")
