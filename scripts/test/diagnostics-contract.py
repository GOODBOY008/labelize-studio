#!/usr/bin/env python3
"""Run the actual host and engine, optionally comparing a Labelize server and a v1 pair.

No installer, system printer, login service, external network or third-party
Python module is used. All documents and profiles are disposable.
"""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import socket
import sqlite3
import struct
import subprocess
import tempfile
import time
import urllib.request

EXE = ".exe" if os.name == "nt" else ""
DAEMON = "labelize-printer-daemon" + EXE
ENGINE = "labelize-studio-engine" + EXE
CLEAN = b"N\nq384\nQ256,24\nLO10,10,80,24\nP1\n"
LARGE = b"N\nq640\nQ320,24\nLO10,10,80,24\nP1\n"
MISSING = b'N\nq480\nQ320,24\nLO10,10,80,24\nB520,30,0,1,2,2,50,N,"ABC"\nP1\n'
PARTIAL = MISSING.replace(b"B520", b"B440")
BAD = b"N\nq480\nQabc,24\nQdef,24\nQ320,24\nLO10,10,80,24\nP1\n"
MIXED = CLEAN + b"N\nq640\nLO24,4,12,12\nP1\n"
SAMPLES = {
    "epl": MIXED,
    "zpl": b"^XA^PW384^LL256^FO12,8^GB48,28,4^FS^PQ2^XZ",
    "tspl": b"SIZE 60 mm,40 mm\nDIRECTION 1\nCLS\nBAR 4,4,12,12\nPRINT 1,1\n",
    "cpcl": b"! 0 203 203 40 1\nPAGE-WIDTH 64\nLINE 4 4 19 4 3\nPRINT\n",
    "dpl": b"\x02L\rD11\rm\r1X1100000400005L020005\rE\r",
}


def eventually(check, timeout=60):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(.1)
    raise AssertionError("Timed out waiting for an isolated job")


def size(data):
    assert data.startswith(b"\x89PNG\r\n\x1a\n")
    return struct.unpack(">II", data[16:24])


