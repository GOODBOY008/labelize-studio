#!/usr/bin/env bash
set -euo pipefail
[[ -f /.dockerenv ]]
version="$(python3 /build/scripts/package/version.py)"
package="/build/dist/labelize-studio_${version}_amd64.deb"
[[ "$(dpkg-deb --field "$package" Version)" == "$version" ]]
dpkg -i "$package"
mkdir -p /run/dbus
[ -e /run/dbus/system_bus_socket ] || dbus-daemon --system --fork
/usr/sbin/cupsd
export LABELIZE_PRINTER_HOME=/tmp/labelize-system-smoke
python3 - "$version" <<'PY'
import json,os,pathlib,subprocess,sys,time
cli='/opt/labelize-printer/labelize-printer-daemon'
def call(*args):
    r=subprocess.run([cli,*args],text=True,capture_output=True,check=True)
    return json.loads(r.stdout)
def stopped():
    for _ in range(150):
        if subprocess.run([cli,'status'],capture_output=True).returncode != 0: return
        time.sleep(.1)
    raise RuntimeError("Runner is still online")
def ready():
    for _ in range(150):
        try:
            snap=call('status')
            if snap['platform']['ipp_running']: return snap
        except subprocess.CalledProcessError: pass
        time.sleep(.2)
    raise RuntimeError("IPP adapter unavailable")

s=call('history')
assert s['version']==sys.argv[1] and not s['platform']['ipp_running'] and not s['raw_listening']
settings=s['settings'];settings.update(autostart=False,output_dir='/tmp/labelize-system-output',format='pdf')
p=pathlib.Path('/tmp/labelize-settings.json');p.write_text(json.dumps(settings))
call('settings','--file',str(p))
stopped()
# This queue exists only in the disposable CUPS server. Never repurpose
# another queue, even with a loopback URI and the default printer name.
foreign="socket://127.0.0.1:20010"
subprocess.run(['/usr/sbin/lpadmin','-p','LabelizePrinter','-E','-v',foreign,'-m','raw'],check=True)
assert subprocess.run([cli,'install'],capture_output=True).returncode!=0
stopped()
removed=call('uninstall')
assert not removed['platform']['queue_installed'] and not removed['settings']['setup_complete']
stopped()
assert foreign in subprocess.check_output(['lpstat','-v','LabelizePrinter'],text=True)
assert not call('settings')['setup_complete']
subprocess.run(['/usr/sbin/lpadmin','-x','LabelizePrinter'],check=True)
print('PASS idle installation and refusal to replace a foreign CUPS queue',flush=True)
# Exercise the rollback between a successful lpadmin and persisting the
# enabled profile. Only the disposable test service sees this failing shim.
shim=pathlib.Path('/tmp/simulate-login-failure')
shim.mkdir()
script=shim/'systemctl'
script.write_text('#!/bin/sh\necho "test failure" >&2\nexit 1\n')
script.chmod(0o755)
p.write_text(json.dumps(dict(settings,autostart=True)))
call('settings','--file',str(p))
result=subprocess.run([cli,'install'],capture_output=True,text=True,
    env=dict(os.environ,PATH=str(shim)+':'+os.environ['PATH'],XDG_CONFIG_HOME=str(shim)))
assert result.returncode and 'test failure' in result.stderr,result
stopped()
assert not call('settings')['setup_complete']
assert not (shim/'systemd/user/labelize-printer.service').exists()
assert subprocess.run(['lpstat','-p','LabelizePrinter'],capture_output=True).returncode!=0
p.write_text(json.dumps(settings))
call('settings','--file',str(p))
print('PASS failed login registration rolls back both the queue and user unit',flush=True)
s=call('install')
assert s['platform']['queue_installed'] and s['platform']['ipp_running'] and not s['raw_listening'],s
url=subprocess.check_output(['lpstat','-v','LabelizePrinter'],text=True)
subprocess.run(['dbus-run-session','--','python3','scripts/test/linux-update-printer.py',sys.argv[1]],check=True,timeout=100)
assert not ready()['raw_listening']
call('stop');stopped()
# Occupy both saved endpoints before the daemon starts. The managed Unix
# queue uses IPP only. The explicit diagnostic mode also exercises the
# Windows RAW receive path on a real socket.
import socket
def occupied(port):
    blocker=socket.socket()
    blocker.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
    blocker.bind(('127.0.0.1',port))
    blocker.listen()
    return blocker

