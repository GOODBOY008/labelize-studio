#!/usr/bin/env python3
"""Gate engine promotion on real legacy host behavior in disposable profiles."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

SUFFIX = '.exe' if os.name == 'nt' else ''
HOST = 'labelize-printer-daemon' + SUFFIX
ENGINE = 'labelize-studio-engine' + SUFFIX


def legacy_cpcl():
    """Recover the exact 1.16.3 export without a second binary fixture."""
    blank = bytes(100)
    mark = bytes(42) + b'\xff' * 10 + bytes(48)
    job = (b'! 0 200 200 320 1\r\nPAGE-WIDTH 800\r\nBARCODE-TEXT OFF\r\nCG 100 320 0 0 '
           + blank * 64 + mark * 112 + blank * 144
           + b'\r\nBARCODE 128 2 3 80 79 80 ABC123\r\nPRINT\r\n')
    if hashlib.sha256(job).hexdigest() != '28edbbac1205d0c70ef3351c91cbde49d647ad7e8b43feaf12ec2fe2f9d18a32':
        raise ValueError('Frozen native job changed')
    return job


def verify_delivery(job, success, expected, added):
    if job.get('engine') != expected:
        raise ValueError('The host ran a different engine')
    files = {Path(f) for f in job['output_files']}
    if success:
        if job['state'] != 'saved' or len(files) != 1 or files != added:
            raise ValueError('Compatible document did not produce exactly one file')
    elif job['state'] not in ('failed', 'held') or files or added:
        raise ValueError('A host without the new confirmation UI published a damaged barcode')


def host_environment(root, home):
    env = dict(os.environ, HOME=str(root), CFFIXED_USER_HOME=str(root), XDG_CONFIG_HOME=str(root / 'config'),
               XDG_DATA_HOME=str(root / 'data'), LABELIZE_PRINTER_HOME=str(home))
    # The compatibility probe explicitly starts a long-lived 'serve' process.
    # An inherited supervisor marker makes historical daemons treat it as a
    # login launch and exit while the harness is still checking held jobs.
    env.pop('INVOCATION_ID', None)
    env.pop('XPC_SERVICE_NAME', None)
    return env


def pair(bundled, candidate):
    with tempfile.TemporaryDirectory(prefix='studio-pair-') as tmp:
        root = Path(tmp).resolve()
        home, output = root / 'profile', root / 'files'
        env = host_environment(root, home)
        for name in [HOST, ENGINE]:
            shutil.copy2(bundled / name, root / name)
        cmd = [root / HOST, '--data-dir', home]

        def run(*args):
            return subprocess.run(cmd + list(args), env=env, cwd=root, capture_output=True, timeout=90)

        def cli(*args):
            r = run(*args)
            if r.returncode:
                raise RuntimeError(r.stderr.decode(errors='replace'))
            return json.loads(r.stdout)

        info = root / 'candidate.json'
        subprocess.run([candidate, 'info', '--output', info], env=env, cwd=root, check=True, timeout=60)
        identity = json.loads(info.read_bytes())
        package = 'engine-p{protocol}-v{labelize_version}-r{revision}'.format(**identity)
        if Path(package).name != package:
            raise ValueError('Invalid engine package ID')
        dest = home / 'engines' / package
        dest.mkdir(parents=True)
        shutil.copy2(candidate, dest / ENGINE)
        (dest / 'installed.json').write_text(json.dumps(dict(
            identity=identity, binary_sha256=hashlib.sha256(candidate.read_bytes()).hexdigest())))
        service = subprocess.Popen(cmd + ['serve'], env=env, cwd=root, stdout=subprocess.DEVNULL)
        try:
            for _ in range(300):
                if service.poll() is not None:
                    raise RuntimeError('Historical daemon exited during startup')
                if run('status').returncode == 0:
                    break
                time.sleep(.1)
            original = cli('status')['engine']['identity']
            settings = cli('settings')
            if settings['setup_complete']:
                raise ValueError('Expected a disposable profile')
            settings.update(width_mm=100., height_mm=40., dpmm=8, output_dir=str(output), autostart=False)
            config = root / 'config.json'
            source = root / 'order.cpcl'
            unsafe = legacy_cpcl()
            safe = unsafe.replace(b'BARCODE 128 2 ', b'BARCODE 128 1 ')

            def submit(title, ok, engine):
                source.write_bytes(safe if ok else unsafe)
                before = {f for f in output.rglob('*') if f.is_file()}
                result = run('submit', source, '--wait', '--title', title)
                job, = [j for j in cli('status')['jobs'] if j['title'] == title]
                added = {f for f in output.rglob('*') if f.is_file()} - before
                # Receipts may live next to committed files.
                verify_delivery(job, ok, engine, {f for f in added if f.suffix in ('.pdf', '.png')})
                if (result.returncode == 0) != ok:
                    raise ValueError('Unexpected result from submit --wait')

            cli('engine', '--activate', package)
            if cli('status')['engine']['identity'] != identity:
                raise ValueError('Host rejected the candidate')
            for fmt, mode in [('png', 'raster'), ('pdf', 'vector')]:
                settings.update(format=fmt, render_mode=mode)
                config.write_text(json.dumps(settings))
                cli('settings', '--file', config)
                submit('unsafe-' + fmt, False, identity)
                submit('safe-' + fmt, True, identity)
            cli('engine', '--rollback')
            if cli('status')['engine']['identity'] != original:
                raise ValueError('Rollback did not restore the original engine')
            submit('restored', True, original)
            print('PASS', bundled.name, 'activation, protected exports, following jobs and rollback')
        finally:
            if service.poll() is None:
                service.terminate()
            service.wait(timeout=15)


if __name__ == '__main__':
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument('--candidate', type=Path, required=True)
    args.add_argument('--bundled', type=Path, action='append', required=True)
    options = args.parse_args()
    for directory in options.bundled:
        pair(directory.resolve(), options.candidate.resolve())