class Host:
    def __init__(self, base, binary):
        self.base = base
        self.directory = binary
        self.state = base / "profile"
        self.env = dict(os.environ, LABELIZE_PRINTER_HOME=str(self.state),
                        HOME=str(base), CFFIXED_USER_HOME=str(base))
        if os.name != "nt":
            self.env["TMPDIR"] = "/tmp"
        self.config = self.read("settings")
        self.config.update(width_mm=60., height_mm=40., dpmm=8, format="png",
                           output_dir=str(base / "delivery"), antialias=False,
                           autostart=False, setup_complete=False, render_mode="raster", png_scale=1)
        config = base / "config.json"
        config.write_text(json.dumps(self.config), encoding="utf8")
        self.read("settings", "--file", config)
        # Saving settings probes the configured parent directory for writability.
        assert not any(Path(self.config["output_dir"]).iterdir())
        self.identity = self.read("history")["engine"]["identity"]
        assert self.identity["protocol"] == 1
        print("Engine", self.identity["target"], self.identity["labelize_version"],
              "adapter", self.identity["revision"])

    def run(self, *args):
        return subprocess.run([self.directory / DAEMON, "--data-dir", self.state, *args],
                              capture_output=True, env=self.env, timeout=90)

    def read(self, *args):
        result = self.run(*args)
        assert result.returncode == 0, (args, result.stderr)
        return json.loads(result.stdout)

    def idle(self):
        eventually(lambda: self.run("status").returncode != 0)
        status = self.read("history")
        assert not status["raw_listening"] and not status["platform"]["ipp_running"]

    def deliver(self, name, data, expected, paper="fixed", language="epl", *, declared=False):
        path = self.base / (name + "." + language)
        path.write_bytes(data)
        cmd = self.run("submit", path, "--format", self.config["format"], "--paper", paper,
                       "--title", name, "--wait", *(["--declared-copies"] if declared else []))
        tasks = [j for j in self.read("history")["jobs"] if j["title"] == name]
        assert len(tasks) == 1, (name, tasks, cmd.stderr)
        job = tasks[0]
        assert job["state"] == expected, (name, job, cmd.stderr)
        assert bool(job["output_files"]) == (expected == "saved")
        if expected == "saved":
            assert cmd.returncode == 0 and all(Path(p).is_file() for p in job["output_files"])
        else:
            assert cmd.returncode != 0
        return job

    def analyze(self, data, language, output, paper="follow", scale=1, expected=None, version=2):
        work = Path(tempfile.mkdtemp(dir=self.base))
        source = work / "input"
        source.write_bytes(data)
        settings = dict(self.config, job_policy=dict(paper=paper, clock_unix_ms=0))
        if scale != 1:
            settings.update(png_scale=scale, render_mode="vector")
        request = dict(input=str(source), directory=str(work / "result"), kind=language,
                       settings=settings, output=output, expected_report_id=expected)
        req, out = work / "request.json", work / "response.json"
        req.write_text(json.dumps(dict(protocol=1, operation=dict(
            operation=f"render_job_v{version}", request=request))), encoding="utf8")
        subprocess.run([self.directory / ENGINE, "run", "--request", req, "--response", out],
                       check=True, env=self.env, timeout=60)
        assert out.stat().st_size <= 4 * 1024 * 1024
        message = json.loads(out.read_bytes())
        assert message["engine"] == self.identity and message["error"] is None, message.get("error")
        reply = message["result"]
        if reply["status"] != "ready":
            assert not (work / "result").exists()
            return reply, []
        files = reply["artifacts"]
        assert files == [f"page-{n + 1}.png" for n in range(len(reply["report"]["pages"]))]
        return reply, [(work / "result" / file).read_bytes() for file in files]


