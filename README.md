# VTX

A fast, local CAD and 3D viewer. Minimal UI, clear views, familiar controls.

Most of VTX is LLM-generated. I built it because I was frustrated with slow 3D viewers across different platforms and wanted something fast and straightforward for opening and inspecting models.

![VTX showing an openly licensed NEMA-17 stepper motor model](docs/media/nema17-viewer.png)

**Download:** [Windows installer](https://github.com/vineetpadia/vtx/releases/latest/download/VTX-Setup.exe) · [Mac Apple silicon](https://github.com/vineetpadia/vtx/releases/latest/download/vtx-macos-arm64.zip) · [Mac Intel](https://github.com/vineetpadia/vtx/releases/latest/download/vtx-macos-x64.zip) · [Linux](https://github.com/vineetpadia/vtx/releases/latest/download/vtx-linux-x64.tar.gz)

[Installation help and portable downloads →](docs/INSTALL.md)

## Features

- **Measure:** select lines and curves; compare edge gaps, lengths, and angles. Measure point distances, XYZ offsets, diameters, and radii, with snapping and mm/inch display.
- **Section:** slice along X, Y, or Z with hatched, body-colored cut faces. Flip the cut or look straight at it.
- **Explode** separates assembly components with a slider and uses their geometry to choose paths and spacing. Use **Assemble** to return them to their original positions.
- **Parts** highlights, hides, or isolates assembly components.
- **Annotate** adds text callouts. Save the current camera, section, explosion, component visibility, and notes in a `.vtx-markup.json` review file.
- **File review** reloads the current model while keeping your view. Enable auto-reload or browse neighboring files from the toolbar menu.
- **Clear CAD views:** white background, edge outlines, supported colors, transparency, and labels. Standard views and orthographic projection.
- **Familiar navigation:** SolidWorks-style mouse controls and zoom toward the pointer.
- **3D models and 2D drawings:** SolidWorks, STEP, STL, OBJ, PLY, glTF/GLB, FBX, 3MF, IFC, and DXF. IGES through an optional extension.
- **Local viewing:** no model uploads or separate CAD application required.
- **Windows extras:** background auto-updates and an optional, separately installed [navigable Explorer preview](https://github.com/vineetpadia/vtx/releases/download/preview-v0.2.1/vtx-explorer-preview-windows-x64.zip).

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

Drop a file or press **Ctrl+O** (**⌘O** on Mac). **Middle-drag** rotates, **Ctrl+middle-drag** pans, **scroll** zooms, and **F** fits. Click an edge to measure; **Ctrl-click** a second to compare. **Esc** clears tools.

[Build from source](docs/DEVELOPMENT.md) · [Benchmarks](docs/BENCHMARKS.md) · [Release notes](docs/RELEASE_NOTES.md) · [Explorer preview setup](native/windows-preview/README.md)

STEP core based on [Formlabs Foxtrot](https://github.com/formlabs/foxtrot) ([MIT](native/LICENSE-MIT) / [Apache 2.0](native/LICENSE-APACHE)). [SolidWorks reader attribution](vendor/sldprt/NOTICE.md) · DXF decoding by [dxf-rs](https://github.com/ixmilia/dxf-rs) (MIT).
