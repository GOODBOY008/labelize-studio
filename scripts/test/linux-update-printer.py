#!/usr/bin/env python3
"""Run only inside the disposable, installed-DEB CUPS test."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import uuid


def eventually(check, timeout=30):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(.1)
    raise TimeoutError(check.__name__)


def status(state):
    result = subprocess.run([daemon, '--data-dir', state, 'status'],
                            capture_output=True, timeout=8)
    return json.loads(result.stdout) if result.returncode == 0 else None


def verify(state, registered, env):
    state.mkdir(exist_ok=True)
    (state / 'desktop.json').write_text('{"automatic_updates":false}')
    pending = state / 'update-pending.json'
    ticket = dict(id=str(uuid.uuid4()), data_dir=str(state), parent=os.getpid(),
                  app=str(desktop), plan=dict(source='Package', version=sys.argv[1],
                  installer=None, manual=True), phase='verify', error=None)
    pending.write_text(json.dumps(ticket))
    app = subprocess.Popen([desktop], env=dict(env, LABELIZE_PRINTER_HOME=str(state)))
    try:
        def verified():
            assert app.poll() is None
            return not pending.exists()

        eventually(verified)
        if registered:
            def listening():
                assert app.poll() is None
                current = status(state)
                return current and current['platform']['queue_installed'] and current['platform']['ipp_running']

            eventually(listening)
        else:
            time.sleep(1.5)
            assert app.poll() is None and status(state) is None
            assert not (state / 'ipc.token').exists()
    finally:
        if app.poll() is None:
            app.terminate()
            app.wait(timeout=10)


profile = Path('/tmp/labelize-system-smoke')
if not Path('/.dockerenv').exists() or os.environ.get('LABELIZE_PRINTER_HOME') != str(profile):
    raise RuntimeError('Use linux-system-smoke.sh in its disposable container')
desktop = Path('/opt/labelize-printer/labelize-printer')
daemon = desktop.with_name('labelize-printer-daemon')
subprocess.run([daemon, 'stop'], check=True, timeout=10, capture_output=True)
eventually(lambda: status(profile) is None)
with tempfile.TemporaryDirectory() as directory:
    # Let the initial workspace read observe the pending marker before the
    # real package-manager receipt completes verification.
    wrapper = Path(directory) / 'dpkg-query'
    wrapper.write_text('#!/bin/sh\nsleep 1\nexec /usr/bin/dpkg-query "$@"\n')
    wrapper.chmod(0o700)
    display = subprocess.Popen(['Xvfb', '-displayfd', '1', '-screen', '0', '1280x900x24',
                                '-nolisten', 'tcp'], stdout=subprocess.PIPE, text=True)
    try:
        env = dict(os.environ, DISPLAY=':' + display.stdout.readline().strip(),
                   LIBGL_ALWAYS_SOFTWARE='1', XDG_RUNTIME_DIR=directory,
                   PATH=directory + ':' + os.environ['PATH'])
        subprocess.run(['dbus-update-activation-environment', 'DISPLAY', 'XDG_RUNTIME_DIR',
                        'LIBGL_ALWAYS_SOFTWARE'], env=env, check=True)
        verify(Path(directory) / 'ordinary', False, env)
        verify(profile, True, env)
    finally:
        display.terminate()
        display.wait(timeout=10)
print('PASS verified update resumes an installed IPP queue and leaves ordinary profiles offline')
