# Read-only KiCad layout preview

Open a `.kicad_pcb` from the native VTX file picker, drop it on the window, or pass its path to `vtx`. PCB and CAD tabs can coexist. There is no dependency on KiCad, a converter, Python, component libraries or a network service. **This milestone is 2D only.** It does not open schematics, load 3D component models or write to a board.

## Inspect a layout

- Drag to pan; wheel or pinch about the cursor. **F** or **Home** fits the board. **B** mirrors X without changing board coordinates or rewriting layer assignments. Use layer presets for front/back visibility.
- Hover for identification, click for properties, **Ctrl+click** or **Cmd+click** for a net across visible layers. Click a component reference or net in the inspector to follow it. Double-click a component object to frame its footprint. **Focus** fits the current selection. **Esc** dismisses search/selection or cancels a pending PCB import.
- **Ctrl+F** / **Cmd+F** searches references, values and nets. **L** collapses the layer list. Toggle rows with checkboxes, click a name to activate, use **Solo** to isolate/restore or **Dim** to de-emphasize other layers. **Page Up/Down** steps through layers. Paste, mask, fabrication and courtyard layers start hidden.
- **Filters** control object classes. The footprint filter affects footprint artwork, not the pads or text. **G** toggles the grid. The status bar switches between mm and mils and shows the cursor in board coordinates. Check the warnings indicator before interpreting a board.
- **Ctrl+R** reloads; **Ctrl+Shift+R** toggles VTX's existing file watcher. A reload preserves navigation and, for an unchanged layer stack, filters. Selections are revision-local. Geometry is never recomputed for navigation or highlighting.

