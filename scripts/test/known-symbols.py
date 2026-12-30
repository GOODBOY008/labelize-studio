#!/usr/bin/env python3
"""Reproduce fixed-symbol coverage on the published 1.16.6-r3 engine.

The historical delivery path sends *only* the filled printer bytes to the
daemon. Its outcomes are observations, never the oracle for a new host.
"""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import itertools
import json
from pathlib import Path
import re
import runpy
import subprocess
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
TOOLS = runpy.run_path(str(HERE / "diagnostics-contract.py"))
PATHS = ("direct", "zpl", "epl-gap", "tspl", "cpcl", "dpl", "dpl-ellipse")
LAYERS = ("clear", "behind", "cover", "gone")
MODES = list(itertools.product(("raster", "vector"), ("png", "pdf")))
VALUES = ("AB12", "ABCD1234567")
ORDERS = ("zpl", "tspl", "dpl", "dpl-ellipse")
FIXTURE = HERE / "fixtures" / "known-symbols.json"


def design(path, layer="clear", *, order=False, hidden=False):
    fixed = dict(kind="code128", x=5, y=3, width=35, height=16, text="ABC123",
                 font_mm=4, stroke_mm=.5, style=dict(name="Tracking", visible=not hidden,
                                                     background="white", horizontal="center"))
    mark = dict(kind="rectangle", x=14, y=3, width=15, height=16, text="",
                font_mm=4, stroke_mm=.5, style=dict(name="Mark", filled=True))
    if layer == "clear":
        mark.update(x=41)
    if layer == "gone":
        mark.update(x=5, width=35)
    objects = [mark, fixed] if layer == "behind" else [fixed, mark]
    samples = {}
    if order:
        fixed.update(x=46, y=3.5, height=8)
        objects = [fixed, dict(kind="text", x=5, y=3, width=35, height=16, font_mm=12,
                               text="{{side}}", variable=True, stroke_mm=.5, style=dict(name="Lot"))]
        samples["side"] = VALUES[0]  # Never change the layout to fit the long record.
    elif path != "direct":
        objects.append(dict(fixed, x=57, variable=True, text="{{side}}",
                            style=dict(name="Order", background="white", horizontal="center")))
        samples["side"] = "D56789"
    if path == "dpl-ellipse":
        objects.append(dict(mark, kind="ellipse", x=86, y=30, width=4, height=5,
                            style=dict(name="Badge", filled=True)))
    doc = dict(version=2 if path == "direct" else 3, width_mm=100, height_mm=40,
               objects=objects, samples=samples)
    if path == "epl-gap":
        doc.update(version=5, printer_profiles=dict(epl=dict(encoding="ascii", font="", epl_gap_dots=24)))
    return json.dumps(doc, sort_keys=True, separators=(",", ":")).encode()


def examples():
    for path, (mode, fmt), layer in itertools.product(PATHS, MODES, LAYERS):
        yield (f"{path}-{mode}-{fmt}-{layer}", path, mode, fmt, design(path, layer),
               None if path == "direct" else "D56789", layer in ("cover", "gone"))
    for path, value in itertools.product(ORDERS, VALUES):
        yield (f"{path}-{value}", path, "raster", "png", design(path, order=True),
               value, value == VALUES[1])
    for layer in (*LAYERS, "hidden"):
        source = design("direct", "gone" if layer == "hidden" else layer, hidden=layer == "hidden")
        yield ("bitmap-" + layer, "direct", "raster", "zpl", source, None, layer in ("cover", "gone"))


def check_inputs():
    cases = list(examples())
    assert len(set(c[0] for c in cases)) == len(cases) == 125
    assert Counter(c[-1] for c in cases[:112]) == {False: 56, True: 56}
    assert Counter(c[-1] for c in cases[112:]) == {False: 7, True: 6}
    fixture = json.loads(FIXTURE.read_bytes())
    for path in PATHS[1:]:
        visible, hidden = [json.loads(design(path, "gone", hidden=h)) for h in (False, True)]
        assert visible != hidden
        visible["objects"][0]["style"]["visible"] = False
        assert visible == hidden
        pair = fixture[path]
        assert (pair["shown"] == pair["hidden"]) == (path != "dpl")
    return fixture