def check_integrity(host):
    """One bad field, two copies, no automatic approval or partial delivery."""
    text = b"^FO60,220^A0N,42,42^FDVisible text^FS"
    field = b"^B7N,5,2,3,3,Y^FD344566700123456789012345678901234567890123456789^FS"
    first = b"^XA^BY2,3,84" + text + b"^XZ"
    middle = b"^XA^BY2,3,84^FO30,30" + field
    last = middle.replace(b",3,3,Y", b",,,Y") + text + b"^XZ"
    lost = first + middle + b"^PQ2^XZ" + last
    visible = first + middle + text + b"^PQ2^XZ" + last
    output = Path(host.config["output_dir"])
    prior = set(output.iterdir())
    for data in (visible, lost):
        rejected, _ = host.analyze(data, "zpl", "render", "fixed")
        assert rejected["status"] == "rejected" and rejected["failure"]["code"] == "job.invalid"
        assert "integrity" not in rejected["failure"]
    for operation in ("inspect", "preview", "render"):
        rejected, files = host.analyze(lost, "zpl", operation, "fixed", version=3)
        failure = rejected["failure"]
        assert not files and failure["code"] == "job.page_loss"
        assert failure["bytes"] == {"start": 72, "end": 140}
        context = failure["integrity"]
        assert context["expected_pages"] == 4 and context["missing_pages"] == [2, 3]
        assert context["affected_copies"] == [1, 2] and context["reason"] == "barcode.capacity"
    rejected = host.deliver("no-prefix", lost, "failed", language="zpl")
    saved_failure = host.read("job", rejected["id"], "--report")
    assert saved_failure["status"] == "rejected"
    assert saved_failure["failure"]["integrity"]["missing_pages"] == [2, 3]
    assert saved_failure["position"] == {"line": 1, "column": 73}
    assert saved_failure["failure"] == rejected["lifecycle"]["problem"]["failure"]
    assert host.run("approve", rejected["id"], "--revision", str(rejected["lifecycle"]["revision"]),
                    "--accept-missing-barcodes").returncode != 0
    preview, images = host.analyze(visible, "zpl", "preview", "fixed", version=3)
    inspect, _ = host.analyze(visible, "zpl", "inspect", "fixed", version=3)
    held, _ = host.analyze(visible, "zpl", "render", "fixed", version=3)
    assert preview["report"] == inspect["report"] == held["report"] and len(images) == 4
    assert held["reason"] == "findings"
    report = held["report"]
    assert report["version"] == 3 and report["summary"]["outside_barcodes"] == 0
    facts = report["integrity"]
    assert facts["capacity_fields"] == 1 and facts["missing_barcodes"] == 2
    assert [p["missing_barcodes"] for p in facts["pages"]] == [0, 1, 1, 0]
    for change in (visible.replace(b"^PQ2", b"^PQ3"), visible.replace(b"Visible", b"Changed", 1)):
        stale, _ = host.analyze(change, "zpl", "render", "fixed", expected=report["report_id"], version=3)
        assert stale["reason"] == "changed"
    job = host.deliver("two-omissions", visible, "held", language="zpl")
    assert job["lifecycle"]["hold"] == "approval"
    approve = ["approve", job["id"], "--revision", str(job["lifecycle"]["revision"])]
    assert host.run(*approve).returncode != 0
    assert host.run("retry", job["id"]).returncode != 0
    assert set(output.iterdir()) == prior
    host.deliver("after-omissions", CLEAN, "saved")
    host.idle()
    host.read(*approve, "--accept-missing-barcodes")
    assert host.run(*approve, "--accept-missing-barcodes").returncode != 0
    eventually(lambda: host.read("job", job["id"])["state"] == "saved")
    saved = host.read("job", job["id"])
    assert len(saved["output_files"]) == 4 and len(saved["lifecycle"]["decisions"]) == 1
    # The host re-encodes PNGs with physical DPI. Compare at each stage to
    # a four-page control that deliberately leaves out the first PDF417.
    control = visible.replace(field, b"", 1)
    _, expected = host.analyze(control, "zpl", "preview", "fixed", version=3)
    assert images == expected
    assert saved["lifecycle"]["confirmation"]["policy_version"] == 4
    assert len(set(output.iterdir()) - prior) == 2
    clean = host.deliver("deliberately-no-symbol", control, "saved", language="zpl")
    assert [Path(p).read_bytes() for p in saved["output_files"]] == [
        Path(p).read_bytes() for p in clean["output_files"]]
    host.idle()
    print("PASS v3 transport, v4 one-time approval, stale decisions and idle exit")


