VTX 0.4.0 makes models quicker to understand: click anything to see its size, open four aligned views, take assemblies apart in order, and inspect models from scripts or AI agents.

### Downloads

- **Windows x64:** use `VTX-Setup.exe` for automatic updates. `VTXDesktop-win-Portable.zip` supports updates; `vtx-windows-x64.zip` is for manual updates. Windows builds are unsigned.
- **macOS:** choose `vtx-macos-arm64.zip` for Apple silicon or `vtx-macos-x64.zip` for Intel. The app is not notarized.
- **Linux x64:** extract `vtx-linux-x64.tar.gz`.
- **Windows Explorer preview:** unchanged; the [separate optional download](https://github.com/vineetpadia/vtx/releases/tag/preview-v0.3.0) is still 0.3.0.

### What's new

- **Click to inspect.** Click a hole, edge or face to see its size, with the part's name, dimensions, weight and quantity. Ctrl-click a second one for the distance or angle between them.
- **Four views.** Press 4 for Top, 3D, Front and Right at one scale. Sections, explode and selection apply to all four.
- **Explode by assembly.** Whole assemblies separate first, then subassemblies, then parts. Parts no longer appear to shrink as you drag.
- **Set the orientation.** Right-click a face and choose Set as Top or Set as Front, or switch between Y up and Z up. VTX remembers it for each file.
- **Real part names.** STEP assemblies show the product names and structure stored in the file.
- **See selected parts anywhere.** A selected part shows through whatever covers it.
- **Command line.** Get sizes, holes, distances and labeled images as JSON, without a window. [Guide](https://github.com/vineetpadia/vtx/blob/v0.4.0/docs/CLI.md)

### Fixes

- **Overall dimensions of some STEP models were too large**, because unused construction points were counted. If you relied on the size shown in the bottom bar for a STEP file, check it again.
- **Left and Right were swapped** on the view cube and in the Views menu.
- STEP units are now found in files that declare more than one length unit.
- Import warnings appear in the bottom bar instead of only under Analyze.
- Complete spheres in STEP files are no longer missing.

### Changed

- With no tool open, a click now shows the inspection card instead of opening Measure. **Measure** (M) still opens the measuring tools.
- Reviews saved with an exploded view may look different, because explode uses a new layout.
- Large STEP files are imported once more after updating, then cached again.

Large STEP files use an optional local geometry cache by default. For confidential models, disable **Settings → Cache large STEP models** before opening them. Models are not uploaded.

[Installation, controls, privacy and limitations](https://github.com/vineetpadia/vtx/blob/v0.4.0/docs/INSTALL.md)