def booted():
    for _ in range(150):
        try: return call('status')
        except subprocess.CalledProcessError: time.sleep(.1)
    raise RuntimeError('No live scheduler')

with occupied(s['settings']['ipp_port']):
    with open('/build/.cache/recover-ipp.log','w') as log:
        recovering=subprocess.Popen([cli,'run'],stdout=log,stderr=log)
    conflict=booted()
    assert conflict['platform']['queue_installed'] and not conflict['platform']['ipp_running']
    assert conflict['settings']['ipp_port']==s['settings']['ipp_port']
assert not ready()['raw_listening']
assert recovering.poll() is None
print('PASS managed IPP resumes after initial port conflict without a restart',flush=True)
call('stop'); assert recovering.wait(timeout=15)==0
with occupied(s['settings']['raw_port']):
    with open('/build/.cache/recover-raw.log','w') as log:
        diagnostic=subprocess.Popen([cli,'serve'],stdout=log,stderr=log)
    assert not booted()['raw_listening']
for _ in range(100):
    if call('status')['raw_listening']: break
    time.sleep(.1)
else: raise RuntimeError('RAW listener never recovered')
assert call('settings')['raw_port']==s['settings']['raw_port']
assert diagnostic.poll() is None
call('stop'); assert diagnostic.wait(timeout=15)==0
print('PASS RAW resumes on its original port after an initial bind failure',flush=True)
with open('/build/.cache/linux-system-daemon.log','w') as log:
    daemon=subprocess.Popen([cli,'run'],stdout=log,stderr=log)
s=ready()
assert s['platform']['queue_installed'] and not s['raw_listening']
assert subprocess.check_output(['lpstat','-v','LabelizePrinter'],text=True)==url
print('PASS verified queue resumes at its original endpoint',flush=True)
source=call('test-print','--wait')
subprocess.run(['lp','-d','LabelizePrinter','-n','2','-o','media=na_index-4x6_4x6in',source['output_files'][0]],check=True)
for _ in range(300):
    jobs=[j for j in call('status')['jobs'] if j['source'].startswith('ipp:')]
    if jobs and jobs[0]['state'] in ('failed','saved'): break
    time.sleep(.2)
else: raise RuntimeError('System print did not finish')
j=jobs[0];assert j['state']=='saved',j
assert j['page_count']==2,j
assert len(j['output_files'])==1 and pathlib.Path(j['output_files'][0]).is_file(),j
for page in j['input']['pages']:
    assert abs(page['width_mm']-101.6)<.02 and abs(page['height_mm']-152.4)<.02,page
pathlib.Path('/build/.cache/linux-system-job.json').write_text(json.dumps(j,indent=2))
print('PASS installed DEB: CUPS queue -> real PDF filter -> PAPPL -> 2-page PDF, 101.6 x 152.4 mm',flush=True)
removed=call('uninstall')
assert not removed['settings']['setup_complete'] and not removed['platform']['ipp_running'] and not removed['raw_listening']
assert daemon.wait(timeout=15)==0
stopped()
assert call('job',j['id'])['state']=='saved'
assert not call('uninstall')['settings']['setup_complete']
stopped()
PY
if lpstat -p LabelizePrinter >/dev/null 2>&1; then echo 'Queue was not removed' >&2; exit 1; fi
dpkg -r labelize-printer
test -s "$LABELIZE_PRINTER_HOME/printer.sqlite3"
echo 'PASS installed package queue removal, daemon stop and DEB removal'