def check_quality(host):
    """Exercise the real CLI and an unchanged printer program in a disposable profile."""
    assert "job_diagnostics_v4" in host.identity["capabilities"]
    raw = b'N\nB60,60,0,1,2,4,40,N,"ABC123"\nLO80,60,20,20\nP1\n'
    prior = Path(host.config["output_dir"])
    before = set(prior.iterdir())
    facts, _ = host.analyze(raw, "epl", "inspect", "fixed", version=4)
    view, images = host.analyze(raw, "epl", "preview", "fixed", version=4)
    held, files = host.analyze(raw, "epl", "render", "fixed", version=4)
    assert not files and held["reason"] == "findings" and len(images) == 1
    assert facts["report"] == view["report"] == held["report"]
    report = held["report"]
    assert report["version"] == 4 and report["quality"]["damaged_barcodes"] == 1
    impact, = report["quality"]["pages"][0]["findings"]
    assert impact["code"] == "barcode.occluded" and impact["element"] == 1
    assert impact["changed_dots"] > 0 and impact["intersection_dots"] == [80, 60, 100, 80]
    assert impact["bytes"]["start"] == 2
    stale, files = host.analyze(raw.replace(b"ABC123", b"ABC124"), "epl", "render", "fixed",
                                version=4, expected=report["report_id"])
    assert not files and stale["reason"] == "changed"
    path = host.base / "overlap.epl"
    path.write_bytes(raw)
    submit = host.run("submit", path, "--format", "png", "--paper", "fixed", "--title", "overlap", "--wait")
    assert submit.returncode != 0 and b"may not scan" in submit.stderr and b"ABC123" not in submit.stderr
    job, = (j for j in host.read("history")["jobs"] if j["title"] == "overlap")
    assert job["state"] == "held" and not job["output_files"] and set(prior.iterdir()) == before
    command = ["approve", job["id"], "--revision", str(job["lifecycle"]["revision"])]
    host.deliver("after-overlap", CLEAN, "saved")
    host.idle()
    assert host.read("job", job["id"]) == job
    saved = host.read("job", job["id"], "--report")
    assert report["quality"] == saved["quality"]
    control = set(prior.iterdir())
    assert len(control - before) == 1
    for args in ([], ["--accept-missing-barcodes"], ["--accept-missing-barcodes", "--accept-damaged-barcodes"]):
        reply = host.run(*command, *args)
        assert reply.returncode != 0 and b"--accept-damaged-barcodes" in reply.stderr
        assert b"Page 1" in reply.stderr and b"code128 element 1" in reply.stderr
        assert json.loads(reply.stdout) == saved and set(prior.iterdir()) == control
    host.read(*command, "--accept-damaged-barcodes")
    assert host.run(*command, "--accept-damaged-barcodes").returncode != 0
    eventually(lambda: host.read("job", job["id"])["state"] == "saved")
    delivered = host.read("job", job["id"])
    assert delivered["lifecycle"]["confirmation"]["report_id"] == saved["report_id"]
    assert len(delivered["output_files"]) == len(set(prior.iterdir()) - control) == 1
    after = set(prior.iterdir())
    other = host.deliver("cancel-overlap", raw, "held")
    host.read("cancel", other["id"], "--revision", str(other["lifecycle"]["revision"]))
    assert host.read("job", other["id"])["state"] == "cancelled" and set(prior.iterdir()) == after
    host.idle()
    print("PASS print quality with damage, drift, restart, one explicit decision and cancellation")


def check_off_sheet_only(host):
    """An intact page can be blank when the only barcode lies beyond the paper."""
    cases = {
        "zpl": b"^XA^FO600,34^BCN,60,N,N,N^FDABC^FS^XZ",
        "epl": b'N\nq480\nQ320,24\nB520,30,0,1,2,2,50,N,"ABC"\nP1\n',
        "tspl": b'SIZE 60 mm,40 mm\nCLS\nBARCODE 600,30,"128",60,0,0,2,2,"ABC"\nPRINT 1,1\n',
        "cpcl": b"! 0 203 203 320 1\r\nPAGE-WIDTH 480\r\nBARCODE 128 2 1 60 600 30 8412345678\r\nPRINT\r\n",
        "dpl": b"\x02L\rD11\rm\r1e1106000300800ABC\rE\r",
    }
    output = Path(host.config["output_dir"])
    for lang, data in cases.items():
        before = set(output.iterdir())
        job = host.deliver("outside-only-" + lang, data, "held", language=lang)
        report = host.read("job", job["id"], "--report")
        facts = report["integrity"]
        assert facts["expected_pages"] == facts["actual_pages"] == 1
        assert facts["outside_barcodes"] == facts["missing_barcodes"] == 1
        assert facts["capacity_barcodes"] == 0
        approve = ["approve", job["id"], "--revision", str(job["lifecycle"]["revision"])]
        assert host.run(*approve).returncode != 0 and set(output.iterdir()) == before
        host.read(*approve, "--accept-missing-barcodes")
        eventually(lambda: host.read("job", job["id"])["state"] == "saved")
        saved = host.read("job", job["id"])
        assert saved["lifecycle"]["confirmation"]["consent"] == "missing_barcodes"
        page, = saved["output_files"]
        assert size(Path(page).read_bytes()) == (480, 320)
    host.idle()
    print("PASS all five languages require explicit consent for the only barcode outside the paper")


