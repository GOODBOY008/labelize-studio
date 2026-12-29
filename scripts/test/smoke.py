#!/usr/bin/env python3
"""Real daemon/RAW/IPP tests; never registers a system queue or login service."""
import argparse, errno, http.client, json, os, pathlib, signal, socket, struct, subprocess, tempfile, time

parser = argparse.ArgumentParser()
parser.add_argument('--profile', default='debug')
parser.add_argument('--target-dir', type=pathlib.Path, default=pathlib.Path('target'))
parser.add_argument('--skip-ipp', action='store_true')
parser.add_argument('--disk-full-dir', type=pathlib.Path, help='Dedicated small tmpfs for real ENOSPC testing')
args = parser.parse_args()
root = pathlib.Path(__file__).resolve().parents[2]
binary = root / args.target_dir / args.profile / ('labelize-printer-daemon.exe' if os.name == 'nt' else 'labelize-printer-daemon')

def eventually(fn, timeout=30):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            last = fn()
            if last: return last
        except (OSError, subprocess.SubprocessError): pass
        time.sleep(.1)
    raise AssertionError(f'Timed out: {last}')

def attribute(tag, name, value):
    name = name.encode()
    if isinstance(value, int): value = struct.pack('>i', value)
    else: value = value.encode()
    return bytes([tag]) + struct.pack('>H', len(name)) + name + struct.pack('>H', len(value)) + value

def ipp(port, title, data, mime, copies=1, per_set=None):
    body = b'\x02\x00\x00\x02\x00\x00\x00\x01\x01'
    for tag, key, value in [(0x47, 'attributes-charset', 'utf-8'), (0x48, 'attributes-natural-language', 'en'),
        (0x45, 'printer-uri', f'ipp://127.0.0.1:{port}/ipp/print'), (0x42, 'requesting-user-name', 'smoke'),
        (0x42, 'job-name', title), (0x49, 'document-format', mime)]: body += attribute(tag,key,value)
    body += b'\x02' + attribute(0x21, 'copies', copies)
    if per_set: body += attribute(0x21, 'job-pages-per-set', per_set)
    body += b'\x03' + data
    return ipp_request(port, body)

def ipp_request(port, body):
    connection = http.client.HTTPConnection('127.0.0.1', port, timeout=60)
    connection.request('POST', '/ipp/print', body, {'Content-Type': 'application/ipp'})
    response = connection.getresponse(); payload = response.read(); connection.close()
    assert response.status == 200, (response.status, payload)
    status = struct.unpack('>H', payload[2:4])[0]
    assert status < 0x100, (status, payload)
    return payload

def ipp_integer(payload, tag, name):
    key = attribute(tag, name, 0)[:-4]
    offset = payload.index(key) + len(key)
    return struct.unpack_from('>i', payload, offset)[0]

def check_ipp_result(port, reply, expected):
    # A successful Print-Job response can mean only that the job was accepted.
    job = ipp_integer(reply, 0x21, 'job-id')
    request = b'\x02\x00\x00\x09\x00\x00\x00\x02\x01'
    for tag, key, value in [(0x47, 'attributes-charset', 'utf-8'), (0x48, 'attributes-natural-language', 'en'),
        (0x45, 'printer-uri', f'ipp://127.0.0.1:{port}/ipp/print'), (0x21, 'job-id', job),
        (0x42, 'requesting-user-name', 'smoke')]:
        request += attribute(tag, key, value)
    def terminal():
        state = ipp_integer(ipp_request(port, request + b'\x03'), 0x23, 'job-state')
        return state if state >= 7 else None
    assert (state := eventually(terminal)) == expected, (job, state, expected)

