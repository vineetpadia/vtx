# VTX

A fast, local CAD and 3D viewer. Minimal UI, clear views, familiar controls.

Most of VTX is LLM-generated. I built it because I was frustrated with slow 3D viewers across different platforms and wanted something fast and straightforward for opening and inspecting models.

![VTX showing an openly licensed NEMA-17 stepper motor model](docs/media/nema17-viewer.png)

**Download:** [Windows installer](https://github.com/vineetpadia/vtx/releases/latest/download/VTX-Setup.exe) · [Mac Apple silicon](https://github.com/vineetpadia/vtx/releases/latest/download/vtx-macos-arm64.zip) · [Mac Intel](https://github.com/vineetpadia/vtx/releases/latest/download/vtx-macos-x64.zip) · [Linux](https://github.com/vineetpadia/vtx/releases/latest/download/vtx-linux-x64.tar.gz)

[Installation help and portable downloads →](docs/INSTALL.md)

## Features

- **Tabs and comparison:** open up to six models in one window. With two or more tabs, **Compare** offers synchronized side-by-side views, overlay and rendered-image differences. This is a visual check, not a CAD geometry diff.
- **Review history:** undo or redo camera, section, visibility, annotation and pin edits per document. **⋯ → Saved views** stores named inspection states.
- **Click to inspect:** click a hole, edge or face to see its size, along with the part's dimensions, weight and quantity. **Ctrl-click** a second one for the distance or angle between them.
- **Measure:** click two holes, edges or faces, or switch to points and angles. Pin dimensions to the model.
- **Find:** press Ctrl+F and type; every matching part lights up in the model, and Enter steps through them.
- **Check the model:** inspect mesh health, sample wall thickness, check component clearance and compare surfaces against a second open revision. Export CSV results. See [analysis scope and accuracy](docs/INSTALL.md#analyze-geometry).
- **STEP measurements:** recognized edges and planar faces use original analytic geometry when the match is unambiguous. Measure identifies the source or fallback used.
- **Properties:** inspect bounding dimensions, draw a bounding box, and calculate mesh surface area, volume, centroid and density-based mass for the whole model or a selected component.
- **Quiet interface:** tools open as a small strip over the model, and results appear on a card. The side panel holds only the parts list and settings. Press **F11** for a distraction-free view, then **F11** or **Esc** to return.
- **Section:** click a hole, then **Section**, to cut exactly through it; or slice along a picked face or X, Y, or Z with hatched, body-colored cut faces. Drag the on-model handle, hold Shift for fine adjustments, or double-click it to center the cut.
- **Four views:** press **4** for Top, 3D, Front and Right together, at one shared scale. Section, explode and selection apply to all four.
- **Explode** separates assembly components with a slider and uses their geometry to choose paths and spacing. In models with subassemblies, whole assemblies separate first, then the parts inside them. Use **Assemble** to return them to their original positions.
- **Parts:** click a component in the model or search the assembly tree. Right-click to isolate, hide, make transparent, or zoom to a selection. **Share → Bill of materials** exports component counts as CSV.
- **Navigation:** click a face, edge, or corner of the view cube to align the camera, or drag it to orbit. Right-click a model face to look straight at it or place a section.
- **Orientation:** if a model lies on its side, right-click a face and choose **Set as Top** or **Set as Front**, or right-click the view cube for Y up and Z up. VTX remembers the choice for each file.
- **Settings:** switch to dark mode and customize the viewer in **⋯ → Settings** or [edit settings.json](docs/INSTALL.md#settings-and-dark-mode). Changes take effect without restarting.
- **Capture:** copy a clean viewport image or save a PNG from **Share**.
- **Notes:** right-click a face and choose **Note** to add a numbered pin, choose colors and callout shapes, and resolve or reopen notes. Save an editable `.vtx-markup.json` review, or export a PDF or annotated PNG.
- **File review** reloads the current model while keeping your view. Enable auto-reload or browse neighboring files from the file menu.
- **Display modes:** original colors, monochrome, component colors and X-ray. Use a single section with caps or an uncapped slab or box.
- **Familiar navigation:** SolidWorks-style mouse controls and zoom toward the pointer.
- **3D models and 2D drawings:** SolidWorks, STEP, STL, OBJ, PLY, glTF/GLB, FBX, 3MF, IFC, and DXF. IGES through an optional extension.
- **Command line for scripts and agents:** measure, find holes and parts, and render labeled images without a window. `vtx session` loads a model once and answers many questions. [Command line guide →](docs/CLI.md)
- **Local viewing:** no model uploads or separate CAD application required. Large STEP files can reuse a [local geometry cache](docs/INSTALL.md#local-step-cache) on subsequent opens.
- **Windows extras:** background auto-updates and an optional, separately installed [navigable Explorer preview](https://github.com/vineetpadia/vtx/releases/download/preview-v0.3.0/vtx-explorer-preview-windows-x64.zip).

Mesh measurements are approximate; SolidWorks appearances and DXF entities have limits. [Format and tool details →](docs/INSTALL.md#open-a-model)

In development: [standalone Parasolid/IGES/BREP import and saved-image fallbacks](native/cad-importer/README.md). These are experimental and are not included in the stable downloads above.

## In action

| Orbit a model | Move a section plane |
|:---:|:---:|
| ![NEMA-17 stepper motor rotating in VTX](docs/media/nema17-orbit.gif) | ![Section plane moving through the stepper motor](docs/media/nema17-section.gif) |

| Measure a diameter | Open a DXF drawing |
|:---:|:---:|
| ![Bearing rim selected with its diameter shown in model units](docs/media/bearing-diameter.png) | ![Openly licensed DXF contours displayed in VTX's 2D view](docs/media/dxf-contours.png) |

Openly licensed examples: [model sources and credits](docs/media/SOURCES.md). Visuals use VTX's native renderer; GIFs use scripted motion, not real-time performance recordings.

## Controls

Drop a file or press **Ctrl+O** (**⌘O** on Mac). **Middle-drag** rotates, **Ctrl+middle-drag** pans, **scroll** zooms, and **F** fits the selected component or the whole view. Click a hole, edge or face to see its size, and **Ctrl-click** another to measure between them. **M** measures between two clicks. **Esc** clears tools.

[Build from source](docs/DEVELOPMENT.md) · [Benchmarks](docs/BENCHMARKS.md) · [Release notes](docs/RELEASE_NOTES.md) · [Explorer preview setup](native/windows-preview/README.md)

STEP core based on [Formlabs Foxtrot](https://github.com/formlabs/foxtrot) ([MIT](native/LICENSE-MIT) / [Apache 2.0](native/LICENSE-APACHE)). [SolidWorks reader attribution](vendor/sldprt/NOTICE.md) · DXF decoding by [dxf-rs](https://github.com/ixmilia/dxf-rs) (MIT).