def preview(host, folder, data, language, value, *, raw=False):
    source = folder / ("label.tpl." + language if raw else "label.labelize.json")
    source.write_bytes(data)
    settings = dict(host.config, job_policy=dict(paper="fixed", clock_unix_ms=0))
    request = dict(input=str(source), kind=language if raw else "design", settings=settings)
    if value is not None:
        request.update(template=dict(language=language, values={"side": value}))
    req = folder / "request.json"
    req.write_text(json.dumps(request), encoding="utf8")
    out = folder / "preview"
    result = host.run("preview", "--request", req, "--output", out)
    assert result.returncode == 0, result.stderr
    return out


def export_template(host, folder, data, language, *, damage=False):
    src, dst = folder / "in.labelize.json", folder / ("out.tpl." + language)
    src.write_bytes(data)
    if "template_export_v1" in host.identity["capabilities"]:
        prior = b"Keep this previous file"
        dst.write_bytes(prior)
        opts = ["export-template", src, "--language", language, "--output", dst, "--dpmm", "8"]
        result = host.run(*opts)
        if damage:
            assert result.returncode != 0 and dst.read_bytes() == prior, (language, result.stderr)
            token = re.search(rb"--review-id ([0-9a-f]{64}) --accept-damaged-barcodes", result.stderr)
            assert token, result.stderr
            approval = ["--review-id", token.group(1).decode()]
            assert host.run(*opts, *approval, "--accept-warnings").returncode != 0
            assert dst.read_bytes() == prior
            other = folder / "other.tpl"
            another = [str(other) if arg == dst else arg for arg in opts]
            assert host.run(*another, *approval, "--accept-damaged-barcodes").returncode != 0
            assert not other.exists()
            result = host.run(*opts, *approval, "--accept-damaged-barcodes")
            assert result.returncode == 0, result.stderr
            assert host.run(*opts, *approval, "--accept-damaged-barcodes").returncode != 0
            if language == "zpl":
                # The same bytes are already at the selected destination.
                # A content digest alone would let all concurrent saves pass.
                identical = dst.read_bytes()
                again = host.run(*opts)
                token = re.search(rb"--review-id ([0-9a-f]{64}) ", again.stderr)
                assert again.returncode != 0 and token
                command = [*opts, "--review-id", token.group(1).decode(), "--accept-damaged-barcodes"]
                with ThreadPoolExecutor(max_workers=3) as pool:
                    attempts = list(pool.map(lambda _: host.run(*command).returncode, range(3)))
                assert attempts.count(0) == 1 and dst.read_bytes() == identical, attempts
                dst.unlink()
                pending = host.run(*opts)
                token = re.search(rb"--review-id ([0-9a-f]{64}) ", pending.stderr)
                assert pending.returncode != 0 and token and not dst.exists()
                command = [*opts, "--review-id", token.group(1).decode(), "--accept-damaged-barcodes"]
                assert host.run(*command).returncode == 0 and dst.read_bytes() == identical
                dst.unlink()
                assert host.run(*command).returncode != 0 and not dst.exists()
                assert not host.read("history")["jobs"]
                return identical
        assert result.returncode == 0, result.stderr
        assert not host.read("history")["jobs"]
        return dst.read_bytes()
    req, reply = folder / "engine.json", folder / "reply.json"
    operation = dict(operation="export_template", input=str(src), output=str(dst),
                     dpmm=8, language=language)
    req.write_text(json.dumps(dict(protocol=1, operation=operation)), encoding="utf8")
    subprocess.run([host.directory / TOOLS["ENGINE"], "run", "--request", req, "--response", reply],
                   check=True, env=host.env, timeout=60)
    assert json.loads(reply.read_bytes())["error"] is None
    return dst.read_bytes()


