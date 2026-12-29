#!/usr/bin/env python3
"""Run two Studio host/engine pairs against independently specified page and scan expectations.

Requires Pillow, pypdfium2 and zxing-cpp. No system printer or service registration.
"""
import argparse
import hashlib
import json
from pathlib import Path
import runpy
import tempfile

from PIL import Image
import pypdfium2 as pdf
import zxingcpp

Host = runpy.run_path(str(Path(__file__).with_name("diagnostics-contract.py")))["Host"]
VALUE = b"344566700123456789012345678901234567890123456789"
TEXT = b"^FO60,220^A0N,42,42^FDVisible text^FS"
FIELD = b"^FO30,30^B7N,5,2,3,3,Y^FD" + VALUE + b"^FS"
AUTO = FIELD.replace(b",3,3,Y", b",,,Y")


def label(content, copies=b""):
    return b"^XA^BY2,3,84" + content + copies + b"^XZ"


def samples():
    plain, good, empty = label(TEXT), label(AUTO + TEXT), label(FIELD)
    # For successful output each number is the expected count on that page.
    # For rejected jobs each number is a missing one-based page number.
    return [
        ("plain", plain, "saved", [0]),
        ("automatic", good, "saved", [1]),
        ("visible", label(FIELD + TEXT), "capacity", [1]),
        ("larger", label(FIELD + TEXT).replace(b"^XA", b"^XA^PW640^LL320"), "capacity", [1]),
        ("outside", label(b"^FO620,20^BCN,76,N,N,N^FDABC^FS" + TEXT), "held", [1]),
        ("only", empty, "failed", [1]),
        ("first", empty + plain, "failed", [1]),
        ("last", plain + empty, "failed", [2]),
        ("middle", plain + empty + good, "failed", [2]),
        ("control", plain + label(AUTO) + good, "saved", [0, 1, 1]),
        ("two-lost", plain + label(FIELD, b"^PQ2") + good, "failed", [2, 3]),
        ("two-found", plain + label(AUTO, b"^PQ2") + good, "saved", [0, 1, 1, 1]),
    ]


def decode(image):
    pixels = image.convert("L")
    assert pixels.size == (480, 320)
    symbols = zxingcpp.read_barcodes(pixels)
    assert all(code.format.name == "PDF417" and code.bytes == VALUE for code in symbols)
    return len(symbols), hashlib.sha256(pixels.tobytes()).hexdigest()


def output_pages(files):
    for name in files:
        if Path(name).suffix == ".pdf":
            with pdf.PdfDocument(name) as document:
                for index in range(len(document)):
                    page = document[index]
                    try:
                        yield decode(page.render(scale=203.2 / 72).to_pil())
                    finally:
                        page.close()
        else:
            with Image.open(name) as image:
                yield decode(image)


def verify(host, current, mode, fmt):
    assert ("job_diagnostics_v3" in host.identity["capabilities"]) == current
    assert ("job_diagnostics_v4" in host.identity["capabilities"]) == current
    assert "job_diagnostics_v2" in host.identity["capabilities"]
    host.config.update(render_mode=mode, format=fmt)
    config = host.base / "settings.json"
    config.write_text(json.dumps(host.config), encoding="utf8")
    host.read("settings", "--file", config)
    target = Path(host.config["output_dir"])
    results = []
    for name, data, category, expected in samples():
        before = set(target.iterdir())
        state = ("held" if current else "failed") if category == "capacity" else category
        job = host.deliver(name, data, state, language="zpl")
        assert job["engine"] == host.identity
        if state != "saved":
            assert set(target.iterdir()) == before and not job["output_files"]
        if state == "failed":
            assert "PDF417" in job["error"] and VALUE.decode() not in job["error"]
            if current:
                rejection = host.read("job", job["id"], "--report")
                failure = rejection["failure"]
                assert rejection["status"] == "rejected" and failure["code"] == "job.page_loss"
                assert failure["integrity"]["missing_pages"] == expected
                if name == "two-lost":
                    assert failure["bytes"] == {"start": 72, "end": 140}
                    assert failure["integrity"]["expected_pages"] == 4
        else:
            report = host.read("job", job["id"], "--report")
            assert report["version"] == (4 if current else 2)
            assert report["summary"]["outside_barcodes"] == int(category == "held")
            if current:
                facts = report["integrity"]
                assert facts["actual_pages"] == facts["expected_pages"] == len(expected)
                assert facts["missing_barcodes"] == int(state == "held")
                assert facts["capacity_fields"] == int(category == "capacity")
                if category == "capacity":
                    assert report["summary"]["info"] == 0 and facts["pages"][0]["remaining_ink"]
            if state == "held":
                assert job["lifecycle"]["hold"] == "approval"
                assert host.run("approve", job["id"], "--revision", str(job["lifecycle"]["revision"])).returncode != 0
                assert set(target.iterdir()) == before
        pages = list(output_pages(job["output_files"]))
        if state == "saved":
            assert len(job["output_files"]) == (1 if fmt == "pdf" else len(expected))
            assert [n for n, _ in pages] == expected
            if name == "two-found":
                assert pages[1] == pages[2] and pages[2] != pages[3]
                assert [(p["format"], p["copy"]) for p in report["pages"]] == [
                    (1, 1), (2, 1), (2, 2), (3, 1)]
        results.append(dict(case=name, mode=mode, format=fmt, state=state,
                            engine=host.identity["labelize_version"], pages=pages))
    host.idle()
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--previous-bin-dir", required=True, type=Path)
    parser.add_argument("--bin-dir", required=True, type=Path)
    parser.add_argument("--results", type=Path)
    args = parser.parse_args()
    results = []
    for mode in ("raster", "vector"):
        for fmt in ("png", "pdf"):
            for current, directory in enumerate([args.previous_bin_dir, args.bin_dir]):
                with tempfile.TemporaryDirectory(prefix="studio-check-") as work:
                    host = Host(Path(work).resolve(), directory.resolve())
                    try:
                        rows = verify(host, bool(current), mode, fmt)
                    finally:
                        if host.run("status").returncode == 0:
                            host.run("stop")
                    if current:
                        for old, new in zip(results[-len(rows):], rows):
                            if old["state"] == "saved":
                                assert old["pages"] == new["pages"], (old, new)
                    results.extend(rows)
    assert len(results) == 96
    if args.results:
        args.results.write_text(json.dumps(results, indent=2) + "\n", encoding="utf8")
    print("PASS 96 job checks across two engines, raster and vector PNG and PDF")


if __name__ == "__main__":
    main()
