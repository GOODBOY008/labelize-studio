#!/usr/bin/env python3
"""Exercise a real v0.6.1 profile and interrupted deliveries in a temporary home."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import struct
import subprocess
import tempfile
import time


def eventually(check, timeout=45):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if result := check():
            return result
        time.sleep(.1)
    raise TimeoutError(check.__name__)


def dimensions(job):
    path, = job['output_files']
    return struct.unpack('>II', Path(path).read_bytes()[16:24])


def digest(job):
    return hashlib.sha256(Path(job['output_files'][0]).read_bytes()).hexdigest()


def simulate_interruption(state, delivered, damaged):
    # The worker completed a rename before the v1 scheduler could record it.
    # Preserve both real receipts, then truncate just one PNG.
    with sqlite3.connect(state / 'printer.sqlite3') as db:
        assert db.execute('PRAGMA user_version').fetchone() == (1,)
        for job in [delivered, damaged]:
            record = dict(job, state='processing', page_count=0, output_files=[])
            db.execute('UPDATE jobs SET state=?,body=? WHERE id=?',
                       ('"processing"', json.dumps(record), job['id']))
    db.close()
    Path(damaged['output_files'][0]).write_bytes(b'\x89PNG\r\n\x1a\n')


def check_profile(home, previous, current):
    state = home / 'state'
    env = dict(os.environ, HOME=str(home), CFFIXED_USER_HOME=str(home),
               LABELIZE_PRINTER_HOME=str(state), XDG_CONFIG_HOME=str(home / 'config'),
               XDG_DATA_HOME=str(home / 'data'))
    suffix = '.exe' if os.name == 'nt' else ''

    def command(directory, *args):
        return [directory / ('labelize-printer-daemon' + suffix), '--data-dir', state, *args]

    def run(directory, *args):
        return subprocess.run(command(directory, *args), capture_output=True, text=True,
                              encoding='utf-8', env=env, timeout=60)

    def cli(directory, *args):
        result = run(directory, *args)
        if result.returncode:
            raise RuntimeError(result.stderr)
        return json.loads(result.stdout)

    source = home / 'item.epl'
    source.write_bytes(b'N\nq384\nQ256,24\nLO4,4,20,20\nP1\n')
    output = home / 'labels'
    service = subprocess.Popen(command(previous, 'serve'), env=env, stdout=subprocess.DEVNULL)
    try:
        eventually(lambda: run(previous, 'status').returncode == 0)
        settings = cli(previous, 'settings')
        assert not settings['setup_complete']
        # Leave login preferences unchanged. Neither program registers a queue.
        settings.update(width_mm=100., height_mm=60., output_dir=str(output), format='png')
        config = home / 'settings.json'
        config.write_text(json.dumps(settings), encoding='utf-8')
        cli(previous, 'settings', '--file', config)
        output.rmdir()
        output.write_bytes(b'foreign entry')
        submitted = cli(previous, 'submit', source)

        def failed_job():
            job = cli(previous, 'job', submitted['id'])
            return job if job['state'] == 'failed' else None

        failed = eventually(failed_job)
        assert failed['transport_complete'] and not failed['output_files']
        assert output.read_bytes() == b'foreign entry'
        output.unlink()
        output.mkdir()
        saved, delivered, damaged = [cli(previous, 'submit', source, '--wait') for _ in range(3)]
        originals = [saved, delivered, damaged, failed]
        assert all(dimensions(job) == (800, 480) for job in originals[:3])
        checksums = [digest(saved), digest(delivered)]
        assert run(current, 'history').returncode != 0
        assert run(current, 'submit', source, '--paper', 'follow').returncode != 0
        assert run(current, 'settings', '--file', config).returncode != 0
        assert len(cli(previous, 'status')['jobs']) == 4
        cli(current, 'stop')
        assert service.wait(timeout=15) == 0
        print('PASS v1 owns the profile until explicit shutdown')
    finally:
        if service.poll() is None:
            service.terminate()
            service.wait(timeout=15)
        time.sleep(2.2)

    simulate_interruption(state, delivered, damaged)
    history = cli(current, 'history')
    assert not history['raw_listening'] and not history['platform']['ipp_running']
    jobs = {j['id']: j for j in history['jobs']}
    assert set(jobs) == {j['id'] for j in originals}
    assert all(jobs[j['id']]['engine'] == j['engine'] for j in originals)
    assert [jobs[j['id']]['state'] for j in originals] == ['saved', 'saved', 'held', 'failed']
    assert history['notices']['reconciled'] == history['notices']['verify'] == 1
    assert [digest(saved), digest(delivered)] == checksums
    rejected = run(previous, 'serve')
    assert rejected.returncode != 0 and 'newer' in rejected.stderr
    print('PASS intact delivery reconciled, damaged delivery held, downgrade rejected')

    retry = cli(current, 'retry', failed['id'], '--wait')
    assert retry['state'] == 'saved' and retry['id'] == failed['id'] and retry['attempts'] == 2
    assert dimensions(retry) == (800, 480)
    follow = cli(current, 'submit', source, '--paper', 'follow', '--wait')
    assert dimensions(follow) == (384, 256)
    eventually(lambda: run(current, 'status').returncode != 0)
    assert len(list(output.iterdir())) == 5
    again = cli(current, 'history')
    assert len(again['jobs']) == 5 and again['held_count'] == 1
    assert len(list(state.glob('printer-v1-*.sqlite3'))) == 1
    print('PASS legacy retry 800 x 480, follow 384 x 256, no duplicate output or idle runner')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--previous-bin-dir', type=Path, required=True)
    parser.add_argument('--bin-dir', type=Path, default=Path('target/debug'))
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='studio-upgrade-') as tmp:
        check_profile(Path(tmp).resolve(), args.previous_bin_dir.resolve(), args.bin_dir.resolve())
