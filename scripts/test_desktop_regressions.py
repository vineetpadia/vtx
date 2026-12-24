"""Local Windows GPU regression probes; no windows, input synthesis or desktop capture.

    python scripts/test_desktop_regressions.py --work out
    python scripts/test_desktop_regressions.py --before path/to/old/vtx.exe --budget-pct 25
    python scripts/test_desktop_regressions.py --vpk path/to/vpk.exe

Use matching release builds and the same GPU/backend for timing comparisons.
Pillow enables pixel comparisons; --require-pil turns a missing install into an error.
"""
import argparse
from functools import partial
import json
import math
import os
from pathlib import Path
import re
from statistics import median
import struct
import subprocess
import sys
import tempfile

try:
    from PIL import Image, ImageChops
except ModuleNotFoundError as exc:
    if exc.name != 'PIL':
        raise
    Image = None

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_BINARY = ROOT / 'native/target/release/examples/vtx.exe'


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def fixtures(work):
    # Same asymmetric box in two independent importers. Use explicit triangles.
    vertices = [(0, 0, 0), (5, 0, 0), (5, 3, 0), (0, 3, 0),
                (0, 0, 2), (5, 0, 2), (5, 3, 2), (0, 3, 2)]
    sides = [(0, 3, 2, 1), (4, 5, 6, 7), (0, 1, 5, 4),
             (1, 2, 6, 5), (2, 3, 7, 6), (3, 0, 4, 7)]
    faces = [tri for a, b, c, d in sides for tri in [(a, b, c), (a, c, d)]]
    obj, stl = work / 'test box.obj', work / 'test box.stl'
    obj.write_text(''.join('v %d %d %d\n' % v for v in vertices) + ''.join(
        f'f {a+1} {b+1} {c+1}\n' for a, b, c in faces), encoding='ascii')
    with stl.open('wb') as out:
        out.write(struct.pack('<80sI', b'box', len(faces)))
        for face in faces:
            xyz = [value for i in face for value in vertices[i]]
            out.write(struct.pack('<12x9fH', *xyz, 0))
    return stl, obj


def isolated_env(work):
    env = os.environ.copy()
    for key in ('APPDATA', 'LOCALAPPDATA', 'TEMP', 'TMP'):
        directory = work / key
        directory.mkdir()
        env[key] = str(directory)
    for key in ('VTX_BENCH_DUMP', 'VTX_FRAME_TRACE', 'VTX_VIEW_STYLE', 'PYTHONOPTIMIZE'):
        env.pop(key, None)
    return env


def run(env, binary, *args, reject=None, timeout=120):
    cmd = [str(binary), *map(str, args)]
    print('+', subprocess.list2cmdline(cmd), flush=True)
    result = subprocess.run(cmd, cwd=Path(env['APPDATA']).parent, env=env,
                            capture_output=True, text=True, encoding='utf-8',
                            errors='replace', timeout=timeout)
    log = result.stdout + result.stderr
    # A panic, driver failure or access violation is NOT successful rejection.
    require(result.returncode == (1 if reject else 0) and 'panicked at' not in log
            and (not reject or reject in log), f'exit {result.returncode}: {log}')
    return result.stdout.strip()


def png(path, size):
    with path.open('rb') as file:
        header = file.read(24)
    require(header[:8] == b'\x89PNG\r\n\x1a\n' and header[12:16] == b'IHDR'
            and header[16:] == struct.pack('>II', *size), f'Invalid PNG or dimensions: {path}')
    if Image:
        with Image.open(path) as source:
            rgb = source.convert('RGB')
        require(any(lo != hi for lo, hi in rgb.getextrema()), f'Uniform render: {path}')
        return rgb


def stationary(clean, panel, mode):
    # Exclude inspector, toolbar, status and view cube. Ensure the panel actually
    # opened and the comparison contains geometry, not two empty backgrounds.
    w, h = clean.size
    area = (360, 180, w - 180, h - 80)
    diff = ImageChops.difference(clean, panel)
    require(diff.crop((0, 100, 280, h - 80)).getbbox(), f'{mode}: inspector missing')
    require(any(hi - lo > 10 for lo, hi in clean.crop(area).getextrema()),
            f'{mode}: empty comparison region')
    bounds = diff.crop(area).getbbox()
    require(not bounds, f'{mode}: stationary viewport changed in {area}, relative bounds {bounds}')


