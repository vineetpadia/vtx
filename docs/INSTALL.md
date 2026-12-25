# Install VTX

[Download the latest release](https://github.com/vineetpadia/vtx/releases/latest). Choose your platform under **Assets**. Downloads are public; no GitHub account is needed. No Rust, Python, browser, or separate CAD application is needed to run VTX.

## Windows

For automatic updates, download and run **VTX-Setup.exe**. This per-user installer needs no administrator access and installs the main app under `%LOCALAPPDATA%\VTXDesktop`. It preserves file-default identities and leaves the separate Explorer preview installation alone. The older manual installation is retained as a fallback.

Updates are checked after the first view appears and at six-hour intervals while VTX is open. Downloads run in the background, are hash-verified, and apply when the last window of that main app closes. Open **… → Check for updates** and choose **Check now** for an immediate check; **Restart to update** reopens the current model. A previous executable is retained in the installation's `rollback` folder. Offline or failed checks do not prevent viewing files. The rollback executable can be opened separately for recovery; updates are disabled for that copy. Reinstall a previous release to restore a complete older installation.

From v0.2.1, updates download from the public GitHub release feed without GitHub CLI, a login, or an access token. If you have v0.2.0, run the latest installer once to switch to this public updater; its existing authenticated updater can also install the new version. The updater-enabled portable ZIP also supports updates, but the plain **vtx-windows-x64.zip** is a manual-update archive: extract it and open **VTX.exe**.

Requires Windows 10 or newer with a Vulkan or Direct3D 12 capable GPU.

The local/source main-app build can be installed separately with `native/windows-app/install.ps1`. It installs `%LOCALAPPDATA%\VTX\VTX.exe`, a Start-menu shortcut and the VTX Open-with command. It preserves file defaults and leaves the Explorer preview handler and its worker executable unchanged. Run its installed `install.ps1 -Uninstall` to restore the previous app registrations; application files are retained.

Download the separate [Windows Explorer preview package](https://github.com/vineetpadia/vtx/releases/download/preview-v0.3.0/vtx-explorer-preview-windows-x64.zip), extract it, and double-click **Install.cmd**. [Preview details](../native/windows-preview/README.md). Select a model with the Preview pane enabled (**Alt+P**) to see the saved SolidWorks image immediately, followed by a navigable model in the same pane. Middle-drag to rotate, **Ctrl+middle-drag** to pan, wheel to zoom, and **F** to fit; DXFs use drag-to-pan. A 1920 × 1440 image is cached for future selections, and background work is cancelled when selection changes. Files without a saved image load directly or use the cache. Registration is per user, preserves double-click associations, and includes a restore command. This handler is installed separately and is not bundled with the main-app installer.

Preview builds are unsigned. Windows may show an unknown-publisher prompt. Check that the download came from this repository before choosing **More info → Run anyway**, if your Windows policy allows it.

## macOS

Download **vtx-macos-arm64.zip** for Apple silicon (M-series), or **vtx-macos-x64.zip** for Intel. Unzip, drag **VTX.app** into **Applications**, then open it. Requires macOS 12 or newer.

Preview builds are not notarized. If macOS blocks the first launch, try opening the app once, then use **System Settings → Privacy & Security → Open Anyway**. [Apple's instructions](https://support.apple.com/en-us/102445). VTX does not change Gatekeeper settings.

## Linux

Download **vtx-linux-x64.tar.gz**, extract it, and open the executable **VTX** inside the extracted folder. Requires an x86-64 desktop with glibc 2.35 or newer (such as Ubuntu 22.04+), X11 or Wayland, and a working Vulkan driver. The file chooser uses your desktop's XDG portal.

If your file manager asks how to open it, choose **Run**. You can also launch it from a terminal:

```sh
./VTX
```

## Open a model

Drop a model into the VTX window, or press **Ctrl+O** (**⌘O** on Mac). Middle-drag to rotate, **Ctrl+middle-drag** to pan, **Shift+middle-drag** to zoom, and **F** or double-middle-click to fit the current view. **Alt+middle-drag** rolls the view. Scroll to zoom toward the pointer; **R** resets the camera. Saved SolidWorks mouse rotation speed, reverse-wheel direction and zoom-about-center preferences are read on startup when available, without launching SolidWorks. The normal SolidWorks wheel direction is backward/toward you to zoom in. Keep OBJ/MTL textures and glTF companion files beside their model.

DXF drawings open in a fitted front view. **Drag to pan**, scroll to zoom, and press **R** to fit again. Lines, arcs, circles, polylines (including curved segments), ellipses, supported splines and nested block inserts are displayed as antialiased linework. Off layers and invisible entities stay hidden. Text, dimensions, hatch fills, external references, some layer flags and advanced entity types are incomplete; skipped entities are reported in **I** details.

The Windows app includes the new [folded-V icon](../assets/vtx.svg) in its executable, taskbar/window and Open-with registration. The editable SVG and multi-resolution ICO are in `assets/`; `python scripts/build_icon.py` regenerates the PNG/ICO assets with Pillow.

A warning in the bottom corner counts anything that could not be imported; click it for details.

Use the file menu → **File details** (or **I** with no part selected) for model details, including the names and original local paths of unresolved SolidWorks parts.

### Settings and dark mode

The toolbar holds the parts list, the file menu (its name is the open file), **Find a part**, **Measure**, **Section**, **Explode**, **Share** and **⋯**. On narrow windows the tools move into a **Tools** menu. Measure, Section and Explode open a small strip over the model and leave the side panel alone; a button stays lit while the model is cut or apart. Open **⋯ → Settings** for preferences. Drag the side panel's right edge to resize it. **F11** hides the controls and overlays; use **F11** or **Esc** to return. Choose **Dark mode** for the interface; **Canvas → Auto** follows that choice, or select a separate background.

**Find a part** (**Ctrl+F**) highlights every match in the model as you type, and filters the parts list. **Enter** steps to the next match and **Shift+Enter** to the previous one. Words can be in any order, and `m5×10` also finds `M5x10`. If no part has that name, assemblies are searched and all their parts are shown. **Esc** clears it.

Use **Edit settings.json** for the built-in JSON editor and **Copy path** to locate the same file in another editor. Changes saved externally are checked once a second. Use a JSON object with double-quoted keys and no comments. Missing keys use defaults; invalid edits leave the last working preferences active. **Reset…** restores the defaults.

- Windows: `%APPDATA%\VTX\settings.json`
- macOS: `~/Library/Application Support/VTX/settings.json`
- Linux: `$XDG_CONFIG_HOME/VTX/settings.json` (normally `~/.config/VTX/settings.json`)

```json
{
  "workbench.darkMode": false,
  "viewer.displayStyle": "original",
  "viewer.showEdges": true,
  "viewer.orthographic": false,
  "viewer.showViewCube": true,
  "viewer.background": "theme",
  "viewer.zUp": false,
  "measurement.snap": true,
  "measurement.inches": false,
  "navigation.rotateSpeed": null,
  "navigation.reverseWheel": null,
  "navigation.zoomAboutCenter": null,
  "files.autoReload": false,
  "files.rememberFiles": true,
  "files.cacheStepGeometry": true,
  "updates.autoCheck": true
}
```

Set `viewer.zUp` to `true` if new STEP, STL, 3MF, OBJ, PLY and IGES models should open with Z up. VTX 0.3.0 and earlier reject this key, so leave it out if you still use them. Background accepts `"theme"`, `"light"`, or `"dark"`. Navigation `null` uses the detected defaults. Override orbit speed with a number from 0.1 to 5, or the wheel and zoom options with `true` or `false`. File-specific state like hidden parts, annotations and cut position belongs to the review file, not global preferences.

### Local STEP cache

By default VTX caches converted geometry for STEP files of at least 1 MiB. Entries include mesh data, colors, part labels and analytic geometry. They are stored locally, not encrypted, and may remain after the source is moved or deleted. Clearing recent files **does not** delete cached geometry. To disable it for confidential models, uncheck **Settings → Cache large STEP models** before opening them, set `files.cacheStepGeometry` to `false`, or launch with `VTX_DISABLE_STEP_CACHE=1`. To delete existing entries, close the viewer and run `vtx --clear-step-cache` from the executable directory.

The cache uses `%LOCALAPPDATA%\VTX\step` on Windows, `~/Library/Caches/VTX/step` on macOS and `$XDG_CACHE_HOME/VTX/step` (normally `~/.cache/VTX/step`) on Linux. It retains up to 128 entries within a 1.5 GiB budget. The key includes source contents, version and cache schema. Damaged entries fall back to reimporting the source. The first write is asynchronous and may not finish if VTX exits immediately.

### Tabs and revision comparison

Open several files at once, drag them in, or pass multiple model paths to the executable. Imports run one at a time. Up to six documents remain in memory, each with its own camera, review and undo stack. The tab strip only appears with multiple files. **Ctrl+Tab** and **Ctrl+Shift+Tab** cycle tabs; **Ctrl+W** closes the current document. File watching follows the active tab.

Select **Compare** on the tab strip and choose another open model. **Side by side** synchronizes navigation, **Overlay** blends A and B, and **Difference** highlights rendered differences in orange, blue and purple. Match world origins or choose **Align centers**. Known units are converted; if units are unknown, both files are assumed to use the same units. Differences include shading, visibility and tessellation, not just geometric changes. **Esc** or **Back** restores the original inspection view.

### Analyze geometry

Open **⋯ → Check the model**. Choose an analysis and select **Run analysis**. These checks use the assembled triangle mesh, **including hidden geometry**, not a section cut. Return an exploded assembly to its assembled state first. For unitless models, set **Source units** in **Properties**. The viewer does not refit the camera unless you request it.

- **Geometry health:** checks boundary edges, duplicate or degenerate faces, inconsistent winding, non-manifold edges and vertices, disconnected shells and isolated bounding boxes. Choose a category to browse examples and zoom to a location. A bounded search also detects a subset of transverse self-crossings within each body. Shared-vertex, coplanar, grazing and numerically ambiguous cases can be missed. Incomplete counts are lower bounds. Import warnings and mesh defects are different: geometry missing on import cannot be tested.
- **Wall thickness:** casts inward rays on eligible closed, consistently wound single shells. Use **Pick wall** inside a face for a local reading. Values are distances along display triangle normals, not guaranteed minimum wall thicknesses. Rejected bodies and missed samples are reported separately. Use the minimum threshold to highlight samples below your chosen limit.
- **Clearance & interference:** runs on identifiable components. Select a part, enable **Start from part**, and optionally **Pick second part** to narrow the check. The whole-assembly check reports the smallest surface distance and flags pairs at or below the clearance threshold, surface contacts, detected crossings and possible enclosures. Isolate a pair to inspect it; **Show all** restores visibility. A zero gap alone does not prove an overlap. Crossing and enclosure classifications are conservative indicators, not penetration depth or a solid Boolean intersection. The inspector retains up to 512 flagged pairs.
- **Surface deviation:** open two revisions in different tabs, select the reference, and run. This measures unsigned nearest-surface distances in both directions, independently of the camera. Known units are converted; two unitless models are assumed to use the same units. The default compares model origins. **Align bounding-box centers** adds translation, not rotation or best-fit registration. Reference-to-current samples are drawn at the nearest point on the current mesh. This is distinct from **Compare**, which compares rendered images.

**Export CSV** saves values, positions, units and available diagnostics. Colored dots represent individual samples, not continuous surface coverage. Thickness and deviation use up to 4,096 deterministic samples total. Sampling may miss small changes. Results are for inspection, not manufacturing certification.

Analysis runs on a cancellable worker and reuses a spatial index for the active scope. Each snapshot is bounded to 1 million expanded triangles, 128 MiB of buffer readback, 8,192 sources and 65,536 placements. These are analysis limits, not file-opening limits. Select a smaller part or pair if a check exceeds its budget.

### Inspect and share a view

- **⋯ → Display** switches between original colors, monochrome, component colors and X-ray. Set the default for new documents with `viewer.displayStyle` (`original`, `monochrome`, `components`, `xray`).
- **⋯ → Saved views** captures a named orientation, projection, display style, section, explosion and hidden parts. **Save as** writes them to the review file. **Ctrl+Z** undoes inspection and review changes; **Ctrl+Y** or **Ctrl+Shift+Z** redoes them. History is per document, up to 64 edits.
- To add a note, right-click a face and choose **Note**, type, and press **Enter** (**Shift+Enter** starts a new line). Notes have numbered markers and colored callouts, and can be edited or resolved in **Share → Notes**. Use **Save as** there for editable reviews. **Share → Report with notes** exports the current viewport with numbered references, a notes legend and pinned measurements. PDF pages are rasterized, not searchable text.

- Right-click directly on a face for actions without snapping to a nearby edge.
- **F** fits the selected part, **I** isolates it, **H** hides it, and **T** toggles temporary transparency. **Shift+H** restores visibility and clears transparency overrides. **Esc** dismisses the menu or clears selection and tools.
- **N** looks straight at a picked face. The direction comes from the display triangle at the pick, so on curved surfaces it is approximate. Use the orientation cube's faces, edges and corners for standard directions, or drag to orbit.
- **Orientation:** if a model lies on its side, right-click a face and choose **Set as Top** or **Set as Front**. Right-click the cube, or open **⋯ → Orientation**, for **Y up**, **Z up**, **Use this view as Front** and **Reset orientation**. This turns the named views, not the geometry: coordinates and section axes stay the model's own. The choice is kept for the file's location in `orientations.json` (`%LOCALAPPDATA%\VTX` on Windows, `~/.local/state/VTX` elsewhere), identified by a hash rather than its name.
- **Four views** (**4**, or the button beside the cube) shows Top, 3D, Front and Right. The three flat views share one scale and stay aligned. Click a view's label to open it full size. Measure and note placement return to a single view.
- **Explode** separates whole assemblies first, then subassemblies, then parts. Use the step buttons to jump between them, or drag the slider; the zoom stays fixed while you drag, so press **F** to fit. Assemblies without named levels, and with 160 or more parts, spread out from their center.
- In **Share**, use **Copy image** (**Ctrl+Shift+C**) or **Save image** (**Ctrl+Shift+S**). The result uses the current camera and viewport resolution without tool panels or annotation overlays.
- **Recent files** in the file menu lists up to eight successfully opened local files. Hover for a full path or select **Clear history**. The list is stored locally and does not copy the models.

**Click anything** with no tool open to see what it is. A card shows the size of the hole, edge or flat face you clicked, then the part's name, overall size, quantity and assembly. Weight appears when the part is a closed solid with known units and up to 300,000 triangles; it assumes steel until you choose another material. **Ctrl-click** a second item for the distance between them, or the angle when they are not parallel. Two holes are measured between centers, with the edge-to-edge distance below. Exact STEP geometry is used where it can be matched; other values are marked **approximate**. Only the clicked part is analyzed, in the background. Plain-click empty space or press **Esc** to clear. Drawings keep the edge selection of the Measure tool, and left-drag still pans them.

**Measure** (**M**) opens a strip with three choices. **Auto** takes two clicks on holes, edges or faces, without holding Ctrl; anything already selected counts as the first. **Points** gives the distance between two points with X, Y and Z offsets, and **Angle** takes three points with the corner second. Points snap to endpoints, midpoints and circle centers near the pointer; turn this off with **Snap to geometry** in Settings. Two parallel faces are measured between their planes, which is not the minimum clearance between finite faces.

**STEP measurement sources:** The result indicates when a recognized line, arc, circle, cylindrical wall or trimmed plane matches original STEP data. Supported planar faces show net area and perimeter including holes after the first face pick. Cylindrical walls report their axis and rim-to-rim span, not inferred drill depth. Unsupported trims and ambiguous matches fall back to the display mesh or omit the property. Point picks and sampled gaps remain approximate even on STEP files. Analytic planar separation measures infinite planes; use **⋯ → Check the model → Clearance & interference** to check finite component meshes.

Use the pin on the card to keep a measurement on the model, up to 16. The pin in the Measure strip lists them to copy or remove. Pins save automatically on this computer (`%LOCALAPPDATA%\VTX\pins` on Windows) and return when the same file is reopened with unchanged path, size and modification time. Use **Share → Notes → Save as** to share pins in a review. Pinned dimensions are hidden if a section removes an endpoint or the explosion no longer matches.

**⋯ → Properties** reports overall or selected-component bounds. **Calculate** starts a background mesh analysis. Area is available for open meshes; volume, centroid and mass require a successful closed-mesh check. Set source units for unitless files, then choose a preset or custom density in g/cm³. Mass assumes a uniform material; the preset is not a detected material. Assemblies include hidden parts and count overlapping solids separately. Calculations are limited to 1 million expanded triangles and 128 MiB of buffer readback; self-intersections are not checked.

**Share → Bill of materials** copies or saves a CSV of the entire assembly. The quantity column groups matching leaf names, ignoring copy numbers such as "(2)"; it does not verify part numbers. STEP parts use the product names stored in the file. Unnamed components stay separate.

**Drawings** open a Measure panel instead, with edges, point distance, angle and diameter.

Feature recognition starts on a cancellable background worker after canvas interaction, or when Measure needs it. Opening does not wait for it. A screen-space cache is reused for hover, rebuilt after a view change, and validated with asynchronous GPU visibility queries. Pointer work is throttled and stops while idle or dragging. Recognized smooth noncircular curves remain whole selectable paths rather than individual tessellation segments. Circles are validated for planarity, radial fit and angular support; sparse, distorted or unrecognized geometry may not be selectable. Cylindrical wall recognition requires matching circular rims. Smooth tangent seams and curves split across appearance groups can be missed. SolidWorks and other tessellated formats report **approximate mesh geometry**, not exact native CAD/BREP dimensions. DXF circle/arc entities retain their source-defined geometry through supported uniform block transforms; ellipses remain curves, not circles.

SolidWorks/3MF reader coordinates are normalized to millimeters; glTF coordinates use meters. For unitless/unspecified formats, choose source units explicitly or keep results in model units. Displayed decimal places do not imply CAD manufacturing accuracy.

**Section** (**S**) cuts through what you last clicked: along a hole, or across a face. With nothing selected it cuts through the middle. Choose X, Y or Z, or **Face** to line the cut up with a face. Drag the handle in the viewport or the slider, hold **Shift** for finer control, or type a position; double-click the handle to recenter. The arrow in the strip has **Look straight at the cut**, fine steps, and two more shapes. Single cuts display hatched caps. **Slab** retains a specified thickness on the kept side. **Box** intersects the cut with adjustable XYZ limits. Both advanced modes are uncapped. These are visual operations; they don't modify the source geometry. **Esc** closes tools and clears the cut. The file menu → **File details** shows geometry statistics and import details. These controls appear only in the main window; the installed Explorer build remains separate.

The default view uses a pure white background, CAD shading, antialiased edge outlines, and closer initial framing. **E** toggles outlines, **B** switches between light and dark backgrounds, and **R** resets and fits the view. Edge/background choices carry over when opening another model. Outlines are derived from visible surface direction and depth, so planar tessellation diagonals remain hidden; these are display outlines, not selectable CAD edges. Tiny features and boundaries behind transparent layers may not all receive outlines.

STL, OBJ, PLY, glTF/GLB, FBX, STEP, 3MF, IFC/IFCZIP, and SolidWorks saved display meshes are included. IGES requires the separately built Open CASCADE extension; see [development setup](DEVELOPMENT.md#optional-iges-extension).

SolidWorks parts retain supported saved part, body, and face RGB colors and opacity. Assemblies retain their cached geometry and placements. Persistent surface references transfer matching body/face appearances from companion SLDPRT files; ambiguous matches are left unresolved. Component RGB/opacity overrides are supported for a uniquely identified saved display state and component context. Transparent surfaces use weighted blended rendering so intersecting surfaces do not depend on triangle order; this approximates transparency without refraction.

Modeled labels and logos retain supported imported-body appearances. For image decals, Explorer initially keeps the saved SolidWorks image at its original resolution; click the filename to switch to navigable geometry and back to saved appearances. Decals can be incomplete in 3D, and approximate decals do not replace the saved image cache. The no-thumbnail geometry fallback remains available. Its limited projection decoder uses embedded or sibling PNG/JPEG images; keep linked images beside the part.

Keep the parts beside the assembly; existing original local references are also checked. Network references are not followed. Multiple display-state selection, nested or ambiguous component overrides, some feature appearances, material textures, masked/mirrored/fitted or curved decals, and SolidWorks lighting/edge styling remain incomplete. Changing colors in SolidWorks requires saving the source files before reopening them in VTX.

## Command line

VTX can also inspect models without a window. See the [command line guide](CLI.md).