def check_host(host):
    assert {"job_diagnostics_v2", "job_diagnostics_v3", "bind_template_v3"} <= set(host.identity["capabilities"])
    a = host.deliver("missing", MISSING, "held")
    assert not any(Path(host.config["output_dir"]).iterdir())
    assert a["lifecycle"]["hold"] == "approval"
    rev = str(a["lifecycle"]["revision"])
    report = host.read("job", a["id"], "--report")
    assert report["summary"]["outside_barcodes"] == 1
    assert a["lifecycle"]["report"]["report_id"] == report["report_id"]
    assert host.run("approve", a["id"], "--revision", rev).returncode != 0
    assert host.run("retry", a["id"]).returncode != 0
    assert host.read("job", a["id"]) == a
    clean = host.deliver("intact", LARGE, "saved")
    assert clean["lifecycle"]["report"]["summary"]["info"] == 1
    good = Path(clean["output_files"][0]).read_bytes()
    assert size(good) == (480, 320)
    host.idle()
    approve = ["approve", a["id"], "--revision", rev, "--accept-missing-barcodes"]
    host.read(*approve)
    assert host.run(*approve).returncode != 0
    eventually(lambda: host.read("job", a["id"])["state"] == "saved")
    result = host.read("job", a["id"])
    assert len(result["output_files"]) == 1 and len(result["lifecycle"]["decisions"]) == 1
    assert Path(result["output_files"][0]).read_bytes() == good
    assert result["lifecycle"]["confirmation"]["consent"] == "missing_barcodes"
    assert len(list(Path(host.config["output_dir"]).iterdir())) == 2
    print("PASS D05-D07, J02 equal pixels, distinct risks, explicit one-time decision")
    partial = host.deliver("partial", PARTIAL, "held")
    assert partial["lifecycle"]["report"]["summary"]["partial_barcodes"] == 1
    assert partial["lifecycle"]["report"]["quality"]["damaged_barcodes"] == 1
    approval = ["approve", partial["id"], "--revision", str(partial["lifecycle"]["revision"])]
    assert host.run(*approval).returncode != 0
    assert host.run(*approval, "--accept-missing-barcodes").returncode != 0
    assert not host.read("job", partial["id"])["output_files"]
    bad = host.deliver("ignored", BAD, "held")
    findings = host.read("job", bad["id"], "--report")["pages"][0]["findings"]
    assert [d["declaration"] for d in findings] == ["Qabc,24", "Qdef,24"]
    for item in findings:
        span = item["bytes"]
        assert BAD[span["start"]:span["end"]].decode() == item["declaration"]
    for i, (data, code) in enumerate([(BAD, "media.invalid"), (CLEAN + b"N\nLO1,2,4,6\n", "job.incomplete"),
                                     (MIXED + b"N\nGW0,0,4,6,abc", "data.truncated")]):
        failure, _ = host.analyze(data, "epl", "inspect")
        assert failure["status"] == "rejected" and failure["failure"]["code"] == code
        host.deliver("bad-" + str(i), data, "failed", "follow")
    print("PASS D02-D04 strict errors and exact declaration ranges")
    pages = LARGE + MISSING + CLEAN * 18
    held, _ = host.analyze(pages, "epl", "render", "fixed")
    assert held["reason"] == "findings" and len(held["report"]["pages"]) == 20
    assert held["report"]["pages"][1]["summary"]["outside_barcodes"] == 1
    changed, _ = host.analyze(pages, "epl", "render", "fixed", expected="0"*64)
    assert changed["reason"] == "changed"
    granted, encoded = host.analyze(pages, "epl", "render", "fixed",
                                    expected=held["report"]["report_id"])
    assert len(encoded) == 20 and granted["report"] == held["report"]
    scaled, files = host.analyze(MIXED, "epl", "render", scale=2)
    assert [size(p) for p in files] == [(768, 512), (1280, 512)]
    assert scaled["report"]["pages"][1]["geometry"]["height_source"] == "inherited"
    host.idle()
    print("PASS D09, D12, J06 withheld all files, checked drift and scaled geometry")

    # The configured symbol cannot hold its data. Both requested copies
    # would vanish before layout, leaving two apparently valid pages.
    visible = b"^XA^PW480^LL320^FO10,10^GB30,20,20^FS^XZ"
    field = b"^B7N,5,2,3,3,Y^FD344566700123456789012345678901234567890123456789^FS"
    batch = visible + b"^XA^FO30,30" + field + b"^PQ2^XZ" + visible
    previous = set(Path(host.config["output_dir"]).iterdir())
    failed = host.deliver("omitted-copies", batch, "failed", language="zpl")
    assert "PDF417" in failed["error"]
    assert not failed["lifecycle"]["hold"]
    assert host.run("approve", failed["id"], "--revision", str(failed["lifecycle"]["revision"]),
                    "--accept-missing-barcodes").returncode != 0
    assert set(Path(host.config["output_dir"]).iterdir()) == previous
    fixed = host.deliver("four-pages", batch.replace(b",3,3,Y", b",,,Y"), "saved", language="zpl")
    assert len(fixed["output_files"]) == 4
    host.idle()
    print("PASS PDF417 capacity failure is not approvable, corrected job saves all four pages")


