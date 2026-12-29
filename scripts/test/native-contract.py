#!/usr/bin/env python3
"""Verify the actual Studio delivery boundary with a disposable profile.

The basic contract has no third-party dependencies. --decode also opens
PDF and PNG files and independently scans the labels. --labelize compares
the same inputs with the loopback TCP receiver built from the candidate SDK.
"""
import argparse
from contextlib import nullcontext
import io
import json
from pathlib import Path
import runpy
import shutil
import tempfile

helpers = runpy.run_path(str(Path(__file__).with_name("diagnostics-contract.py")))
Host, capture = helpers["Host"], helpers["capture"]


def cpcl(text="", ratio=None):
    lines = ["! 0 200 200 320 1", "PAGE-WIDTH 480", "BARCODE-TEXT OFF"]
    if text:
        lines.append(f"TEXT 0 0 20 24 {text}")
    if ratio is not None:
        lines.append(f"BARCODE 128 2 {ratio} 60 30 80 ABC123")
    return "\r\n".join([*lines, "PRINT", ""]).encode()


# Independent counts, not inferred from the report or from the number of files.
BATCHES = {
    "epl": (b"N\nq384\nQ256,24\nLO10,10,80,24\nP2,2\n", 2, 2),
    "tspl": (b"SIZE 60 mm,40 mm\nDIRECTION 1\nCLS\nBAR 4,4,12,12\nPRINT 2,3\n", 2, 3),
    "cpcl": (b"! 0 203 203 240 2\nPAGE-WIDTH 384\nLINE 4 4 19 4 3\nPRINT\n", 1, 2),
    "dpl": (b"\x02L\rD11\rm\r1X1100000400005L020005\rQ0002\rE\r", 1, 2),
    "zpl": (b"^XA^PW384^LL256^FO12,8^GB48,28,4^FS^PQ2^XZ", 1, 2),
}


def scan(paths):
    import pypdfium2 as pdf
    from PIL import Image
    import zxingcpp

    def read(image):
        return [barcode.text for barcode in zxingcpp.read_barcodes(image.convert("L"))]

    for path in map(Path, paths):
        if path.suffix.lower() == ".png":
            with Image.open(path) as image:
                yield read(image)
        else:
            with pdf.PdfDocument(path) as document:
                for index in range(len(document)):
                    page = document[index]
                    try:
                        yield read(page.render(scale=203.2 / 72).to_pil())
                    finally:
                        page.close()


def quantities(host, server, decode):
    for language, (data, sets, repeat) in BATCHES.items():
        name = f"batch-{language}"
        legacy = host.deliver(name + "-default", data, "saved", "follow", language)
        assert len(legacy["output_files"]) == (2 if language == "zpl" else 1)
        job = host.deliver(name, data, "saved", "follow", language, declared=True)
        count = sets * repeat
        files = [Path(f).read_bytes() for f in job["output_files"]]
        assert len(files) == count and len(set(files)) == 1
        report = host.read("job", job["id"], "--report")
        assert report["profile"]["policy"]["declared_copies"]
        evidence = report["integrity"]
        assert evidence["expected_pages"] == evidence["actual_pages"] == count
        assert [(p["format"], p["copy"], p["copies"]) for p in evidence["pages"]] == [
            (1, i + 1, count) for i in range(count)]
        if language == "epl":
            assert helpers["size"](files[0]) == (384, 256)
        if server:
            send, request = server
            for i, item in enumerate(send(data, count)):
                assert item["language"] == language, item
                assert item["batch"] == {"sets": sets, "copies_per_set": repeat}
                assert (item["copy"], item["copies"]) == (i + 1, count)
                captured = request(f"/{item['id']}/image")
                assert helpers["size"](captured) == helpers["size"](files[i])
                # Studio can add output metadata to the encoded PNG.
                if decode:
                    from PIL import Image
                    with Image.open(io.BytesIO(captured)) as a, Image.open(io.BytesIO(files[i])) as b:
                        assert a.convert("L").tobytes() == b.convert("L").tobytes(), language
        print("PASS", language, "declared pages", count)
    host.config["format"] = "pdf"
    job = host.deliver("sets-in-pdf", BATCHES["epl"][0], "saved", "follow", "epl", declared=True)
    assert len(job["output_files"]) == 1 and Path(job["output_files"][0]).read_bytes().startswith(b"%PDF")
    if decode:
        assert list(scan(job["output_files"])) == [[]] * 4
    host.config["format"] = "png"
    over = BATCHES["epl"][0] + b"N\nLO1,1,8,8\nP1000\n"
    rejected = host.deliver("page-limit", over, "failed", "follow", "epl", declared=True)
    failure = host.read("job", rejected["id"], "--report")["failure"]
    assert (failure["code"], failure["page"]) == ("limit.exceeded", 5), failure
    if server:
        entry, = server[0](over, 1)
        assert entry["labels"] == 0 and entry["error_code"] == "limit.exceeded"
    print("PASS over-limit batch publishes no prefix")


