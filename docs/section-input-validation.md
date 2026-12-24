# Section input regression validation

## Fixed failures

- The asynchronous cleanup path used `needs_features()` to decide whether a GPU pick was still wanted. A section face does not need the edge-feature index, so its pending readback could be canceled before delivery. Surface-pick eligibility is now separate from edge-analysis eligibility.
- Surface clicks could be remapped to an old nearest-edge candidate. Section face picking now bypasses edge snapping and disables hover readbacks while armed.
- Shift did not change slider dragging. Relative motion now uses 0.1x speed when Shift is held, without an absolute cursor jump.
- The previous nudge expression could omit the plus button for a frame when minus was clicked. Both controls now render every frame. Shift state is latched across press/release.
- The ordinary installed VTX executable was older than the development build. The corrected executable is installed with a rollback copy at `%LOCALAPPDATA%\VTXDesktop\VTX-before-section-input-20261204.exe`.

## Regression suite

`cargo test -p triangulate --example vtx --features "desktop parallel"` passed 81 tests, including native-route eligibility and real egui pointer/modifier event cases. The `hot` optimized desktop build passed.

## Actual Windows input

The committed `scripts/probe_section_input.py` uses native cursor, mouse, and keyboard events and captures the client area with Pillow. It reads the app's hot session and ready marker to identify its process. These checks did not call `Tools::section_picked` directly.

On `sample.step` at 1100 x 760:

- A 40-pixel Shift-slider drag moved normalized position from 0.5 to 0.5114286. A normal drag over the same interval ended at 0.61428595, demonstrating approximately 10x finer motion.
- Shift-plus moved normalized position from 0.61428595 to 0.6142993. With a 75 mm span, that is approximately 0.001 mm, within float precision.
- After an edge measurement had populated the index, a face click adjacent to the side edge selected normal `[1, 0, 0]` and normalized position `1`, as expected for the sample's X side face.

On `MK3_cutting_assembly_light.step`:

- Toolbar Section, Pick face, and a native click on the central face produced normal `[0, 0, 1]` and normalized position `0.35782605`.
- Assembly face resolution takes longer than the sample, so the section panel shows a busy indication while a request is pending and confirms successful face selection.
- The corrected MK3 development window runs under the automatic watcher. The original STEP file was not modified. STEP import's existing caught triangulation warnings are not addressed by this input fix.

The probe refuses keyboard/Shift input if Windows has not granted the target window foreground focus. Prefer the actual toolbar click to activate a newly opened window before keyboard tests. Its `close` action refuses to close a window with unsaved annotation text.