@contextmanager
def capture(host, labelize, *, declared=False):
    # Keep both listener addresses on loopback, even on shared CI hosts.
    with socket.socket() as a, socket.socket() as b:
        for sock in (a, b):
            sock.bind(("127.0.0.1", 0))
        http, tcp = a.getsockname()[1], b.getsockname()[1]
    base = f"http://127.0.0.1:{http}/printer/labels"
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def request(path=""):
        with opener.open(base + path, timeout=5) as response:
            return response.read()

    def online():
        assert server.poll() is None
        try:
            return json.loads(request())
        except OSError:
            return None

    version = subprocess.check_output([labelize, "--version"], text=True).strip().split()[-1]
    assert version == host.identity["labelize_version"], "Capture and Studio SDK versions differ"
    server = subprocess.Popen([labelize, "serve", "--host", "127.0.0.1",
                               "--port", str(http), "--printer-port", str(tcp),
                               "--printer-width", "60", "--printer-height", "40",
                               *(["--printer-declared-copies"] if declared else [])],
                              stdout=subprocess.DEVNULL)
    try:
        assert eventually(online)["labels"] == []
        def send(data, count):
            total = len(json.loads(request())["labels"]) + count
            with socket.create_connection(("127.0.0.1", tcp), timeout=5) as stream:
                stream.sendall(data)

            def complete():
                entries = json.loads(request())["labels"]
                assert len(entries) <= total, entries
                return entries if len(entries) == total else None

            return list(reversed(eventually(complete)[:count]))

        yield send, request
    finally:
        server.terminate()
        server.wait(timeout=15)


def compare_capture(host, labelize):
    with capture(host, labelize) as (send, request):
        for language, data in SAMPLES.items():
            reply, files = host.analyze(data, language, "render")
            assert reply["status"] == "ready", reply
            pages = reply["report"]["pages"]
            assert len(pages) == len(files) == (2 if language in ("epl", "zpl") else 1)
            entries = send(data, len(files))
            for entry, page, png in zip(entries, pages, files):
                assert entry["language"] == language and entry["analysis"] == dict(version=2, **page)
                assert request(f"/{entry['id']}/image") == png
                assert size(png) == (page["width"], page["height"])
            if language == "epl":
                assert [size(png) for png in files] == [(384, 256), (640, 256)]
            if language == "zpl":
                assert [p["copy"] for p in pages] == [1, 2]
            print("PASS D01/D11", language, [size(png) for png in files])


