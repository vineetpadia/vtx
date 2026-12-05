# Desktop development hot reload

From the repository root on Windows:

```console
python -u scripts/hot.py "D:\MK3_cutting_assembly_light.step"
```

This builds the Cargo `hot` profile and opens a **new development window**. Keep
this command running. Changes to Rust, WGSL, and Cargo.toml files under `native`
are debounced and rebuilt automatically. A successful build starts a replacement
window using the previous instance's session, waits for its ready marker, and
only then terminates the previous development instance. Failed builds or failed
replacement startup keep that instance alive. This is process replacement, not
in-process code patching. Large models must load again on each replacement.

The session captures the model, camera/review view, hidden parts, section settings,
several panel toggles, and window geometry. It is not a general autosave of every
UI state. Save important work normally. There can be a small gap between the
session snapshot read by a replacement and its activation, so avoid editing the
old window while the replacement loads.

## Existing installed windows

An already-running installed VTX without `--hot-in` / `--hot-out` does not expose
the hot session protocol. The watcher cannot attach to it or retrieve unsaved
state retroactively. It leaves that window alone. Use the new development window
for edits that should reload automatically. Do not close the original window
until its important work has been saved or transferred.

Each watcher has its own `native/target/hot-run/<watcher-pid>` directory. Cleanup
only removes that watcher's copied executables and session files, not another
watcher's state. Closing its window exits its watcher. Ctrl+C stops its managed
window, but never an unrelated installed VTX process.

## Noninteractive staging

```console
python -u scripts/hot.py --watch-only --no-launch
```

This waits for a source change, then rebuilds on changes without opening or
replacing any desktop window. It **does not enable reload in an existing app**.
Omit `--no-launch` for an active development window. Omit `--watch-only` to build
immediately. Console output is flushed, so redirecting to a log works without a
terminal. The watcher does not require stdin.

Coordinate with any other Cargo build before starting a watcher. Cargo serializes
its target directory lock, but concurrent invocations can otherwise queue stale
work and produce confusing build logs. A second active watcher also rebuilds on
the same changes, so normally run only one.

## Validation and limits

The watcher CLI and noninteractive event loop have been exercised with mocked
builds and processes, including a failed readiness check preserving the old
instance and build-only mode never launching a process. Real build/readiness and
large-model session restoration must also be checked on the active development
window before claiming end-to-end activation. The ready timeout is 30 seconds,
and the desktop model reveal timeout is 20 seconds. A slow or failed model load
can therefore reveal a replacement before the intended model has fully loaded.
