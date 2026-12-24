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

The session captures the active tab and other open documents in order, including their
camera views, sections, display styles, hidden and transparent parts, pinned dimensions,
saved views, unsaved notes and drafts. Window geometry and several panel toggles also
transfer. Comparison mode and undo stacks do not. If a parked document cannot be
restored, the new process withholds readiness so the old one stays available. It is not a general autosave of every UI state. Save important work
normally. There can be a small gap between the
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

The watcher CLI and noninteractive event loop were exercised with mocked builds
and processes, including failed-readiness rollback. Real build/readiness and automatic
replacement were also exercised on `MK3_cutting_assembly_light.step`. A recorded
incremental rebuild took 8.1 seconds and its replacement was ready in 21.9 seconds.
The configured readiness timeout is 150 seconds and the model reveal grace is
120 seconds. Readiness requires loaded geometry and completion of incoming-session
restoration. These timeout changes take effect when starting a new watcher.

The desktop regression suite covers fine section positioning, face-normal restoration,
unit conversion and unsaved annotation draft serialization. GPU section-face checks
passed on `sample.step` and the MK3 light assembly. The existing STEP triangulator
still emits caught assertion diagnostics for some MK3 faces. This change does not
claim to fix STEP import fidelity or eliminate those diagnostics.

## Section interaction

Open Section, then use the wider slider for coarse placement. Hold **Shift while
dragging the slider** for 10x finer relative motion without jumping to the cursor.
The Position field accepts typed coordinates and fine Shift-dragging in model-derived
mm/in or explicitly labelled unknown units. The minus/plus buttons move 0.01 display
unit, or 0.001 with Shift held.
Choose **Pick face to place cut**, then click a visible mesh face. The full model
is temporarily shown for picking. The plane follows the clicked triangle normal,
including tilted faces and exploded component placement. On curved faces this is
a mesh-derived local plane, not an exact analytic tangent. Slide or edit Position
to move the plane parallel to that face, Flip to reverse the retained side, and
Look at cut to align the view. X/Y/Z return to world-axis cuts.
