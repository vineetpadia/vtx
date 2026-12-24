"""Native Windows input probe for the VTX section workflow (no mocked egui events)."""
import argparse
import ctypes
import json
import time
from pathlib import Path
from ctypes import wintypes
from PIL import ImageGrab

u = ctypes.windll.user32
u.SetProcessDPIAware()
u.GetForegroundWindow.restype = wintypes.HWND
u.SetForegroundWindow.argtypes = [wintypes.HWND]
u.GetClientRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
u.ClientToScreen.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.POINT)]
u.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
u.BringWindowToTop.argtypes = [wintypes.HWND]
u.ShowWindow.argtypes = [wintypes.HWND, ctypes.c_int]
u.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]

def window(pid):
    found = []
    callback = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    @callback
    def visit(hwnd, _):
        owner = wintypes.DWORD()
        u.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value == pid and u.IsWindowVisible(hwnd):
            found.append(hwnd)
        return True
    u.EnumWindows(visit, 0)
    if not found:
        raise RuntimeError('No visible VTX window for pid {}'.format(pid))
    return found[0]

def move(hwnd, x, y):
    point = wintypes.POINT(x, y)
    u.ClientToScreen(hwnd, ctypes.byref(point))
    u.SetCursorPos(point.x, point.y)
    time.sleep(0.15)

def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--session', required=True, type=Path)
    p.add_argument('--action', choices=['snapshot', 'click', 'press', 'drag', 'close'], default='snapshot')
    p.add_argument('--at', nargs=2, type=int)
    p.add_argument('--to', nargs=2, type=int)
    p.add_argument('--key', default='S')
    p.add_argument('--shift', action='store_true')
    p.add_argument('--output', type=Path)
    args = p.parse_args()
    pid = int(Path(str(args.session) + '.ready').read_text())
    hwnd = window(pid)
    if args.action == 'close':
        state = json.loads(args.session.read_text())
        notes = state.get('annotations') or {}
        if notes.get('dirty') or ((notes.get('draft') or {}).get('text') or '').strip():
            raise RuntimeError('Refusing to close a window with unsaved annotation text')
        u.PostMessageW(hwnd, 0x0010, 0, 0)
        print('Close requested for test window {}'.format(pid))
        return
    u.ShowWindow(hwnd, 9)
    u.SetForegroundWindow(hwnd)
    time.sleep(0.3)
    if (args.action == 'press' or args.shift) and u.GetForegroundWindow() != hwnd:
        u.BringWindowToTop(hwnd)
        u.SetForegroundWindow(hwnd)
        time.sleep(0.3)
        if u.GetForegroundWindow() != hwnd:
            raise RuntimeError('Windows refused keyboard focus. Activate the test window before retrying.')
    if args.shift:
        u.keybd_event(0x10, 0, 0, 0)
        time.sleep(0.15)
    try:
        if args.action == 'press':
            key = ord(args.key.upper())
            u.keybd_event(key, 0, 0, 0)
            time.sleep(0.05)
            u.keybd_event(key, 0, 2, 0)
        elif args.action in ['click', 'drag']:
            move(hwnd, *args.at)
            u.mouse_event(2, 0, 0, 0, 0)
            time.sleep(0.1)
            if args.action == 'drag':
                for step in range(1, 21):
                    x = args.at[0] + (args.to[0] - args.at[0]) * step // 20
                    y = args.at[1] + (args.to[1] - args.at[1]) * step // 20
                    move(hwnd, x, y)
            u.mouse_event(4, 0, 0, 0, 0)
    finally:
        if args.shift:
            u.keybd_event(0x10, 0, 2, 0)
    time.sleep(0.8)
    rect = wintypes.RECT()
    u.GetClientRect(hwnd, ctypes.byref(rect))
    origin = wintypes.POINT()
    u.ClientToScreen(hwnd, ctypes.byref(origin))
    if args.output:
        ImageGrab.grab(bbox=(origin.x, origin.y, origin.x + rect.right, origin.y + rect.bottom)).save(args.output)
    print(json.dumps({'pid': pid, 'client': [rect.right, rect.bottom], 'session': json.loads(args.session.read_text())}, indent=2))

if __name__ == '__main__':
    main()
