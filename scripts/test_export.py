"""End-to-end GPU readback, conversion and re-import. Run with a VTX binary."""
import json
import math
from pathlib import Path
import subprocess
import sys
import tempfile


def run(*args, ok=True):
    call = subprocess.run([sys.argv[1], *args], capture_output=True, text=True, timeout=180)
    assert call.stdout, call.stderr
    report = json.loads(call.stdout)
    assert report['ok'] == ok and call.returncode == int(not ok), (args, report)
    return report


def check(root, src):
    original = run('info', src)
    for ext in 'stl obj ply glb gltf fbx 3mf dxf ifc ifczip step iges'.split():
        dest = root / ('converted.' + ext)
        result = run('export', src, '-o', dest)
        assert result['triangles'] == original['triangles']
        if ext == 'iges':  # Requires the optional CAD extension to reopen.
            assert dest.read_bytes().splitlines()[-1][72:73] == b'T'
            continue
        info = run('info', dest)
        print(ext, info['size'], info['triangles'], info['unit'], flush=True)
        assert info['triangles'] == original['triangles'], info
        assert all(math.isclose(a, b, abs_tol=0.001, rel_tol=1e-5)
                   for a, b in zip(original['size'], info['size'])), info
        back = root / (ext + '-again.3mf')
        run('export', dest, '-o', back)
        restored = run('info', back)
        assert restored['triangles'] == original['triangles']
        assert all(math.isclose(a, b, abs_tol=0.001, rel_tol=1e-5)
                   for a, b in zip(original['size'], restored['size'])), restored
    run('export', src, '-o', src, ok=False)
    run('export', src, '-o', root / 'unsupported.sldprt', ok=False)
    drawing = root / 'line.dxf'
    drawing.write_text('0\nSECTION\n2\nENTITIES\n0\nLINE\n8\n0\n10\n0\n20\n0\n11\n10\n21\n20\n0\nENDSEC\n0\nEOF\n')
    out = root / 'line-output.dxf'
    run('export', drawing, '-o', out, '--input-unit', 'in')
    assert run('info', out)['size'] == [254., 508., 0.]
    run('export', drawing, '-o', root / 'empty.stl', ok=False)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        src = root / 'tetra.obj'
        src.write_text('v 0 0 0\nv 10 0 0\nv 0 35 0\nv 0 0 50\nf 1 3 2\nf 1 2 4\nf 2 3 4\nf 3 1 4\n')
        check(root, src)