def snapshot(database, version):
    # macOS SQLite can require writable access to create a WAL index after
    # shutdown. Only open an existing fixture, and disallow application writes.
    db = sqlite3.connect(database.as_uri() + "?mode=rw", uri=True)
    try:
        db.execute("PRAGMA query_only=ON")
        assert db.execute("PRAGMA user_version").fetchone() == (version,)
        assert db.execute("PRAGMA quick_check").fetchone() == ("ok",)
        return (db.execute("SELECT id,state,revision,body FROM jobs ORDER BY id").fetchall(),
                db.execute("SELECT * FROM settings ORDER BY id").fetchall())
    finally:
        db.close()


def check_low_space(base, current, profile, rows):
    # Never reserve space outside a dedicated, small and empty test mount.
    if (not Path("/.dockerenv").exists() or not base.is_mount() or any(base.iterdir())
            or subprocess.check_output(["stat", "-f", "-c", "%T", base]).strip() != b"tmpfs"
            or not (2 << 20) <= shutil.disk_usage(base).total <= (32 << 20)):
        raise ValueError("Expected an empty 2-32 MiB Docker tmpfs")
    with tempfile.TemporaryDirectory(dir=base) as folder:
        copy = Path(folder) / "profile"
        shutil.copytree(profile, copy)
        database = copy / "printer.sqlite3"
        assert snapshot(database, 2) == rows
        with tempfile.TemporaryFile(dir=folder) as reservation:
            os.posix_fallocate(reservation.fileno(), 0, shutil.disk_usage(base).free - database.stat().st_size)
            refused = subprocess.run([current / DAEMON, "--data-dir", copy, "history"],
                                     capture_output=True, timeout=30)
            assert refused.returncode != 0 and b"Insufficient disk space" in refused.stderr, refused.stderr
        assert snapshot(database, 2) == rows and not list(copy.glob("printer-v2-*.sqlite3"))
        subprocess.run([current / DAEMON, "--data-dir", copy, "history"],
                       check=True, capture_output=True, timeout=30)
        assert snapshot(database, 5) == rows
        backup, = copy.glob("printer-v2-*.sqlite3")
        assert snapshot(backup, 2) == rows
        print("PASS J08 backup blocked by low space, original rows retained on retry")


def check_prior_hold(work, current, legacy, migration_tmpfs):
    directory = work / "prior-hold"
    directory.mkdir()
    host = Host(directory, legacy)
    # The v1 engine only knows the declared sheet is too wide. Its generic
    # decision must not authorize a label missing an entire barcode.
    old = host.deliver("old-risk", MISSING.replace(b"q480", b"q640"), "held")
    assert old["lifecycle"]["warnings"][0]["warning"]["code"] == "media.clip_risk"
    host.idle()
    database = host.state / "printer.sqlite3"
    rows = snapshot(database, 2)
    if migration_tmpfs:
        check_low_space(migration_tmpfs.resolve(), current, host.state, rows)
    shutil.copy2(current / DAEMON, directory / DAEMON)
    shutil.copy2(legacy / ENGINE, directory / ENGINE)
    host.directory = directory
    task = old["id"]
    before = host.read("job", task)
    assert snapshot(database, 5) == rows
    backup, = host.state.glob("printer-v2-*.sqlite3")
    assert snapshot(backup, 2) == rows
    rev = str(before["lifecycle"]["revision"])
    assert host.run("approve", task, "--revision", rev).returncode != 0
    host.idle()
    assert host.read("job", task) == before
    assert not any(Path(host.config["output_dir"]).iterdir())
    host.directory = current
    host.read("resolve", task, "--revision", rev, "--decision", "retry-current")
    host.idle()
    reviewed = host.read("job", task)
    assert reviewed["state"] == "held" and reviewed["lifecycle"]["hold"] == "approval"
    assert reviewed["lifecycle"]["report"]["summary"]["outside_barcodes"] == 1
    assert reviewed["lifecycle"].get("confirmation") is None
    new_rev = str(reviewed["lifecycle"]["revision"])
    assert host.run("approve", task, "--revision", new_rev).returncode != 0
    host.read("approve", task, "--revision", new_rev, "--accept-missing-barcodes")
    host.idle()
    saved = host.read("job", task)
    assert saved["state"] == "saved" and len(saved["output_files"]) == 1
    assert saved["lifecycle"]["confirmation"]["consent"] == "missing_barcodes"
    print("PASS J06/J08 old approval refused, missing symbol reviewed on the same task")


