#!/usr/bin/env python3
"""Exercise negotiated constraints through the real CLI, queue and engine."""
import argparse
import json
from pathlib import Path
import runpy
import subprocess
import tempfile

api = runpy.run_path(str(Path(__file__).with_name("diagnostics-contract.py")))


def engine(host, op, extended=True, **fields):
    req = host.base / "device-request.json"
    out = host.base / "device-reply.json"
    out.unlink(missing_ok=True)
    data = {"protocol": 1, "operation": {"operation": op, **fields}}
    if extended:
        data["device_feedback"] = 1
    req.write_text(json.dumps(data, default=str))
    subprocess.run([host.directory / api["ENGINE"], "run", "--request", req, "--response", out],
                   check=True, env=host.env, timeout=60)
    assert out.stat().st_size <= 4 * 1024 * 1024
    value = json.loads(out.read_bytes())
    assert value["engine"] == host.identity
    return value


def source(quiet):
    code = dict(kind="code128", x=4, y=6, width=50, height=20, font_mm=4, stroke_mm=.5,
                text="{{side}}", variable=True, style=dict(quiet_modules=quiet, module_mm=.25,
                                                               background="transparent"))
    mark = dict(kind="rectangle", x=1, y=1, width=3, height=1, font_mm=4, stroke_mm=.5, text="")
    return dict(version=5, width_mm=60, height_mm=40, samples=dict(side="ABC123"), objects=[mark, code])


def rejected(r, minimum, value, field):
    assert r.returncode != 0, r.stdout
    row, = [json.loads(s) for s in r.stderr.splitlines() if s.startswith(b'{"')]
    assert row["status"] == "rejected"
    return issue(row, minimum, value, field)


def issue(reply, minimum, value, field):
    item, = reply["device_issues"]
    assert (item["object"], item["field"], item["role"]) == (2, field, "barcode"), item
    problem = item["issue"]
    assert problem["code"] == "barcode.quiet_too_small"
    assert (problem["actual"], problem["minimum"], problem["unit"]) == (value, minimum, "modules")
    return item


def run(host, minimum, decode):
    assert "device_feedback_v1" in host.identity["capabilities"]
    query = dict(language="zpl", dpmm=8, page_height=320)
    for extended in (True, False):
        data = engine(host, "device_capabilities_v1", extended, query=query)["result"]
        cap, = [s for s in data["symbols"] if s["kind"] == "code128"]
        assert cap["symmetric_quiet"] == minimum
        assert ("margins" in cap) == extended
        if extended:
            assert cap["margins"]["inspection_modules"] == [minimum, 0, minimum, 0]

    src = host.base / "order.labelize.json"
    values = host.base / "values.json"
    values.write_text(json.dumps(dict(side="ABC123")))
    settings = dict(host.config, job_policy=dict(paper="fixed", clock_unix_ms=0))
    output = Path(settings["output_dir"])
    for quiet in [minimum - 1, 0, minimum, minimum + 1]:
        src.write_text(json.dumps(source(quiet)))
        before = set(output.iterdir())
        previous = [job["id"] for job in host.read("history")["jobs"]]
        dest = host.base / f"order-{quiet}.tpl.zpl"
        req = dict(input=src, kind="design", output="inspect", settings=settings,
                   directory=host.base / f"scratch-{quiet}", expected_report_id=None)
        inspected = engine(host, "render_design_v1", request=req)
        saved = host.run("export-template", src, "--language", "zpl", "--output", dest, "--dpmm", "8")
        title = f"record-{quiet}"
        bound = host.run("submit", src, "--format", "png", "--template-language", "zpl",
                         "--values", values, "--wait", "--title", title)
        if 0 < quiet < minimum:
            assert inspected["result"] is None and inspected["error"]
            direct_issue = issue(inspected, minimum, quiet, None)
            assert rejected(saved, minimum, quiet, 1) == rejected(bound, minimum, quiet, 1)
            assert not dest.exists() and set(output.iterdir()) == before
            assert [job["id"] for job in host.read("history")["jobs"]] == previous
            old = engine(host, "render_design_v1", False, request=req)
            assert old["error"] and "device_issues" not in old
            # A job submitted asynchronously without interactive preflight
            # persists its own hard rejection. It must never hold the queue.
            name = f"background-{quiet}"
            background = host.run("submit", src, "--format", "png", "--wait", "--title", name)
            assert rejected(background, minimum, quiet, None) == direct_issue
            job, = [j for j in host.read("history")["jobs"] if j["title"] == name]
            assert job["state"] == "failed" and not job["output_files"]
            report = host.read("job", job["id"], "--report")
            assert issue(report, minimum, quiet, None) == direct_issue
            assert set(output.iterdir()) == before
        else:
            report = inspected["result"]["report"]
            check = report["coverage"]["pages"][0][0]["inspection"]
            assert check["status"] == "checked"
            reserve = 2 * (quiet or minimum)
            assert check["widths_dots"] == [reserve, 0, reserve, 0]
            assert saved.returncode == 0 and dest.is_file(), saved.stderr
            # The left-aligned object starts at four mm. A template with
            # its old anchor would still scan despite violating the rule.
            assert f"^FO{32 + reserve},48^BY2,".encode() in dest.read_bytes()
            assert bound.returncode == 0, bound.stderr
            job, = [j for j in host.read("history")["jobs"] if j["title"] == title]
            assert job["state"] == "saved" and len(job["output_files"]) == 1
            if decode:
                import zxingcpp
                from PIL import Image
                with Image.open(job["output_files"][0]) as image:
                    assert [b.text for b in zxingcpp.read_barcodes(image.convert("L"))] == ["ABC123"]
            page = host.read("job", job["id"], "--report")["coverage"]["pages"][0][0]
            assert page["body"] == "intact"
            assert page["inspection"]["design_modules"] == [minimum, 0, minimum, 0]
            assert page["inspection"]["widths_dots"] == [2 * minimum, 0, 2 * minimum, 0]
        print("PASS device feedback", minimum, quiet, "rejected" if saved.returncode else "saved", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--minimum", type=int, default=10)
    parser.add_argument("--decode", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="device-feedback-") as folder:
        host = api["Host"](Path(folder), args.bin_dir.resolve())
        try:
            run(host, args.minimum, args.decode)
        finally:
            host.idle()


if __name__ == "__main__":
    main()