For automated inspection see the [JSON commands and session examples](CLI.md#kicad-boards). A session can follow a pad to its net, other pin functions, trace widths and via spans without rendering anything. A `pick` uses the CPU spatial index. A click on a drill in the desktop can inspect its owner; a pixel query at the hollow center returns no copper.

## Implementation and limits

`native/triangulate/examples/desktop/pcb/` contains the byte parser, semantic model, indexes, GPU batches, controls and asynchronous document loader. `desktop/cli/board.rs` provides headless views and timing. The parser uses KiCad's [board format](https://dev-docs.kicad.org/en/file-formats/sexpr-pcb/index.html) and [common syntax](https://dev-docs.kicad.org/en/file-formats/sexpr-intro/index.html). It indexes slices of top-level records rather than materializing a nested syntax tree. It resolves net codes/names and layer IDs, retaining absolute integer nanometers. Index and geometry construction run concurrently after parsing. The window's existing device is shared; startup preparation overlaps device creation. Upload is on the worker. The renderer retains instanced strokes, arcs, rounded pads and polygon strips with object metadata. Per-view uniforms and group colors, not PCB geometry, change on inspection. The most recent eligible board is cached in process by content hash (≤16 MiB input, ≤64 MiB of geometry buffers and ≤200k objects); no disk cache or board-side files are required.

This is an inspection aid, **not a fabrication plot or electrical verification**. Zone fills are the stored contours and can be stale. No refill or connectivity inference occurs. An unavailable fill shows its saved outline if available, with a warning. Read parser and tessellation warnings: malformed or unsupported features can leave an incomplete view.

- Stroke glyphs, text placement, dashed lines, some dimensions, curves in polygons, and mask/paste clearances are approximate. Imported font outlines are not reproduced. Images, tables, barcodes and secondary machining are not supported.
- Via spans and per-layer shapes are respected, but the final drill pass punches through the visible composite, not a depth-resolved stack. Isolate individual copper layers when inspecting blind/buried vias. Unused rings are not removed by connectivity analysis.
- Multiple geometry records can represent a single multilayer padstack or zone. The JSON detail rows expose layer variants. IDs are valid only for the loaded revision.
- CAD comparison, analysis, measurement, annotations, PDF, Explorer preview and 3D tools do not operate on PCB documents. PNG export is via `vtx render`.

## Reproducing validation

From `native/`, use `cargo build --release -p triangulate --example vtx --features desktop,parallel`. The following commands are for a developer checkout; substitute an actual populated, routed board. No benchmark numbers below are assertions about other machines.

```sh
cargo test --release -p triangulate --example vtx --features desktop,parallel
VTX_PCB_FIXTURE=/path/to/board.kicad_pcb \
  cargo test --release -p triangulate --example vtx --features desktop,parallel \
  -- --ignored --test-threads 1 --nocapture
v=target/release/examples/vtx
$v bench-pcb board.kicad_pcb --size 1400x1000
VTX_FRAME_TRACE=1 $v board.kicad_pcb

# Optional reproducible synthetic fixtures (~260 MB; use a new directory)
rustc --edition 2021 -O ../scripts/pcb_stress.rs -o target/pcb-stress
target/pcb-stress target/pcb-fixtures
$v bench-pcb target/pcb-fixtures/stress-50.kicad_pcb
```

The opt-in tests include GPU readback and p95 interaction budgets. Optionally set `VTX_PCB_PREP_MS` for a **fixture- and machine-specific** maximum read + parse + prepare time. `bench-pcb` fences GPU completion on every sample and excludes image encoding, UI, window creation and presentation. It reports device creation and upload including pipeline creation separately. `VTX_FRAME_TRACE` instead reports the real window's startup, load phases, time waiting for the device, CPU-side upload and first present. Do not add the two reports together. A frame submitted for presentation is not a measurement of input-to-photon latency.

### Reference run

Linux 6.8 x86-64, Intel Core i9-9900K, 62 GiB usable RAM, NVIDIA RTX 3070 8 GiB, Vulkan, rustc 1.99.1, release `desktop,parallel`. One fresh process per board, OS/driver caches not flushed. Window: private Xvfb 1100×760, FIFO. These are exploratory samples including X11 presentation costs; additional builds were running during some samples. The three synthetic boards are grids of short 0.08 mm segments spread across four copper layers (74,873 / 371,334 / 1,468,874 segments), **not** substitutes for zone-heavy designs.

| Board (decimal MB) | Read/hash ms | Parse ms | Geometry + indexes ms | Device wait ms | CPU upload ms | First board present from open ms | Peak RSS MiB | GPU MiB¹ |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| PIC programmer 0.64 | 0.5 | 6 | 4 | 346 | 20 | 408 | 295 | 80 |
| Video 5.82 | 5 | 49 | 46 | 207 | 7 | 348 | 304 | 96 |
| Synthetic 10 | 8 | 79 | 31 | 140 | 22 | 314 | 338 | 64 |
| Synthetic 50 | 25 | 404 | 168 | 0 | 38 | 666 | 441 | 80 |
| Synthetic 200 | 98 | 1,670 | 682 | 0 | 15 | 2,492 | 886 | 160 |
| VME-WREN 69.64 | 33 | 470 | 323 | 0 | 9 | 859 | 395 | 112 |
| Jetson AGX Thor baseboard 84.81 | 39 | 767 | 338 | 0 | 10 | 1,181 | 475 | 128 |

¹ `nvidia-smi` process allocation sampled after first frame, **not peak VRAM**. Peak RSS is Linux `VmHWM` at sampling time. Cold window/surface setup took 245–355 ms from application resume, overlapping read/parse/build. The small and 10 MB cold targets were **missed**. Three unchanged 10 MB reloads took 4.6–7.5 ms through cache lookup and 31.2–33.4 ms through first present, also over the 30 ms goal. The 50 and 200 MB synthetic opens were under target on this run. With StickHub active and two other tabs parked, the idle process used 7 ticks at 100 Hz over 20 seconds (0.35% of one CPU) with no new frame-trace entries.

Offscreen 1400×1000, times in ms. Navigation is 60 pan/zoom frames, visibility and net toggling 40 each, pick/search 1,000 each. p95s measure completed offscreen frames or individual CPU operations, not displayed FPS.

| Board | Device | Upload + pipelines | First frame | Nav p95 | Layers p95 | Net p95 | Pick p95 | Search p95 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Video | 177 | 36 | 1.80 | 0.66 | 0.43 | 0.49 | 0.022 | 0.003 |
| VME-WREN | 157 | 48 | 2.52 | 2.21 | 1.24 | 1.42 | 0.044 | 0.007 |
| Jetson | 153 | 47 | 2.96 | 2.04 | 2.07 | 1.76 | 0.049 | 0.004 |

### Correctness checks

Validated against KiCad demos, not just hand-written forms. The PIC programmer revisions for 6, 7, 8, 9 and 10 each returned 63 components, 247 pads, 6 vias, 370 tracks, 111 non-empty nets and 20 layers. Independent record counts on VME-WREN matched 1,508 footprints, 6,883 pads, 4,374 vias, 26,650 tracks (including 1,792 arcs), 1,800 nets and 39 layers. IC14 has 784 BGA pads. Jetson matched 1,125 footprints, 4,862 pads, 3,235 vias, 22,151 tracks, 1,387 nets and 37 layers.

For an independent **validation-only** comparison, KiCad CLI 11.0.0 produced black-and-white SVG layer exports with actual drills, no sheet and no refill. The reference SVG viewBox was mapped to VTX's reported `center_mm`, `px_per_mm` and image dimensions, then rasterized with librsvg. Binary foreground mask intersection-over-union (reference channel <128, VTX max RGB >110) was 0.977/0.979 on StickHub F.Cu/B.Cu at 1200×2400 and 0.982/0.981 on Video In1.Cu/In2.Cu at 4000×1800. Video outer layers scored 0.841/0.818; PIC 10 at 2800×2000 scored 0.716/0.979. Thin strokes, antialiasing, text and non-plated hole depiction differ. These checks are not pixel parity. KiCad and SVG are **not** in the viewer or CLI rendering path. Mixed STEP/PCB tab switching, cancellation during the 200 MB load, cursor inspection, keyboard search/highlight, flip, cached reload and external file changes were exercised in a private X11 window. Windows/macOS runtime tests, peak VRAM, displayed refresh rates and broader visual and CAD performance regression coverage remain outstanding.
