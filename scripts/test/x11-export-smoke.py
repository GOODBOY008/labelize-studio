"""Exercise a last-window close on the disposable Xvfb display in Linux CI."""
import ctypes
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time


def eventually(check, timeout=60):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(.1)
    raise TimeoutError(f"Timed out during {check.__name__}")


def shortcut(modifier, key):
    def event(name, down):
        symbol = xlib.XStringToKeysym(name.encode())
        code = xlib.XKeysymToKeycode(display, ctypes.c_ulong(symbol))
        assert code
        xtest.XTestFakeKeyEvent(display, code, int(down), 0)
        xlib.XFlush(display)
        time.sleep(.08)

    event(modifier, True)
    event(key, True)
    event(key, False)
    event(modifier, False)


def check_export(binary, work):
    data = work / "profile"
    data.mkdir()
    (data / "desktop.json").write_text('{"automatic_updates":false}')
    environment = dict(os.environ, LABELIZE_PRINTER_HOME=str(data))
    cli = [str(binary / "labelize-printer-daemon"), "--data-dir", str(data)]
    source = work / "twenty.zpl"
    source.write_bytes(b"^XA^PW800^LL480^FO40,40^A0N,28,28^FDInventory^FS^PQ20^XZ")
    settings = json.loads(subprocess.check_output([*cli, "settings"]))
    settings.update(output_dir=str(work / "files"), format="pdf", autostart=False)
    config = work / "settings.json"
    config.write_text(json.dumps(settings))
    subprocess.run([*cli, "settings", "--file", str(config)], capture_output=True, check=True)
    desktop = subprocess.Popen([str(binary / "labelize-printer"), str(source)], env=environment)
    try:
        def preview():
            assert desktop.poll() is None
            return list(data.glob("previews/*/pages.json"))

        manifest = eventually(preview)[0]
        assert len(json.loads(manifest.read_bytes())) == 20
        assert subprocess.run([*cli, "status"], capture_output=True).returncode != 0
        shortcut("Control_L", "e")

        def accepted():
            jobs = json.loads(subprocess.check_output([*cli, "history"], timeout=15))["jobs"]
            return jobs[0] if jobs and jobs[0]["transport_complete"] else None

        job = eventually(accepted)
        # The desktop must receive the acknowledgement before a close is allowed.
        time.sleep(.6)
        shortcut("Alt_L", "F4")
        assert desktop.wait(timeout=15) == 0

        def saved():
            current = json.loads(subprocess.check_output([*cli, "job", job["id"]], timeout=10))
            assert current["state"] not in ("held", "failed", "cancelled"), current
            return current if current["state"] == "saved" else None

        result = eventually(saved)
        assert result["page_count"] == 20 and result["attempts"] == 1
        output, = result["output_files"]
        assert Path(output).read_bytes().startswith(b"%PDF-")
        eventually(lambda: subprocess.run([*cli, "status"], capture_output=True, timeout=5).returncode != 0)
        print("PASS clean X11 close, one 20-page PDF and automatic runner shutdown")
    finally:
        if desktop.poll() is None:
            desktop.terminate()
            desktop.wait(timeout=10)
        subprocess.run([*cli, "stop"], capture_output=True, timeout=5)


if __name__ == "__main__":
    if os.environ.get("DISPLAY") != os.environ.get("STUDIO_TEST_XVFB") or not os.environ.get("DISPLAY"):
        raise RuntimeError("Run through linux-desktop-smoke.sh on its dedicated Xvfb display")
    xlib = ctypes.CDLL("libX11.so.6")
    xtest = ctypes.CDLL("libXtst.so.6")
    xlib.XOpenDisplay.restype = ctypes.c_void_p
    xlib.XKeysymToKeycode.restype = ctypes.c_ubyte
    xlib.XStringToKeysym.restype = ctypes.c_ulong
    display = ctypes.c_void_p(xlib.XOpenDisplay(None))
    assert display.value
    with tempfile.TemporaryDirectory() as folder:
        check_export(Path(sys.argv[1]).resolve(), Path(folder))