def restart_ipp_with_long_history(cli, state, daemon, settings, failed):
    import sqlite3, uuid
    from datetime import datetime, timezone
    lost = subprocess.check_output([str(binary), '--data-dir', str(state),
        'begin-raster', 'ipp-interrupted', 'ipp-lost'], text=True).strip()
    with socket.create_connection(('127.0.0.1', settings['raw_port']), timeout=10) as live:
        live.sendall(b'^XA^FO8,8^GB8,8,2^FS')
        def raw_job():
            return next((j for j in cli('status')['jobs'] if j['state'] == 'receiving'
                         and j['source'] == 'raw-tcp'), None)
        raw = eventually(raw_job)
        # Receiving jobs can outlive the recent-history page. Fill intervening
        # history without running a thousand separate render processes.
        db = sqlite3.connect(state / 'printer.sqlite3', timeout=10)
        try:
            now = datetime.now(timezone.utc).isoformat()
            with db:
                for _ in range(1001):
                    record = dict(failed, id=str(uuid.uuid4()),
                                  created_at=now, updated_at=now)
                    db.execute('INSERT INTO jobs(id,state,created,body,revision) VALUES(?,?,?,?,?)',
                               (record['id'], json.dumps(record['state']), now, json.dumps(record),
                                record['lifecycle']['revision']))
        finally:
            db.close()

        ready = state / 'ipp-ready'
        pid = int(ready.read_text().strip())
        parent = subprocess.check_output(['ps', '-o', 'ppid=', '-p', str(pid)], text=True)
        if pid <= 1 or int(parent.strip()) != daemon.pid:
            raise AssertionError('Adapter PID does not belong to the smoke-test daemon')
        os.kill(pid, signal.SIGKILL)
        eventually(lambda: ready.read_text().strip() not in ('', str(pid)))
        interrupted = cli('job', lost)
        assert interrupted['state'] == 'failed', interrupted
        assert not interrupted['transport_complete'] and not interrupted['output_files']
        assert cli('status')['notices']['interrupted'] > 0
        active = cli('job', raw['id'])
        assert active['state'] == 'receiving', active
        live.sendall(b'^XZ')
    eventually(lambda: cli('job', raw['id'])['state'] == 'saved')
    print('PASS PAPPL restart fails old incomplete IPP work and preserves live RAW')

def review_raw(settings, work, config, cli):
    # Use the same loopback ZPL input as the Windows spooler. The second
    # page loses its entire barcode, while the rectangle on both pages fits.
    output = work / 'review-raw'
    fixed = dict(settings, output_dir=str(output), width_mm=60., height_mm=40., dpmm=8,
                 job_policy=dict(paper='fixed', clock_unix_ms=None))
    config.write_text(json.dumps(fixed))
    cli('settings', '--file', str(config))

    def submit(data):
        previous = {j['id'] for j in cli('status')['jobs']}
        with socket.create_connection(('127.0.0.1', settings['raw_port']), timeout=10) as stream:
            stream.sendall(data)

        def result():
            return next((j for j in cli('status')['jobs']
                         if j['source'] == 'raw-tcp' and j['id'] not in previous
                         and j['state'] in ('held', 'failed', 'saved')), None)
        return eventually(result)

    rect = b'^XA^PW640^LL320^FO10,10^GB80,24,24^FS'
    clean = rect + b'^XZ'
    missing = rect + b'^FO520,30^BY2^BCN,50,N,N,N^FDABC^FS^XZ'
    try:
        oversized = b'^XA^FO30,30^B7N,5,2,3,3,Y^FD123456789012345^FS^PQ2^XZ'
        rejected = submit(clean + oversized + clean)
        assert rejected['state'] == 'failed' and 'PDF417' in rejected['error'], rejected
        assert rejected['transport_complete'] and not rejected['output_files']
        assert not any(output.iterdir())
        print('PASS complete RAW job with a missing PDF417 batch fails without output')
        held = submit(clean + missing)
        assert held['state'] == 'held' and held['lifecycle']['hold'] == 'approval', held
        assert not held['output_files'] and not any(output.iterdir())
        report = cli('job', held['id'], '--report')
        assert report['pages'][0]['summary']['info'] == 1
        assert report['pages'][1]['summary']['outside_barcodes'] == 1
        saved = submit(clean)
        assert saved['state'] == 'saved' and len(saved['output_files']) == 1, saved
        assert cli('job', held['id']) == held
        cli('approve', held['id'], '--revision', str(held['lifecycle']['revision']),
            '--accept-missing-barcodes')

        def finished(task_id):
            task = cli('job', task_id)
            return task if task['state'] in ('saved', 'failed', 'held') else None
        result = eventually(lambda: finished(held['id']))
        assert result['state'] == 'saved' and len(result['output_files']) == 2, result
        assert result['lifecycle']['confirmation']['consent'] == 'missing_barcodes'
        ref = pathlib.Path(saved['output_files'][0]).read_bytes()
        assert struct.unpack('>II', ref[16:24]) == (480, 320)
        assert all(pathlib.Path(path).read_bytes() == ref for path in result['output_files'])
        print('PASS RAW ZPL missing barcode waits, next job saves, explicit consent releases both pages')

        # One RAW submission can require both kinds of explicit consent. Count
        # physical copies independently and keep later jobs moving.
        damaged = (b'^XA^PW480^LL320^FO60,60^BY2^BCN,40,N,N,N^FDABC123^FS'
                   b'^FO80,60^GB20,20,20^FS^PQ2^XZ')
        before = set(output.iterdir())
        mixed = submit(damaged + missing)
        assert mixed['state'] == 'held' and not mixed['output_files']
        assert set(output.iterdir()) == before
        report = cli('job', mixed['id'], '--report')
        quality = report['quality']
        assert (quality['damaged_barcodes'], quality['missing_barcodes']) == (2, 1)
        assert [(p['copy'], p['copies'], p['damaged_barcodes']) for p in quality['pages']] == [
            (1, 2, 1), (2, 2, 1), (1, 1, 0)]
        assert submit(clean)['state'] == 'saved'
        control = set(output.iterdir())
        assert len(control - before) == 1
        approve = ('approve', mixed['id'], '--revision', str(mixed['lifecycle']['revision']))
        accept = ('--accept-missing-barcodes', '--accept-damaged-barcodes')
        for args in [(), (accept[0],), (accept[1],)]:
            try:
                cli(*approve, *args)
            except RuntimeError as error:
                assert all(flag in str(error) for flag in accept), error
            else:
                raise AssertionError('Incomplete consent accepted for a mixed-risk job')
            assert cli('job', mixed['id']) == mixed and set(output.iterdir()) == control
        cli(*approve, *accept)
        delivered = eventually(lambda: finished(mixed['id']))
        assert delivered['state'] == 'saved' and len(delivered['output_files']) == 3
        proof = delivered['lifecycle']['confirmation']
        assert proof['report_id'] == report['report_id'] and proof['consent'] == 'missing_and_damaged_barcodes'
        first, second, last = (pathlib.Path(p).read_bytes() for p in delivered['output_files'])
        assert first == second and first != last and last == ref
        assert len(set(output.iterdir()) - control) == 1
        print('PASS RAW mixed barcode risks require both decisions and publish one three-page batch')
    finally:
        config.write_text(json.dumps(settings))
        cli('settings', '--file', str(config))


