"""Exercise last-window close and risk decisions on a dedicated Xvfb display."""
import ctypes
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import uuid


def eventually(check, timeout=60):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(.1)
    raise TimeoutError(f"Timed out during {check.__name__}")


def event(name, down):
    symbol = xlib.XStringToKeysym(name.encode())
    code = xlib.XKeysymToKeycode(display, ctypes.c_ulong(symbol))
    assert code
    xtest.XTestFakeKeyEvent(display, code, int(down), 0)
    xlib.XFlush(display)
    time.sleep(.08)


def press(key):
    event(key, True)
    event(key, False)


def shortcut(modifier, key):
    event(modifier, True)
    press(key)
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


def check_review(binary, work, language, missing, damaged):
    # Restore fixed paper so the first sheet has an informational difference
    # and the second has both an ignored declaration and a missing barcode.
    state = work / "profile"
    workspace = state / "workspace"
    workspace.mkdir(parents=True)
    (state / "desktop.json").write_text(json.dumps(dict(language=language, automatic_updates=False)))
    cli = [str(binary / "labelize-printer-daemon"), "--data-dir", str(state)]
    settings = json.loads(subprocess.check_output([*cli, "settings"], timeout=15))
    settings.update(output_dir=str(work / "files"), format="png", dpmm=8, width_mm=60., height_mm=40.,
                    job_policy=dict(paper="fixed", clock_unix_ms=None), autostart=False)
    data = b"N\nq640\nQ320,24\nLO10,10,80,24\nP1\n"
    if missing:
        data += (b"N\nQ" + b"a" * 120 +
                 b',24\nQ320,24\nLO10,10,80,24\nB520,30,0,1,2,2,50,N,"A123"\nP1\n')
    if damaged:
        data += b'N\nq480\nQ320,24\nB60,60,0,1,2,4,40,N,"ABC123"\nLO80,60,20,20\nP1\n'
    source = work / "review.epl"
    source.write_bytes(data)
    fingerprint = hashlib.sha256(data).hexdigest()
    (workspace / f"{fingerprint}.bin").write_bytes(data)
    tab = dict(id=str(uuid.uuid4()), file=str(source), fingerprint=fingerprint, kind="epl", design=None,
               source_blob=fingerprint, fields=[], options=settings, dirty=False, revision=1,
               selected=None, page=0, zoom=None, source_mode=False)
    encoded = json.dumps(tab).encode()
    key = hashlib.sha256(encoded).hexdigest()
    (workspace / f"{key}.json").write_bytes(encoded)
    manifest = dict(version=1, recent=[str(source)], tabs=[key], active=tab["id"])
    (workspace / "workspace.json").write_text(json.dumps(manifest))
    environment = dict(os.environ, LABELIZE_PRINTER_HOME=str(state))
    desktop = subprocess.Popen([str(binary / "labelize-printer"), str(source)], env=environment)
    try:
        def preview():
            assert desktop.poll() is None
            return list(state.glob("previews/*/analysis.json"))

        manifest = json.loads(eventually(preview)[0].read_bytes())
        assert manifest["pages"][0]["summary"]["info"] == 1
        assert manifest["summary"]["outside_barcodes"] == int(missing)
        assert manifest["version"] == 4 and manifest["quality"]["damaged_barcodes"] == int(damaged)
        if damaged:
            hit, = manifest["quality"]["pages"][-1]["findings"]
            assert hit["code"] == "barcode.occluded" and hit["changed_dots"] > 0
        time.sleep(1)
        shortcut("Control_L", "e")
        if missing or damaged:
            # Exercise the scrollable report and cancel before admission.
            time.sleep(4)
            press("Tab")
            press("End")
            press("Escape")
            time.sleep(1)
            assert not json.loads(subprocess.check_output([*cli, "history"], timeout=15))["jobs"]
            assert not Path(settings["output_dir"]).exists()
            shortcut("Control_L", "e")
            time.sleep(4)
            press("Return")

        def saved():
            jobs = json.loads(subprocess.check_output([*cli, "history"], timeout=15))["jobs"]
            assert len(jobs) <= 1
            if jobs:
                assert jobs[0]["state"] not in ("held", "failed", "cancelled"), jobs[0]
                return jobs[0] if jobs[0]["state"] == "saved" else None

        job = eventually(saved)
        expected = {
            (False, False): "no_warnings", (True, False): "missing_barcodes",
            (False, True): "damaged_barcodes", (True, True): "missing_and_damaged_barcodes",
        }[missing, damaged]
        assert job["lifecycle"]["confirmation"]["consent"] == expected
        assert job["page_count"] == len(job["output_files"]) == 1 + int(missing) + int(damaged)
        images = [Path(file).read_bytes() for file in job["output_files"]]
        assert all(image.startswith(b"\x89PNG") for image in images)
        if missing:
            assert images[0] == images[1]
        if damaged:
            assert images[0] != images[-1]
            report = json.loads(subprocess.check_output([*cli, "job", job["id"], "--report"], timeout=15))
            assert report["report_id"] == job["lifecycle"]["confirmation"]["report_id"]
            assert report["quality"] == manifest["quality"]
        assert source.read_bytes() == data
        print("PASS", language, expected, "one delivery of", len(images), "page(s)")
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

    for language in ("zh-CN", "en"):
        for missing, damaged in ((False, False), (True, False), (False, True), (True, True)):
            with tempfile.TemporaryDirectory() as folder:
                check_review(Path(sys.argv[1]).resolve(), Path(folder), language, missing, damaged)
