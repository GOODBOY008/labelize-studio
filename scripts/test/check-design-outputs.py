#!/usr/bin/env python3
"""Exercise the actual Studio CLI, queue, approval and artifact sink.

Keep the source in every design test. Passing filled printer bytes without
their original is an independent compatibility case, never a coverage test.
"""
import argparse
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import runpy
import shutil
from tempfile import TemporaryDirectory

FIXTURES = runpy.run_path(str(Path(__file__).with_name("known-symbols.py")))
TOOLS = FIXTURES["TOOLS"]


def check(host, case, archive):
    key, path, mode, fmt, source, value, risk = case
    raw = host.base / (key + ".labelize.json")
    raw.write_bytes(source)
    host.config.update(width_mm=100., render_mode=mode, format="png" if fmt == "zpl" else fmt)
    cfg = host.base / "settings.json"
    cfg.write_text(json.dumps(host.config), encoding="utf8")
    host.read("settings", "--file", cfg)
    bind = []
    if value is not None:
        values = host.base / "fields.json"
        values.write_text(json.dumps({"side": value}), encoding="utf8")
        bind = ["--template-language", path.split("-")[0], "--values", values, "--paper", "fixed"]
    target = Path(host.config["output_dir"])
    before = set(target.iterdir())
    result = host.run("submit", raw, "--format", fmt, "--title", key, "--wait", *bind)
    jobs = [j for j in host.read("history")["jobs"] if j["title"] == key]
    assert len(jobs) == 1, (key, result.stderr)
    job, = jobs
    first = job["state"]
    assert first == ("held" if risk else "saved"), (key, first, result.stderr)
    assert (result.returncode != 0) == risk, (key, result.stderr)
    assert job["lifecycle"]["version"] == 7
    ref = job["id"]
    report = host.read("job", ref, "--report")
    assert report["version"] == 5 and report["coverage"]["source_sha256"] == sha256(source).hexdigest()
    symbols, = report["coverage"]["pages"]
    assert len(symbols) == int(key != "bitmap-hidden") + int(value == "D56789")
    assert report["quality"]["damaged_barcodes"] == int(risk), (key, symbols)
    assert sum(s["body"] == "damaged" for s in symbols) == int(risk)
    if risk:
        assert not job["output_files"] and set(target.iterdir()) == before
        assert job["lifecycle"]["hold"] == "approval"
        assert b"1000001" not in result.stderr and b"object 1" in result.stderr, (key, result.stderr)
        approve = ["approve", ref, "--revision", str(job["lifecycle"]["revision"])]
        assert host.run(*approve).returncode != 0
        assert host.run(*approve, "--accept-missing-barcodes").returncode != 0
        assert set(target.iterdir()) == before
        exact = [*approve, "--accept-damaged-barcodes"]
        host.read(*exact)
        assert host.run(*exact).returncode != 0
        TOOLS["eventually"](lambda: host.read("job", ref)["state"] in ("failed", "saved", "held"))
        job = host.read("job", ref)
        assert job["state"] == "saved", (key, job.get("error"))
        proof = job["lifecycle"]["confirmation"]
        assert proof["policy_version"] == 5 and proof["consent"] == "damaged_barcodes"
        assert proof["report_id"] == report["report_id"]
    saved, = map(Path, job["output_files"])
    assert saved.is_file() and saved.suffix == "." + fmt
    assert set(target.iterdir()) - before == {saved.parent}
    assert host.read("job", ref, "--report") == report
    if fmt == "zpl":
        # Reopening a bitmap must not invent either original source.
        raw = host.deliver("reopen-" + key, saved.read_bytes(), "saved", language="zpl")
        native = host.read("job", raw["id"], "--report")
        assert native["version"] == 4 and "coverage" not in native
        assert native["quality"]["pages"][0]["checked_barcodes"] == 0
        assert TOOLS["size"](Path(raw["output_files"][0]).read_bytes()) == (800, 320)
    if archive:
        shutil.copyfile(saved, archive / (key + "." + fmt))
        (archive / (key + ".json")).write_text(json.dumps(report), encoding="utf8")
    return dict(key=key, first=first, risk=risk, bytes=saved.stat().st_size,
                sha256=sha256(saved.read_bytes()).hexdigest(), count=len(symbols),
                report_id=report["report_id"], state=job["state"])