with tempfile.TemporaryDirectory(prefix='labelize-smoke-') as temporary:
    work = pathlib.Path(temporary).resolve()
    state = work / 'state'
    log = open(work / 'daemon.log', 'w+', encoding='utf-8')
    daemon = subprocess.Popen([str(binary), '--data-dir', str(state), 'serve'], stdout=log, stderr=log)
    def cli(*command):
        result = subprocess.run([str(binary), '--data-dir', str(state), *command], capture_output=True, encoding='utf-8', timeout=360)
        if result.returncode: raise RuntimeError(result.stderr)
        return json.loads(result.stdout)
    def status():
        try: return cli('status')
        except RuntimeError: return None
    def finished(title):
        s = status()
        return next((j for j in s['jobs'] if j['title'] == title and j['state'] in ('saved','failed')), None) if s else None
    try:
        initial = eventually(status)
        settings = initial['settings']; settings.update(output_dir=str(work / '中文 output'), autostart=False, format='png')
        config = work / 'settings.json'; config.write_text(json.dumps(settings))
        cli('settings', '--file', str(config))
        job = cli('test-print', '--wait')
        assert job['state'] == 'saved' and job['page_count'] == 1
        assert pathlib.Path(job['output_files'][0]).is_file(), job['output_files']
        print('PASS headless daemon ZPL -> PNG')

        # Direct files share the queue/output worker; previews run in a separate
        # process and keep the same physical dimensions as output.
        examples = {
            'epl': b'N\nq400\nQ240,0\nA10,10,0,3,1,1,N,"Hello"\nP1\n',
            'tspl': b'SIZE 50 mm,30 mm\nCLS\nTEXT 10,10,"3",0,1,1,"Hello"\nPRINT 1\n',
            'cpcl': b'! 0 203 203 240 1\r\nPAGE-WIDTH 400\r\nTEXT 4 0 10 10 Hello\r\nPRINT\r\n',
            'dpl': b'\x02L\rD11\r1911A1000100010Hello\rE\r',
        }
        for language, payload in examples.items():
            source = work / ('label.' + language)
            source.write_bytes(payload)
            saved = cli('submit', str(source), '--wait')
            assert saved['state'] == 'saved' and saved['page_count'] == 1, saved
            preview_request = work / 'preview-request.json'
            preview_request.write_text(json.dumps(dict(input=str(source), kind=language, settings=settings)))
            preview_dir = work / ('preview-' + language)
            subprocess.run([str(binary), '--data-dir', str(state), 'preview', '--request', str(preview_request), '--output', str(preview_dir)], check=True, timeout=60)
            preview_pages = json.loads((preview_dir / 'pages.json').read_text())
            assert len(preview_pages) == 1 and preview_pages[0]['width'] > 0
        print('PASS direct EPL/TSPL/CPCL/DPL files and isolated preview workers')

        original_settings = dict(settings)
        settings.update(render_mode='vector', antialias=True, png_scale=2, format='pdf')
        config.write_text(json.dumps(settings)); cli('settings', '--file', str(config))
        native = work / 'vector.zpl'
        native.write_bytes(b'^XA^PW400^LL240^FO12,12^A0N,32,32^FDVector output^FS^FO12,70^GB160,60,3^FS^PQ2^XZ')
        saved = cli('submit', str(native), '--wait')
        assert saved['state'] == 'saved' and saved['page_count'] == 2 and len(saved['output_files']) == 1, saved
        assert saved['settings']['render_mode'] == 'vector' and saved['settings']['antialias'], saved
        assert pathlib.Path(saved['output_files'][0]).read_bytes().startswith(b'%PDF-')
        settings['format'] = 'png'
        config.write_text(json.dumps(settings)); cli('settings', '--file', str(config))
        for source, language, expected in [(native, 'zpl', (800, 480)),
                (root / 'examples/designer-showcase.labelize.json', 'design', (1632, 2432))]:
            saved = cli('submit', str(source), '--wait')
            assert saved['state'] == 'saved', saved
            data = pathlib.Path(saved['output_files'][0]).read_bytes()
            assert struct.unpack('>II', data[16:24]) == expected
            preview_request.write_text(json.dumps(dict(input=str(source), kind=language, settings=settings)))
            preview_dir = work / ('vector-preview-' + language)
            subprocess.run([str(binary), '--data-dir', str(state), 'preview', '--request', str(preview_request), '--output', str(preview_dir)], check=True, timeout=60)
            page = json.loads((preview_dir / 'pages.json').read_text())[0]
            assert (page['width'], page['height']) == expected
        settings = original_settings
        config.write_text(json.dumps(settings)); cli('settings', '--file', str(config))
        print('PASS vector PDF copies, per-job render settings, scaled antialiased ZPL/design PNG and preview workers')


        raw = socket.create_connection(('127.0.0.1', settings['raw_port']))
        for chunk in [b'^XA^PW400^LL240', b'^FO0,0^FDfirst^FS^PQ2', b'^XZ']:
            raw.sendall(chunk); time.sleep(.05)
        receiving = eventually(lambda: [j for j in cli('status')['jobs'] if j['source'] == 'raw-tcp'])
        assert len(receiving) == 1 and receiving[0]['state'] == 'receiving'
        raw.sendall(b'^XA^PW800^LL1200^FO0,0^FDsecond^FS^PQ1^XZ'); raw.close()
        raw_id = receiving[0]['id']
        complete = eventually(lambda: next((j for j in cli('status')['jobs'] if j['id'] == raw_id and j['state'] == 'saved'), None))
        assert complete['page_count'] == 3 and len(complete['output_files']) == 3
        print('PASS RAW fragmentation, EOF job boundary, mixed media, ^PQ once')

        review_raw(settings, work, config, cli)

        # A syntactically complete label does not prove a complete transport.
        for interrupt in ('reset', 'timeout'):
            with socket.create_connection(('127.0.0.1', settings['raw_port'])) as raw:
                raw.sendall(b'^XA^FO0,0^FDnever publish^FS^XZ')
                incoming = eventually(lambda: next((j for j in cli('status')['jobs']
                    if j['source'] == 'raw-tcp' and j['state'] == 'receiving'), None))
                if interrupt == 'reset':
                    raw.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER,
                                   struct.pack('hh' if os.name == 'nt' else 'ii', 1, 0))
                    raw.close()
                def interrupted():
                    record = cli('job', incoming['id'])
                    return record if record['state'] != 'receiving' else None
                failed = eventually(interrupted, timeout=60)
                assert failed['state'] == 'failed' and not failed['output_files'], failed
                assert not failed['transport_complete'] and failed['attempts'] == 0, failed
                try:
                    cli('retry', failed['id'])
                except RuntimeError:
                    assert cli('job', failed['id'])['state'] == 'failed'
                else:
                    raise AssertionError('Interrupted transport was retried')
                print(f'PASS RAW {interrupt} prevents publication and retry')

        malformed = work / 'broken.zpl'; malformed.write_bytes(b'^XA^FO0,0^FDpartial^FS')
        broken = cli('submit', str(malformed), '--title', 'incomplete')
        failed = eventually(lambda: finished('incomplete'))
        assert failed['state'] == 'failed' and not failed['output_files']
        assert (state / 'jobs' / broken['id'] / 'input.zpl').exists()
        print('PASS truncated ZPL fails with input retained')

        if args.disk_full_dir:
            limited = args.disk_full_dir.resolve()
            assert limited.is_dir() and not any(limited.iterdir()), 'Use an empty test-only tmpfs'
            ordinary_output = settings['output_dir']
            settings['output_dir'] = str(limited)
            config.write_text(json.dumps(settings)); cli('settings', '--file', str(config))
            filler = limited / 'fill-disk'
            try:
                with filler.open('wb', buffering=0) as f:
                    while True: f.write(b'x' * 4096)
            except OSError as error:
                assert error.errno == errno.ENOSPC, error
            disk_job = cli('test-print')
            def disk_failed():
                job = cli('job', disk_job['id'])
                return job if job['state'] == 'failed' else None
            failed = eventually(disk_failed)
            assert not failed['output_files'] and failed['transport_complete'], failed
            assert 'space' in failed['error'].lower(), failed
            filler.unlink()
            retried = cli('retry', disk_job['id'], '--wait')
            assert retried['id'] == disk_job['id'] and retried['state'] == 'saved'
            assert retried['attempts'] == 2
            for file in limited.iterdir():
                if file.is_dir():
                    import shutil
                    shutil.rmtree(file)
            settings['output_dir'] = ordinary_output
            config.write_text(json.dumps(settings)); cli('settings', '--file', str(config))
            print('PASS actual ENOSPC fails without committed output; same-ID retry saves after space is freed')

        if os.name != 'nt':
            crash_input = work / 'worker-crash.zpl'
            crash_input.write_bytes(b'^XA^PW816^LL1216^FO24,24^A0N,48,48^FDworker isolation^FS^PQ100^XZ')
            crash_job = cli('submit', str(crash_input), '--title', 'worker-crash')
            def worker_pid():
                for line in subprocess.check_output(['ps','-eo','pid,ppid,args'], text=True).splitlines()[1:]:
                    parts = line.split(None,2)
                    if len(parts) == 3 and parts[1] == str(daemon.pid) and 'worker '+crash_job['id'] in parts[2]: return int(parts[0])
                return None
            pid = eventually(worker_pid)
            os.kill(pid, signal.SIGKILL)
            retried = eventually(lambda: finished('worker-crash'), timeout=180)
            assert retried['transport_complete'] and retried['lifecycle']['automatic_retries'] == 1
            assert cli('status')['notices']['resumed'] >= 1
            assert retried['id'] == crash_job['id'] and retried['state'] == 'saved' and retried['page_count'] == 100
            assert retried['attempts'] == 2
            print('PASS worker crash recovery keeps the job ID and saves all 100 pages')

        # Restart the real service and verify committed output/history survives.
        daemon.terminate(); daemon.wait(timeout=10); time.sleep(2.2)
        daemon = subprocess.Popen([str(binary), '--data-dir', str(state), 'serve'], stdout=log, stderr=log)
        restarted = eventually(status)
        settings = restarted['settings']
        assert next(j for j in restarted['jobs'] if j['id'] == complete['id'])['output_files'] == complete['output_files']
        print('PASS service restart preserves saved output and history')

        if not args.skip_ipp:
            assert initial['platform']['ipp_running'], initial['platform']
            # An adapter whose disk is full must be able to fail a receiving
            # task through IPC even when it cannot produce a manifest.
            begun = subprocess.check_output([str(binary), '--data-dir', str(state),
                'begin-raster', 'manifest-write-failure', 'ipp-manifest-failure'], text=True).strip()
            failed = cli('abort-raster', begun, 'Manifest write failed: No space left on device')
            assert failed['state'] == 'failed' and not failed['transport_complete']
            print('PASS IPP manifest write failure leaves a failed task, not a stuck reception')
            fixture = work / 'raster-fixture'
            subprocess.run(['cc', str(root / 'native/ipp/fixture.c'), '-lcups', '-o', str(fixture)], check=True)
            cases = [
                ('pwg',8,2,None,4), ('pwg',1,1,None,2), ('urf',8,1,None,2),
                ('pwg',24,1,None,2), ('urf',24,1,None,2), ('pwg',8,2,1,2),
            ]
            for mode, bits, copies, per_set, expected in cases:
                title = f'{mode}-{bits}-{copies}-{per_set}'
                raster = work / 'fixture.ras'
                subprocess.run([str(fixture), str(raster), mode, str(bits)], check=True)
                result = ipp(settings['ipp_port'], title, raster.read_bytes(), 'image/urf' if mode == 'urf' else 'image/pwg-raster', copies, per_set)
                job = eventually(lambda: finished(title))
                assert job['state'] == 'saved', job
                check_ipp_result(settings['ipp_port'], result, 9)  # completed
                assert job['page_count'] == expected, job
                pages = job['input']['pages']
                assert abs(pages[0]['width_mm'] - 101.6) < .001 and abs(pages[1]['height_mm'] - 76.2) < .001, pages
                # Check PNG IHDR and unfiltered top-left pixels via the normalized spool.
                for i, page in enumerate(pages):
                    data = (state / 'jobs' / job['id'] / page['file']).read_bytes()
                    pixels = data.split(b'\n',3)[3]
                    expected_gray = (76, 150)[i % 2] if bits == 24 else (0, 64)[i % 2]
                    assert pixels[0] == (0 if bits == 1 else expected_gray), (title, i, pixels[0])
                print(f'PASS IPP {title}: {expected} pages, dimensions, order, polarity')
            ipp(settings['ipp_port'], 'truncated-raster', raster.read_bytes()[:-50], 'image/pwg-raster')
            job = eventually(lambda: finished('truncated-raster'))
            assert job['state'] == 'failed' and not job['output_files'], job
            print('PASS truncated raster does not become saved output')

            folder = work / 'blocked-ipp-output'
            folder.mkdir()
            config.write_text(json.dumps(dict(settings, output_dir=str(folder))))
            cli('settings', '--file', str(config))
            folder.rmdir()
            folder.write_bytes(b'keep')
            result = ipp(settings['ipp_port'], 'blocked-ipp', raster.read_bytes(), 'image/pwg-raster')
            job = eventually(lambda: finished('blocked-ipp'))
            assert job['state'] == 'failed' and not job['output_files'], job
            assert job['transport_complete'] and folder.read_bytes() == b'keep'
            check_ipp_result(settings['ipp_port'], result, 8)  # aborted
            config.write_text(json.dumps(settings))
            cli('settings', '--file', str(config))
            print('PASS IPP reports an aborted job when delivery fails')
            restart_ipp_with_long_history(cli, state, daemon, settings, failed)

        # A busy port does not take over an existing printer service on first run.
        second_state = work / 'second-state'
        second = subprocess.Popen([str(binary), '--data-dir', str(second_state), 'serve'], stdout=log, stderr=log)
        try:
            def second_status():
                r = subprocess.run([str(binary), '--data-dir', str(second_state), 'status'], capture_output=True, encoding='utf-8')
                return json.loads(r.stdout) if r.returncode == 0 else None
            second_info = eventually(second_status)
            assert second_info['settings']['raw_port'] != settings['raw_port']
            if not args.skip_ipp:
                assert second_info['settings']['ipp_port'] != settings['ipp_port']
            print('PASS first-run port conflicts select and persist distinct ports')
        finally:
            second.terminate(); second.wait(timeout=10)
    except Exception:
        log.flush(); log.seek(0); print(log.read())
        ipp_log = state / 'ipp.log'
        if ipp_log.exists(): print(ipp_log.read_text()[-10000:])
        raise
    finally:
        daemon.terminate(); daemon.wait(timeout=10); log.close()
        # Let the adapter's parent-liveness timer release ports before deleting state.
        time.sleep(2.2)