def integrity(host, server, decode):
    for mode in ("raster", "vector"):
        for fmt in ("png", "pdf"):
            host.config.update(render_mode=mode, format=fmt)
            config = host.base / "settings.json"
            config.write_text(json.dumps(host.config), encoding="utf8")
            host.read("settings", "--file", config)
            for case, prefix, text, suffix, expected in [
                ("middle", cpcl("A"), "", cpcl("C"), [[], ["ABC123"], []]),
                ("partial", b"", "B", b"", [["ABC123"]]),
            ]:
                name = f"{mode}-{fmt}-{case}"
                bad = prefix + cpcl(text, 5) + suffix
                good = prefix + cpcl(text, 3) + suffix
                out = Path(host.config["output_dir"])
                before = set(out.iterdir())
                job = host.deliver(name + "-bad", bad, "failed", "follow", "cpcl")
                assert set(out.iterdir()) == before, name
                failure = host.read("job", job["id"], "--report")["failure"]
                where = failure["bytes"]
                assert failure["code"] == "job.invalid" and failure["page"] == (2 if prefix else 1)
                assert b"BARCODE 128 2 5" in bad[where["start"]:where["end"]]
                if server and mode == "raster" and fmt == "png":
                    entry, = server[0](bad, 1)
                    assert entry["labels"] == 0 and entry["error_code"] == failure["code"]
                    assert entry["error_page"] == failure["page"] and entry["error_bytes"] == where
                    assert all(e["labels"] == len(expected) for e in server[0](good, len(expected)))
                # A failed job must not block the corrected job that follows.
                job = host.deliver(name + "-good", good, "saved", "follow", "cpcl")
                paths = job["output_files"]
                assert len(paths) == (len(expected) if fmt == "png" else 1)
                assert len(host.read("job", job["id"], "--report")["pages"]) == len(expected)
                if decode:
                    assert list(scan(paths)) == expected, name
                print("PASS", name, "bad field rejected, corrected job saved")


def rollback(binary, previous):
    """Pair this daemon with a v3 engine from before declared copies."""
    with tempfile.TemporaryDirectory(prefix="studio-native-rollback-") as root:
        base = Path(root)
        pair = base / "bin"
        pair.mkdir()
        shutil.copy2(binary / helpers["DAEMON"], pair)
        shutil.copy2(previous, pair / helpers["ENGINE"])
        host = Host(base, pair)
        try:
            capabilities = host.identity["capabilities"]
            assert "job_diagnostics_v3" in capabilities and "job_declared_copies_v1" not in capabilities
            data = BATCHES["epl"][0]
            host.deliver("held-copies", data, "held", "follow", "epl", declared=True)
            assert not list(Path(host.config["output_dir"]).iterdir())
            blocked = host.deliver("unrelated", data, "held", "follow", "epl")
            assert blocked["lifecycle"]["hold"] == "dependency"
            assert not list(Path(host.config["output_dir"]).iterdir())
            # A rollback can still be used for independent editing previews.
            preview, images = host.analyze(data, "epl", "preview", version=3)
            assert preview["status"] == "ready" and images
            print("PASS rollback holds new command exports and still previews on v3")
        finally:
            host.idle()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--labelize", type=Path)
    parser.add_argument("--decode", action="store_true")
    parser.add_argument("--previous-engine", type=Path, help="Older v3 binary for rollback checks")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="studio-native-") as root:
        host = Host(Path(root), args.bin_dir.resolve())
        assert "job_declared_copies_v1" in host.identity["capabilities"]
        assert 5 in host.identity["design_versions"]
        listener = capture(host, args.labelize.resolve(), declared=True) if args.labelize else nullcontext()
        try:
            with listener as server:
                quantities(host, server, args.decode)
                integrity(host, server, args.decode)
        finally:
            host.idle()
    if args.previous_engine:
        rollback(args.bin_dir.resolve(), args.previous_engine.resolve())


if __name__ == "__main__":
    main()