def check_mixed_review(host):
    # The first object is overprinted. The second starts beyond the fixed paper.
    cfg = host.base / "settings.json"
    cfg.write_text(json.dumps(dict(host.config, width_mm=55.)), encoding="utf8")
    host.read("settings", "--file", cfg)
    source, fields = host.base / "mixed.labelize.json", host.base / "fields.json"
    source.write_bytes(FIXTURES["design"]("zpl", "cover"))
    fields.write_text(json.dumps({"side": "D56789"}), encoding="utf8")
    target = Path(host.config["output_dir"])
    flags = ["--accept-missing-barcodes", "--accept-damaged-barcodes"]
    for action, state in [("cancel", "cancelled"), ("approve", "saved")]:
        title = "mixed-" + action
        before = set(target.iterdir())
        result = host.run("submit", source, "--title", title, "--wait", "--format", "png",
                          "--template-language", "zpl", "--values", fields, "--paper", "fixed")
        job, = [j for j in host.read("history")["jobs"] if j["title"] == title]
        assert result.returncode != 0 and job["state"] == "held"
        ref = job["id"]
        report = host.read("job", ref, "--report")
        assert sorted(s["body"] for s in report["coverage"]["pages"][0]) == ["damaged", "missing"]
        revision = [ref, "--revision", str(job["lifecycle"]["revision"])]
        for options in [[], flags[:1], flags[1:]]:
            assert host.run("approve", *revision, *options).returncode != 0
        assert before == set(target.iterdir())
        host.read(action, *revision, *(flags if action == "approve" else []))
        assert host.run("approve", *revision, *flags).returncode != 0
        TOOLS["eventually"](lambda: host.read("job", ref)["state"] in ("failed", "held", "saved", "cancelled"))
        assert host.read("job", ref)["state"] == state
        assert len(set(target.iterdir()) - before) == int(state == "saved")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--archive", type=Path)
    parser.add_argument("--sample", action="store_true", help="short admission and delivery smoke test")
    args = parser.parse_args()
    if args.archive:
        args.archive.mkdir(exist_ok=True, parents=True)
    FIXTURES["check_inputs"]()
    with TemporaryDirectory() as tmp:
        host = TOOLS["Host"](Path(tmp).resolve(), args.bin_dir.resolve())
        host.env.pop("INVOCATION_ID", None)
        host.env.pop("XPC_SERVICE_NAME", None)
        rows = []
        try:
            for i, example in enumerate(FIXTURES["examples"]()):
                if args.sample and i not in (0, 2, 16, 19, 46, 84, 103, 112, 113, 119, 123, 124):
                    continue
                rows.append(check(host, example, args.archive))
                if len(rows) % 16 == 0:
                    print("PASS", len(rows), "deliveries", flush=True)
            if not args.sample:
                assert len(rows) == 125
                for portion, expected in [(rows[:112], (56, 56)), (rows[112:120], (4, 4)), (rows[120:], (2, 3))]:
                    counts = Counter(row["first"] for row in portion)
                    assert (counts["held"], counts["saved"]) == expected
            assert rows[-2]["sha256"] == rows[-1]["sha256"] and rows[-2]["report_id"] != rows[-1]["report_id"]
            check_mixed_review(host)
            if args.archive:
                (args.archive / "deliveries.json").write_text(json.dumps(rows, indent=2)+"\n", encoding="utf8")
        finally:
            host.idle()
    print("PASS", len(rows), "deliveries,", sum(x["risk"] for x in rows), "explicit barcode approvals")


if __name__ == "__main__":
    main()