def smoke(env, binary, work, models):
    probe = partial(run, env, binary)
    version = probe('--version')
    require(re.fullmatch(r'VTX \d+\.\d+\.\d+', version), f'Unexpected version: {version}')
    types = probe('--open-with-types').splitlines()
    require({'.stl', '.obj', '.step', '.stp'} <= set(types) and len(set(types)) == len(types), types)
    for model in models:
        output = model.with_suffix(model.suffix + '.png')
        text = probe('--check', model, output)
        fields = dict(re.findall(r'(\w+)=(\S+)', text))
        require(fields.get('triangles') == '12' and fields.get('issues') == '0'
                and 0 < int(fields['pixels']) < 768 * 512, text)
        png(output, (768, 512))

    for name, error in [('broken.stl', 'Malformed ASCII STL'),
                        ('broken.unknown', 'Unsupported desktop model format')]:
        bad = work / name
        bad.write_bytes(b'solid incomplete\nfacet normal 0 0 1\n')
        output = bad.with_suffix('.png')
        probe('--check', bad, output, reject=error)
        require(not output.exists(), f'Unexpected output for {bad}')

    # Ui::headless uses preview settings, not Store::load. Exercise both themes
    # and verify offscreen checks never rewrite a user's settings (even invalid).
    settings = Path(env['APPDATA']) / 'VTX/settings.json'
    settings.parent.mkdir(exist_ok=True)
    for prefix, size in [('', (1280, 832)), ('wide-', (3440, 1400))]:
        content = b'{invalid' if prefix else b'{"updates.autoCheck":false,"viewer.showEdges":true}'
        settings.write_bytes(content)
        images = {}
        modes = ['clean', 'settings'] if prefix else [
            'clean', 'settings', 'settings-dark', 'analyze', 'measure', 'section-box']
        for mode in modes:
            path = work / f'{prefix}{mode}.png'
            text = probe('--ui-check', models[0], path, prefix + mode)
            require(f'ui_mode={mode} ' in text, text)
            if mode in ('measure', 'section-box'):
                require('gpu_picks=2 ' in text, text)
            images[mode] = png(path, size)
            if Image and mode in ('settings', 'analyze'):
                stationary(images['clean'], images[mode], prefix + mode)
        if Image and not prefix:
            diff = ImageChops.difference(images['settings'], images['settings-dark'])
            require(diff.crop((0, 100, 280, 700)).getbbox(), 'Settings themes identical')
        require(settings.read_bytes() == content, 'Offscreen UI rewrote settings')
    settings.unlink()


def benchmark(env, binary, models):
    # Discard the first pair to exclude lazy pipeline creation from warm opens.
    paths = models * 6
    rows = [json.loads(line) for line in run(env, binary, '--bench-open', *paths).splitlines()]
    require('renderer_init_ms' in rows[0] and len(rows) == len(paths) + 1, rows)
    for path, row in zip(paths, rows[1:]):
        require(row['file'] == path.name and row['triangles'] == 12 and row['issues'] == 0, row)
    warm = rows[1 + len(models):]
    metrics = {f'{model.suffix[1:]}_{key}': median(row[key] for row in warm if row['file'] == model.name)
               for model in models for key in ('ready_ms', 'gpu_frame_ms')}
    results = run(env, binary, '--bench-stability', models[0]).splitlines()
    frame = json.loads(results[-1])
    require(frame['frames'] == 120 and frame['triangles'] == 12, frame)
    metrics.update({key: frame[key] for key in ('median_ms', 'p95_ms')})
    require(all(math.isfinite(v) and v > 0 for v in metrics.values()), metrics)
    print(binary, json.dumps(metrics))
    return metrics


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--binary', type=Path, default=DEFAULT_BINARY)
    parser.add_argument('--work', type=Path, help='retain artifacts in a new subdirectory here')
    parser.add_argument('--require-pil', action='store_true')
    parser.add_argument('--before', type=Path, help='compare warm open and steady frame times to this executable')
    parser.add_argument('--budget-pct', type=float, default=25, help='allowed slowdown with --before (default 25%%)')
    parser.add_argument('--vpk', type=Path, help='also run the isolated local feed upgrade/rollback checks')
    args = parser.parse_args()
    if os.name != 'nt':
        parser.error('Run on Windows with a GPU and prebuilt vtx.exe')
    for path in (args.binary, args.before, args.vpk):
        if path and not path.is_file():
            parser.error(f'File not found: {path}')
    if not math.isfinite(args.budget_pct) or args.budget_pct < 0:
        parser.error('Expected a finite nonnegative budget')
    if not Image:
        if args.require_pil:
            parser.error('Pillow required for image comparison')
        print('SKIP: no Pillow; checking PNG dimensions but not viewport/theme pixels')
    if args.work:
        args.work.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='vtx-') as tmp:
        work = Path(tempfile.mkdtemp(prefix='vtx-', dir=args.work) if args.work else tmp).resolve()
        print('Work:', work)
        binary = args.binary.resolve()
        env = isolated_env(work)
        models = fixtures(work)
        smoke(env, binary, work, models)
        if args.before:
            before = benchmark(env, args.before.resolve(), models)
            after = benchmark(env, binary, models)
            over = [k for k in before if after[k] > before[k] * (1 + args.budget_pct / 100)]
            require(not over, f'Above +{args.budget_pct}% timing budget: {over}')
        if args.vpk:
            print(run(env, sys.executable, ROOT / 'scripts/test_windows_updates.py',
                      '--binary', binary, '--vpk', args.vpk.resolve(), '--work', work, timeout=1000))
    print('Desktop regressions passed')


if __name__ == '__main__':
    main()
