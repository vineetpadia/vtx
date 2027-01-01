# VTX command line

Inspect models without opening a window. Each command prints one JSON object on one line, so scripts and AI agents can read it. CAD commands and PCB rendering need a working GPU or a software Vulkan driver, but no display. PCB metadata and picking do not initialize a GPU. Run `vtx --help` for every option.

## Start here

```sh
vtx info part.step                      # size, units, parts, import warnings
vtx render part.step -o sheet.png       # Top, 3D, Front and Right on one sheet
vtx holes part.step                     # hole and shaft diameters, depths, positions
```

## Export geometry

```sh
vtx export motor.step -o motor.3mf
vtx export model.stl --input-unit in -o model.glb
vtx export model.glb -o model.stp
```

Also works in `session`. In the viewer use the **up arrow beside Open**, or **Tools → Export** in a narrow window. Choose a new filename: existing files are never overwritten.

- **Outputs:** binary STL, OBJ, binary PLY, 3MF, GLB, embedded glTF, binary FBX, DXF, IFC4, IFCZIP, STEP (`.step`, `.stp`, `.p21`) and IGES (`.iges`, `.igs`). These are local geometry writers. STEP and IGES produce planar facets, not editable solids or analytic curves. They can make very large files. IGES import still needs the optional reader.
- **Scope:** whole loaded mesh, assembled, including hidden parts. One flattened model without assembly hierarchy, materials, original CAD features, section cuts, review data or drawings attached to the model. IFC uses a single proxy, not building semantics. DXF writes 3D faces and line segments; drawings with linework can only export to DXF. No point clouds, raster previews, native SolidWorks, Parasolid or KiCad output.
- **Units:** source units when available, otherwise millimeters. `--input-unit mm|cm|m|in` overrides this. STL, OBJ and PLY use mm coordinates without standard unit metadata. GLB/glTF use meters. The CLI returns `mm_per_input_unit`, `assumed_mm`, counts and `import_warnings`. The CLI `unit` field describes the loaded model, not the destination.
- **Accuracy:** uses viewer coordinates and tessellation, including any recentering or precision loss at import. Source import warnings can mean missing geometry. IFC readers may remove tiny mechanical facets, including when reopening IFC in VTX; prefer 3MF or GLB to preserve a detailed mesh. Check scale and closure before manufacturing. VTX does not repair meshes. Limit: 8 million triangles, 512 MiB of source mesh buffers, 65,536 placements and 8,192 mesh buffers. Individual writers or readers may have lower limits.

Run `python3 scripts/test_export.py PATH_TO_VTX` to exercise conversions and re-import on a machine with graphics support.

## Ask several questions

Loading a large model takes seconds; answering takes milliseconds. A session loads it once and reads one command per line:

```sh
vtx session assembly.step <<'EOF'
parts --match bearing
render -o bearing.png --select 12 --section x=50%
pick --view front --at 700,500
distance --a 12 --b 40
EOF
```

The first line of output is the `info` summary. A failed command prints `{"ok":false,"error":...}` and the session continues. `open other.step` switches models.

## KiCad boards

Replace `assembly.step` with `board.kicad_pcb` to keep a board in memory. The initial PCB session line reports the file, import time and warnings. Use `info` for the full summary. Each command below also runs on its own, e.g. `vtx component board.kicad_pcb --ref U4 --pad 1`.

```sh
vtx session board.kicad_pcb <<'EOF'
info
layers --copper
components --match 74LS
component --ref U4 --pad 1
nets --ref U4
net --name /WRITE_RAM
net --name /WRITE_RAM --routes --layer F.Cu
net --name /WRITE_RAM --routes --kind via
render --layer F.Cu -o front.png
render --net /WRITE_RAM --zoom U4 -o pin.png
pick --net /WRITE_RAM --zoom U4 --at 700,500
EOF
```

Use the net name from the actual pad response; `/WRITE_RAM` is an example from KiCad's video demo. A pad can include `pin_function`, `pin_type`, mount, slot, layers and location. `anchor_mm` is its placement; `at` may be offset from it. A null net means no assignment. **Net membership does not prove continuity.** The viewer does not route, refill zones, or run DRC. Inspect `warnings` before making conclusions. Zone rows distinguish stored fills from outlines.

- `components`, `nets`, `layers`, `component`, `net` return a `list` with `matched`, `offset`, `returned`, `truncated`. Page with `--offset N --limit N` (default 40, 0 for counts). `--match` is a substring filter; explicit names prefer exact spelling. Duplicate references require `component --id N` from the components list.
- `component` lists pads. `net` lists endpoints by default; `--routes` lists segments, arcs, vias and zones. Additional geometry rows for one physical padstack or zone have `layer_variant: true`. Per-layer counts can include the same through-hole on multiple layers. Detail counts apply to the entire component or net, not the current page.
- Coordinates are absolute board millimeters, +Y down. `render` and `pick` share `--size WxH` (default 1400x1000), `--layer` (isolate), `--net` (highlight), `--flip` (mirror X) and `--zoom REF` (frame a footprint). Use the **same options** to pick pixels in a rendered image. `--at X,Y` accepts zero-based pixels from top left and can be repeated. It returns pixel-center `xy_mm`, the object or null, and the view transform. Picking tests geometry, not antialiasing coverage.
- Only `render` and `bench-pcb` request a GPU. `pick` builds the CPU spatial index on demand. `open` can switch between boards and CAD models in one session. See [PCB viewer and benchmarks](PCB.md).

### PCB debugging

Run these as standalone commands, or omit `vtx` and the current board path in a session. All four queries are GPU-free and accept `--offset N --limit N` (default 40). `matched` counts the whole result, `returned` the page. Only PNG rendering needs a GPU here.

