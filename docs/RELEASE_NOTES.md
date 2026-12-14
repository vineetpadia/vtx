VTX 0.3.0 adds multi-document review, geometry analysis and faster repeat STEP opens on Windows, macOS and Linux.

### Downloads

- **Windows x64:** use `VTX-Setup.exe` for automatic updates. `VTXDesktop-win-Portable.zip` supports updates; `vtx-windows-x64.zip` is for manual updates. Windows builds are unsigned.
- **macOS:** choose `vtx-macos-arm64.zip` for Apple silicon or `vtx-macos-x64.zip` for Intel. The app is not notarized.
- **Linux x64:** extract `vtx-linux-x64.tar.gz`.
- **Windows Explorer preview:** [separate optional download](https://github.com/vineetpadia/vtx/releases/tag/preview-v0.3.0). The desktop installer does not install or replace preview handlers.

### What's new

- Open up to six tabs, compare two revisions and restore named views. Undo and redo inspection changes per document.
- Inspect components, hide or isolate them, export assembly quantities, and use the orientation cube and resizable left inspector. Press F11 for focus mode.
- Measure faces, edges and holes. Confirmed STEP features use source geometry; unsupported measurements identify their mesh approximation. Pin dimensions and export annotated PDF or PNG reviews.
- Check mesh health, sample wall thickness, inspect potential interference and measure bidirectional surface deviation. These checks are inspection aids, not manufacturing certification.
- Customize dark mode, controls and display defaults through Settings or `settings.json`.

Large STEP files use an optional local geometry cache by default. For confidential models, disable **Settings → Cache large STEP models** before opening them. Use `vtx --clear-step-cache` to remove existing entries. Models are not uploaded.

[Installation, controls, privacy and analysis limitations](https://github.com/vineetpadia/vtx/blob/v0.3.0/docs/INSTALL.md)
