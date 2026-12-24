# VTX command line

Inspect models without opening a window. Each command prints one JSON object on one line, so scripts and AI agents can read it. It needs a working GPU or a software Vulkan driver, but no display. Run `vtx --help` for every option.

## Start here

```sh
vtx info part.step                      # size, units, parts, import warnings
vtx render part.step -o sheet.png       # Top, 3D, Front and Right on one sheet
vtx holes part.step                     # hole and shaft diameters, depths, positions
```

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

## A good order for an agent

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