```sh
vtx near board.kicad_pcb --at 109.55,82.925 --radius 1 --layer B.Cu
vtx locate board.kicad_pcb --uuid d1896cb0-315e-416c-a253-a948cec5fb69
vtx islands board.kicad_pcb --connectivity islands.json --net AGND
vtx compare after.kicad_pcb --before before.kicad_pcb --net AGND
vtx render board.kicad_pcb --center 109.55,82.925 --radius 2 --layer B.Cu -o local.png
vtx render board.kicad_pcb --uuid d1896cb0-315e-416c-a253-a948cec5fb69 -o pad.png
vtx render board.kicad_pcb --connectivity islands.json --net AGND --island 2 -o island.png
vtx render after.kicad_pcb --before before.kicad_pcb --layer B.Cu -o changes.png
```

- **`near`** takes a single `--at X,Y` in **mm**, not the pixels used by `pick`. It returns every intersecting geometry record, nearest first, across all layers unless filtered by `--layer` or `--net`. Distance is to the actual shapes, not just their bounding boxes or centers. Zero radius finds objects at a point. Drills count as part of their owner and do not obscure other objects. Multiple records can belong to the same source UUID. `--center X,Y --radius MM` frames a region for both `render` and `pick`; use a positive radius.
- **`locate`** accepts a KiCad `uuid` or legacy `tstamp` (case-insensitive). It returns bounds and all matching geometry, including padstack variants, zone contours or children of a footprint. `--uuid` frames and highlights the result in `render` and `pick`. Use a marker's `items[].uuid`, not the marker type. A regenerated or absent UUID is an error; try `near` with the marker's mm position instead. Numeric object IDs are local to a revision or comparison.
- **`islands`** reads external membership, **not a connectivity calculation**. Use EEflow `islands.json` (`groups` keyed by exact net name), not a score summary or a DRC report. Each array within a net is one island, numbered from 1 in report order. A UUID string selects all copper variants of that item. To distinguish two disjoint stored fills of one zone, use a selector with the zone UUID, layer and one-based `contour` reported by `locate`. For example:

```json
{"groups":{"AGND":[["pad-a","track-a",{"uuid":"zone-a","layer":"B.Cu","contour":1}],["pad-b",{"uuid":"zone-a","layer":"B.Cu","contour":2}]]}}
```

  Substitute actual board UUIDs. Use `--net AGND` to restrict the report; add `--island 2` to select just the second group. A pad-only report colors pads only. Unlisted copper is unclassified. Unknown items, net mismatches or conflicting membership in the requested groups fail rather than guessing. Matching IDs are not proof that the report is current. `render` and `pick` return the color legend under `overlay`.
- **`compare`** takes the **after** board as the current file. The `comparison` summary and individual `before`/`after` rows describe added (green), removed (red) and changed (amber, previous shape violet) copper. `--net` and `--layer` retain changes affecting either side; `unchanged_board` always refers to the full board. `render` and `pick` take the same `--before` option. The comparison is temporary; the session stays on the current revision.

  This compares parsed copper objects, not pixels or a Boolean area difference. Equal geometry, layers, drill and net name cancel as a multiset even with new UUIDs, reordered items, reversed tracks or reordered polygon starts. Remaining items of the same kind with matching UUIDs pair as edits. A reroute with new IDs can therefore be an addition and removal. Contours of a changed pour are compared individually; a changed contour is highlighted in full. Unfilled outlines, keepouts, mask and paste are excluded. Check warnings for missing geometry and use saved fills from the intended revisions.

## A good order for a CAD agent

1. **`info`** for scale, units and the largest and most repeated parts. If `import_warnings` is not zero, some geometry is missing.
2. **`render`** the default sheet to see the shape. Images carry the view name, overall size, axes and, on flat views, a scale bar.
3. **`parts --match TEXT`** to find a part number. Identical parts are grouped; `--all` lists each one with its center.
4. **`render --select N`** to see where it is. It shows through whatever covers it, and is labeled. Use `--isolate N` to see it alone.
5. **`pick`** with the same view options as a `render` to turn a pixel into a part, point and surface normal.
6. **`holes`, `distance`, `props`** for numbers. Prefer these over estimating from pixels.

## What the numbers mean

- **Units:** every result has a `unit`. It is `mm` when the file declares its units, otherwise `model units`.
- **Orientation:** `info` reports which model axes are `top` and `front`. These follow what was set in the viewer for that file, otherwise +Y and +Z, or +Z and -Y with **New models are Z up** in Settings. If a render shows the model on its side, add `--up z`. Coordinates always use the model's own axes.
- **Parts:** numbers match the viewer. Names are assembly paths, such as `Gantry/B Drive/M5 1mm Shim`. A part or assembly name selects everything it matches.
- **`holes`** reads STEP geometry, not the mesh. It lists complete cylinders only: fillets, partial arcs and countersink cones are left out, and a counterbored hole appears as two rows. `depth` is the length of the cylindrical wall.
- **`distance` and `props`** use the display mesh, so curved surfaces are approximate. `props` assumes steel unless you pass `--density`.
- **`--section`** removes the side nearer the viewer. Add `--flip` for the other side.

Single commands exit with status 1 on failure. Large STEP files are cached locally between runs, following the viewer's cache setting.

## Running it

- **Linux:** `./VTX info part.step` from the extracted folder.
- **macOS:** `/Applications/VTX.app/Contents/MacOS/VTX info part.step`.
- **Windows:** VTX is a windowed program, so a terminal does not show its output directly. Pipe it: `VTX.exe info part.step | more`, or in PowerShell `& .\VTX.exe info part.step | Out-String`.

The examples above write `vtx` for whichever of these applies.