def paired_inputs(host, fixture):
    for path in PATHS[1:]:
        language = path.split("-")[0]
        pixels = []
        for flag in ("shown", "hidden"):
            data = design(path, "gone", hidden=flag == "hidden")
            with TemporaryDirectory(dir=host.base) as tmp:
                folder = Path(tmp)
                tpl = export_template(host, folder, data, language, damage=flag == "shown")
                out = preview(host, folder, data, language, "D56789")
                pixels.append((out / "page-1.png").read_bytes())
                filled = (out / "filled.job").read_bytes()
                assert [sha256(b).hexdigest() for b in (tpl, filled)] == fixture[path][flag], path
                again = folder / "reopen"
                again.mkdir()
                reopened = preview(host, again, tpl, language, "D56789", raw=True)
                assert (reopened / "filled.job").read_bytes() == filled
                if "template_export_v1" in host.identity["capabilities"]:
                    proof = json.loads((out / "analysis.json").read_bytes())
                    raw = json.loads((reopened / "analysis.json").read_bytes())
                    assert len(proof["coverage"]["pages"][0]) == (2 if flag == "shown" else 1)
                    assert proof["quality"]["damaged_barcodes"] == int(flag == "shown")
                    assert "coverage" not in raw and raw["version"] == 4
                    assert not (reopened / "symbol-masks.bin").exists()
        assert pixels[0] == pixels[1], path


def historical(host):
    assert (host.identity["labelize_version"], host.identity["revision"]) == ("1.16.6", 3)
    results = Counter()
    bitmap = {}
    for index, (key, path, mode, fmt, data, value, risk) in enumerate(examples()):
        host.config.update(width_mm=100., render_mode=mode, format="png" if fmt == "zpl" else fmt)
        cfg = host.base / "config.json"
        cfg.write_text(json.dumps(host.config), encoding="utf8")
        host.read("settings", "--file", cfg)
        language = path.split("-")[0]
        with TemporaryDirectory(dir=host.base) as tmp:
            out = preview(host, Path(tmp), data, language, value)
            if value is not None:
                data = (out / "filled.job").read_bytes()
        src = host.base / (key + (".labelize.json" if value is None else "." + language))
        src.write_bytes(data)
        paper = ["--paper", "fixed"] if value is not None else []
        result = host.run("submit", src, "--title", key, "--format", fmt, "--wait", *paper)
        job, = [j for j in host.read("history")["jobs"] if j["title"] == key]
        saved = job["state"] == "saved"
        assert job["state"] in ("held", "saved") and (result.returncode == 0) == saved, key
        assert len(job["output_files"]) == int(saved)
        assert saved or risk, key
        if fmt == "zpl":
            bitmap[key] = Path(job["output_files"][0]).read_bytes()
        if index < 112:
            results[(risk, job["state"])] += 1
    assert bitmap["bitmap-gone"] == bitmap["bitmap-hidden"]
    assert results == {(False, "saved"): 56, (True, "saved"): 48, (True, "held"): 8}, results
    print("Historical results only:", results)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, help="check template bytes with this build")
    parser.add_argument("--reference", action="store_true", help="also replay historical deliveries on 1.16.6-r3")
    args = parser.parse_args()
    fixture = check_inputs()
    if args.reference and not args.bin_dir:
        parser.error("--reference needs --bin-dir")
    if args.bin_dir:
        with TemporaryDirectory() as tmp:
            host = TOOLS["Host"](Path(tmp).resolve(), args.bin_dir.resolve())
            try:
                host.env.pop("INVOCATION_ID", None)
                host.env.pop("XPC_SERVICE_NAME", None)
                if args.reference:
                    historical(host)
                paired_inputs(host, fixture)
            finally:
                host.idle()
    print("PASS fixture checks for 112 scenarios, 8 record values, 5 bitmap exports and 6 pairs")


if __name__ == "__main__":
    main()
