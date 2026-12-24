# Build and develop VTX

For a ready-to-run app, use the [downloads](https://github.com/vineetpadia/vtx/releases/latest).

## Desktop app

Install stable Rust and the platform's C/C++ toolchain. On Windows, use Visual Studio Build Tools with **Desktop development with C++** and the MSVC Rust toolchain. On Mac, install the Xcode Command Line Tools. On Ubuntu, install `build-essential`, `pkg-config`, `libxkbcommon-dev`, `libwayland-dev`, and `libvulkan-dev`.

```sh
cargo build --manifest-path native/Cargo.toml --locked --release -p triangulate --features parallel,desktop --example vtx
./native/target/release/examples/vtx /path/to/model.step
```

Windows executable: `native\target\release\examples\vtx.exe`.

The standard `parallel,desktop` build above includes developer probes. Packaging workflows use `parallel,packaged-desktop`, omitting `--ui-check` and `--bench-stability` while retaining `--check`, `--bench-open`, file previews and updater checks. No binary or version tag is published by the desktop regression workflow.

### Desktop regression checks

From the repository root on Windows, after the developer release build:

```powershell
python scripts/test_desktop_regressions.py --require-pil --work "$env:TEMP\vtx-checks"
$env:VTX_TAB_STRESS = '1'
cargo test --manifest-path native/Cargo.toml --locked --release -p triangulate --features parallel,desktop --example vtx desktop::workspace_test::independent_document_tabs -- --ignored --exact --nocapture
Remove-Item Env:VTX_TAB_STRESS
```

The first command requires Pillow for image comparisons. Add `--before PATH_TO_PREVIOUS_DEVELOPER_BUILD --budget-pct 25` for an optional timing budget. The second command exercises 100 open, switch and close cycles on an invisible GPU window and reports process private memory, not VRAM. Without `VTX_TAB_STRESS`, the ignored test checks tab isolation, compare modes, undo and hot session restoration instead.

Use `vtx --ui-check ASSEMBLY.step OUTPUT.png culling` to compare a zoomed render and pick with and without frustum rejection. `feature-cache` checks isolation, explode and restored feature identity. Both require a suitable assembly. Bump the `VTX-STEP-` codec tag in `step_cache.rs` when import semantics or binary layout change.

Run `STEPFLASH_PROFILE=1 vtx --check ASSEMBLY.step output.png` twice to compare a STEP cache miss and hit (use a fresh absolute `XDG_CACHE_HOME` on Linux). `--check` waits for the background writer **after** timing the first frame. `lookup_ms` includes the BLAKE3 source key (`key_hash_ms`) and, on a hit, decoding and checksum verification (`read_hash_ms`). `write_hash_ms` measures the background checksum. `VTX_DISABLE_STEP_CACHE=1` bypasses both reads and writes. `merge_worker_ms` sums parallel mesh combines, not wall time. `torus_triangles` counts emitted triangles including repeated placements; neither phase runs on a hit. `gpu_upload_ms` measures CPU-side buffer preparation and staging, not GPU completion.

VTX uses Metal on Mac, Vulkan on Linux, and Vulkan with a Direct3D 12 fallback on Windows. `WGPU_BACKEND=dx12` selects Direct3D 12 on Windows. For GPU checks and diagnostic timings, use `vtx --check MODEL [SCREENSHOT.png]`.

## Release packages

The [Desktop releases workflow](../.github/workflows/release.yml) builds Windows x64, Linux x64, Mac Apple silicon, and Mac Intel packages. Update `VERSION` and the release notes, then push a matching version tag (for example `v0.2.0`), or run the workflow with a new version. `VTX_VERSION` embeds that exact version into the binary. It publishes archives, checksums, a Windows installer and the `releases.win.json`/full-package update feed after all four builds succeed. Publishing newer code under an existing version is rejected if its tag points to a different commit.

Windows uses Velopack 1.2.161. The pipeline runs Rust tests and `scripts/test_windows_updates.py`, which upgrades an isolated portable test edition, checks its new payload/rollback copy, and rejects a corrupt package. The real user's app registrations are excluded from the test edition. Install .NET SDK 8 and `dotnet tool install vpk --version 1.2.161` for local packaging; end users do not need .NET. Pass `--vpk PATH_TO_VPK` to `scripts/package_release.py` to generate the installer/feed alongside the manual ZIP.

Updates default to public `vineetpadia/vtx` releases, with no GitHub CLI, login, or token required. `VTX_UPDATE_REPO` and `VTX_UPDATE_PRIVATE` are build-time settings for an explicitly configured alternate download repository. Setting `VTX_UPDATE_PRIVATE=true` enables authentication through the user's existing standard Windows GitHub CLI keyring login. Tokens are never compiled into artifacts or passed on command lines.

`vtx --update-smoke LOCAL_FEED [--apply]` is an explicit Windows lifecycle diagnostic; `--update-smoke --github` checks the compiled GitHub source with the same authentication/download code. Tests must use isolated roots and packages. Automatic checks start only after first presentation and apply only on graceful exit of the last instance of that exact main executable. The independent Explorer worker is excluded. Fast installer hooks register Open-with commands and restore only their owned values on uninstall, without writing extension defaults, UserChoice or preview-handler registration.

Windows builds include the C runtime statically. Mac builds are app bundles with an ad hoc signature; distribution signing and notarization require an Apple Developer identity. Linux builds use Ubuntu 22.04 as their base. Packages include third-party notices and dependency license files. The release workflow's packaging helper is `scripts/package_release.py`.

## Browser viewer

The optional browser viewer uses a local Python 3.10+ server and WebGL2:

```sh
cargo build --manifest-path native/Cargo.toml --locked --release -p triangulate --features parallel --example compare
python server.py
```

Open <http://127.0.0.1:8765>. For Open CASCADE mode, install `cadquery-ocp==7.7.2` and run `python server.py --occt`.

## Benchmarks and model corpus

See the [full measurements and geometry checks](BENCHMARKS.md), [public model corpus](BENCHMARKS.md#public-benchmark-models), and [download manifest](../benchmark_models.json). Model downloads require Python 3.11+:

```sh
python fetch_benchmark_models.py
python fetch_benchmark_models.py pine-tree-fbx voron-step a-beautiful-game rungholt
```

On Windows with the `x86_64-pc-windows-gnullvm` Rust toolchain, install its `rust-mingw` component, use `RUSTFLAGS=-C linker=rust-lld`, and keep that toolchain's `libunwind.dll` beside the executable or on PATH. Official Windows packages use MSVC.
