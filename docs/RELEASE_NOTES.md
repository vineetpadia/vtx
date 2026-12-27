VTX 0.5.0 adds a **read-only KiCad PCB viewer**. Open a `.kicad_pcb` directly alongside your CAD tabs, without installing KiCad. Press **I** to inspect a location, follow a DRC item, or compare two routing revisions.

### Inspect a board

- **Explore the layout.** Pan and zoom, isolate layers, flip the view with **B**, or find a component or net with **Ctrl+F** / **Cmd+F**. Click for properties and Ctrl-click / Cmd-click to highlight a net.
- **Follow a DRC report.** Paste an item UUID to frame its geometry, or enter X, Y and a radius in millimeters to see all nearby objects across layers.
- **See disconnected regions.** Load an external `islands.json` to color groups of copper on the same net. Only members listed in the report are highlighted.
- **Compare revisions.** Open the newer board, then choose **Inspect → Compare** and select the older file. Added copper is green, removed copper red, changed copper amber, and its previous shape violet.
- **Inspect from scripts and agents.** The new `near`, `locate`, `islands` and `compare` commands return JSON without a GPU. Use `session` to keep a board in memory, or `render` to export a highlighted PNG.

This is a **2D preview**, not an editor or electrical verification tool. It uses the board's saved zone fills, which can be stale. It does not run DRC, infer connectivity, refill zones or write to your board. Check import warnings for unsupported geometry.

[PCB controls and limitations](https://github.com/vineetpadia/vtx/blob/v0.5.0/docs/PCB.md) · [CLI examples and island report format](https://github.com/vineetpadia/vtx/blob/v0.5.0/docs/CLI.md#pcb-debugging)

### Downloads

- **Windows x64:** use `VTX-Setup.exe` for automatic updates. `VTXDesktop-win-Portable.zip` supports updates; `vtx-windows-x64.zip` is for manual updates. Windows builds are unsigned.
- **macOS:** choose `vtx-macos-arm64.zip` for Apple silicon or `vtx-macos-x64.zip` for Intel. The app is not notarized.
- **Linux x64:** extract `vtx-linux-x64.tar.gz` and run `VTX`.
- **Windows Explorer preview:** unchanged; the [separate optional download](https://github.com/vineetpadia/vtx/releases/tag/preview-v0.3.0) is still 0.3.0.

[Installation, controls and privacy](https://github.com/vineetpadia/vtx/blob/v0.5.0/docs/INSTALL.md)
