"""Hot reload for VTX Desktop.

Usage: python scripts/hot.py [--watch-only] [--no-launch] [MODEL]
Builds the `hot` profile, runs the app, and rebuilds whenever native/**/*.rs, *.wgsl or
Cargo.toml changes. Each good build replaces the running window in place, keeping its model,
view, panels and position. Close the window or press Ctrl+C to stop.
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NATIVE = ROOT / "native"
TARGET = NATIVE / "target"
RUN = TARGET / "hot-run" / str(os.getpid())
EXE = ".exe" if os.name == "nt" else ""
BUILT = TARGET / "hot" / "examples" / ("vtx" + EXE)
BUILD = [
    "cargo", "build", "--profile", "hot", "--example", "vtx", "-p", "triangulate",
    "--features", "desktop parallel", "--message-format", "short",
]
POLL = 0.3
DEBOUNCE = 0.4
READY_TIMEOUT = 150.0
ERROR_LINES = 20
RUN_FILE = re.compile(r"^(?:vtx-(\d+)(?:\.exe)?|session-(\d+)\.json(?:\..+)?)$")


def say(message):
    print(time.strftime("%H:%M:%S ") + message, flush=True)


def session(n):
    return RUN / "session-{}.json".format(n)


def sources():
    """Modification times of the watched files under native/, skipping build output."""
    found = {}
    folders = [str(NATIVE)]
    while folders:
        try:
            entries = list(os.scandir(folders.pop()))
        except OSError:
            continue
        for entry in entries:
            try:
                if entry.is_dir(follow_symlinks=False):
                    if entry.name != "target" and not entry.name.startswith("."):
                        folders.append(entry.path)
                elif entry.name.endswith((".rs", ".wgsl")) or entry.name == "Cargo.toml":
                    found[entry.path] = entry.stat().st_mtime_ns
            except OSError:
                pass
    return found


def changes(old, new):
    paths = sorted(p for p in set(old) | set(new) if old.get(p) != new.get(p))
    names = [os.path.basename(p) for p in paths[:3]]
    more = " +{}".format(len(paths) - 3) if len(paths) > 3 else ""
    return ", ".join(names) + more + " changed"


def prefix(event):
    """Lead-in for "built …": nothing for the first build, else "ui.rs changed · re"."""
    return event + " · re" if event else ""


def build():
    started = time.monotonic()
    try:
        result = subprocess.run(
            BUILD, cwd=str(NATIVE), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, universal_newlines=True, encoding="utf-8", errors="replace",
        )
    except FileNotFoundError:
        sys.exit("hot: cargo is not on PATH")
    return result.returncode == 0, time.monotonic() - started, result.stdout


def print_errors(output):
    lines = output.splitlines()
    errors = [l for l in lines if l.startswith("error") or ": error" in l]
    for line in (errors or lines[-ERROR_LINES:])[:ERROR_LINES]:
        print("  " + line, flush=True)


def clean(keep, attempts=1):
    """Best-effort removal of copied executables and session files other than run `keep`."""
    for attempt in range(attempts):
        if attempt:
            time.sleep(0.1)
        left = 0
        for entry in list(RUN.glob("*")):
            match = RUN_FILE.match(entry.name)
            if match and int(match.group(1) or match.group(2)) != keep:
                try:
                    entry.unlink()
                except OSError:
                    left += 1
        if not left:
            return


def stream(handle):
    try:
        return handle.fileno()
    except (AttributeError, OSError, ValueError):
        return None


def launch(n, model):
    exe = RUN / "vtx-{}{}".format(n, EXE)
    for stale in RUN.glob("session-{}.json*".format(n)):
        try:
            stale.unlink()
        except OSError:
            pass
    shutil.copy2(str(BUILT), str(exe))
    args = [str(exe), "--hot-in", str(session(n - 1)), "--hot-out", str(session(n))]
    if model:
        args.append(model)
    # Explicit handles, so the app's stderr (VTX_FRAME_TRACE) reaches this console.
    return subprocess.Popen(
        args, stdin=subprocess.DEVNULL, stdout=stream(sys.stdout), stderr=stream(sys.stderr)
    )


def wait_ready(n, process):
    """None once instance n reports ready with its pid, else why it did not."""
    marker = Path(str(session(n)) + ".ready")
    deadline = time.monotonic() + READY_TIMEOUT
    while time.monotonic() < deadline:
        code = process.poll()
        if code is not None:
            return "exited with code {}".format(code)
        try:
            if marker.read_text().strip() == str(process.pid):
                return None
        except OSError:
            pass
        time.sleep(0.05)
    return "was not ready after {:.0f} s".format(READY_TIMEOUT)


def stop(process):
    if process is not None and process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


class Launcher:
    def __init__(self, model, watch_only=False, no_launch=False):
        self.model = model
        self.watch_only = watch_only
        self.no_launch = no_launch
        self.current = None  # (n, process)
        self.starting = None

    def run(self):
        RUN.mkdir(parents=True, exist_ok=True)
        clean(keep=None)
        snapshot = sources()
        event = None
        say("watching native sources; session directory: {}".format(RUN))
        if self.watch_only:
            say("waiting for a source change before the first build")
            snapshot, event = self.wait_for_change(snapshot)
        while True:
            ok, took, output = build()
            self.check_running()
            if ok:
                if self.no_launch:
                    say(prefix(event) + "built in {:.1f} s; launch disabled".format(took))
                else:
                    self.swap(event, took)
            else:
                keeping = "keeping the running app" if self.current else "waiting for a change"
                say(prefix(event) + "build failed in {:.1f} s; {}".format(took, keeping))
                print_errors(output)
            snapshot, event = self.wait_for_change(snapshot)

    def swap(self, event, took):
        n = self.current[0] + 1 if self.current else 1
        started = time.monotonic()
        try:
            self.starting = launch(n, None if self.current else self.model)
        except OSError as error:
            say(prefix(event) + "built in {:.1f} s · could not start it: {}".format(took, error))
            return
        problem = wait_ready(n, self.starting)
        if problem:
            stop(self.starting)
            self.starting = None
            keeping = "keeping the running app" if self.current else "waiting for a change"
            say(prefix(event) + "built in {:.1f} s · new instance {}; {}".format(took, problem, keeping))
            clean(keep=self.current[0] if self.current else None)
            return
        old = self.current
        self.current, self.starting = (n, self.starting), None
        if old:
            stop(old[1])
        say(prefix(event) + "built in {:.1f} s · {} in {:.1f} s (pid {})".format(
            took, "swapped" if old else "started", time.monotonic() - started, self.current[1].pid))
        clean(keep=n)

    def wait_for_change(self, snapshot):
        while True:
            time.sleep(POLL)
            self.check_running()
            current = sources()
            if current == snapshot:
                continue
            # Debounce: wait until the files stop changing.
            settled = current
            quiet_since = time.monotonic()
            while time.monotonic() - quiet_since < DEBOUNCE:
                time.sleep(0.1)
                self.check_running()
                latest = sources()
                if latest != settled:
                    settled, quiet_since = latest, time.monotonic()
            return settled, changes(snapshot, settled)

    def check_running(self):
        if self.current and self.current[1].poll() is not None:
            code = self.current[1].returncode
            say("app closed{}; exiting".format("" if code == 0 else " (exit code {})".format(code)))
            self.current = None
            clean(keep=None, attempts=10)
            sys.exit(0 if code == 0 else 1)

    def shutdown(self):
        stop(self.starting)
        if self.current:
            stop(self.current[1])
        clean(keep=None, attempts=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("model", nargs="?", help="model to open in a new hot-enabled window")
    parser.add_argument("--watch-only", action="store_true",
                        help="wait for the first source change instead of building immediately")
    parser.add_argument("--no-launch", action="store_true",
                        help="rebuild only, without opening or replacing any desktop window")
    args = parser.parse_args()
    model = os.path.abspath(args.model) if args.model else None
    if not sys.stdout.isatty() and hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")  # pipes and logs: keep "·" readable
    launcher = Launcher(model, watch_only=args.watch_only, no_launch=args.no_launch)
    try:
        launcher.run()
    except KeyboardInterrupt:
        say("stopped")
    finally:
        launcher.shutdown()


if __name__ == "__main__":
    main()