def pairs(work, current, legacy):
    # The old baseline must support both optional v1 job capabilities.
    for modern_host in (False, True):
        for modern_engine in (False, True):
            directory = work / f"pair-{int(modern_host)}-{int(modern_engine)}"
            directory.mkdir()
            shutil.copy2((current if modern_host else legacy) / DAEMON, directory / DAEMON)
            shutil.copy2((current if modern_engine else legacy) / ENGINE, directory / ENGINE)
            host = Host(directory, directory)
            assert "job_media_v1" in host.identity["capabilities"]
            assert ("job_diagnostics_v2" in host.identity["capabilities"]) == modern_engine
            preview, task = directory / "preview", directory / "task.json"
            source = directory / "check.epl"
            source.write_bytes(CLEAN)
            settings = dict(host.config, job_policy=dict(paper="follow", clock_unix_ms=0))
            task.write_text(json.dumps(dict(input=str(source), kind="epl", settings=settings)))
            command = host.run("preview", "--request", task, "--output", preview)
            assert command.returncode == 0, command.stderr
            assert size((preview / "page-1.png").read_bytes()) == (384, 256)
            assert (preview / "analysis.json").exists() == (modern_host and modern_engine)
            if modern_host and not modern_engine:
                job = host.deliver("needs-v2", CLEAN, "held", "follow")
                assert job["lifecycle"]["hold"] == "dependency"
                assert not any(Path(host.config["output_dir"]).iterdir())
            else:
                job = host.deliver("follow", CLEAN, "saved", "follow")
                assert size(Path(job["output_files"][0]).read_bytes()) == (384, 256)
            host.idle()
            if modern_host:
                downgrade = subprocess.run([legacy / DAEMON, "--data-dir", host.state, "history"],
                                           env=host.env, capture_output=True, timeout=30)
                assert downgrade.returncode != 0 and b"newer application version" in downgrade.stderr
            print("PASS D13/J08", directory.name, job["state"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--labelize", type=Path, help="Matching CLI built with serve and vector")
    parser.add_argument("--legacy-bin-dir", type=Path, help="Unmodified v1 host and v1 engine siblings")
    parser.add_argument("--migration-tmpfs", type=Path, help="Empty 2-32 MiB Docker tmpfs for backup refusal")
    args = parser.parse_args()
    if args.migration_tmpfs and not args.legacy_bin_dir:
        parser.error("--migration-tmpfs requires --legacy-bin-dir")
    current = args.bin_dir.resolve()
    with tempfile.TemporaryDirectory(prefix="studio-contract-") as temporary:
        work = Path(temporary).resolve()
        host = Host(work, current)
        try:
            check_host(host)
            check_integrity(host)
            check_off_sheet_only(host)
            check_quality(host)
            if args.labelize:
                compare_capture(host, args.labelize.resolve())
            if args.legacy_bin_dir:
                pairs(work, current, args.legacy_bin_dir.resolve())
                check_prior_hold(work, current, args.legacy_bin_dir.resolve(), args.migration_tmpfs)
        finally:
            if host.run("status").returncode == 0:
                host.run("stop")


if __name__ == "__main__":
    main()
