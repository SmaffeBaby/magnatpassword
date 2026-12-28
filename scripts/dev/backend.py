"""Rebuild the local Axum server on Docker Desktop bind-mount changes."""
import signal
import subprocess
import time
from pathlib import Path


def sources():
    files = [Path("Cargo.toml"), Path("Cargo.lock"), *Path("src").rglob("*")]
    return {path: path.stat().st_mtime_ns for path in files if path.is_file()}


def stop(process):
    if process and process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def shutdown(*_):
    raise SystemExit


def prioritize_running_services():
    # Cargo and its compiler children can be discarded before running dev servers.
    Path("/proc/self/oom_score_adj").write_text("500")


signal.signal(signal.SIGTERM, shutdown)
server = None
previous = None
try:
    while True:
        current = sources()
        if current != previous:
            previous = current
            result = subprocess.run(
                ["cargo", "build", "--locked", "--jobs", "1", "--bin", "magnat-backend"],
                preexec_fn=prioritize_running_services,
            )
            # Keep the working process until the latest sources compile successfully.
            if result.returncode == 0 and sources() == current:
                stop(server)
                server = subprocess.Popen(["./target/debug/magnat-backend"])
                print(f"Started magnat-backend (pid {server.pid})")
        if server and server.poll() is not None:
            raise SystemExit(server.returncode or 1)
        time.sleep(0.75)
finally:
    stop(server)
