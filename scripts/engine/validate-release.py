#!/usr/bin/env python3
"""Fail publication unless every supported platform has one matching package."""
import hashlib
import json
import pathlib
import os
import sys
import tarfile

root = pathlib.Path(sys.argv[1])
tag = sys.argv[2]
targets = ['aarch64-apple-darwin', 'x86_64-apple-darwin', 'x86_64-pc-windows-msvc', 'x86_64-unknown-linux-gnu']
expected = {f'engine-{target}.json' for target in targets} | {f'labelize-studio-engine-{target}.tar.gz' for target in targets}
assert {file.name for file in root.iterdir()} == expected, 'Incomplete or unexpected release assets'
for target in targets:
    manifest = json.loads((root / f'engine-{target}.json').read_text())
    identity = manifest['identity']
    if os.environ.get('GITHUB_SHA'):
        assert manifest['source_commit'] == os.environ['GITHUB_SHA'], 'Adapter commit mismatch'
    assert manifest['lock_sha256'] == hashlib.sha256(pathlib.Path('Cargo.lock').read_bytes()).hexdigest(), 'Build lock mismatch'
    assert identity['target'] == target
    # A branch can test each operation in isolation. Publishing an adapter
    # that can only check some design exits would expose unsafe fallbacks.
    if os.environ.get('GITHUB_EVENT_NAME') != 'pull_request':
        required = {'design_output_v1', 'bound_output_v1', 'template_export_v1'}
        if not required <= set(identity['capabilities']):
            raise ValueError(f'Incomplete design coverage on {target}')
    assert identity['protocol'] == 1 and set(range(1, 6)) <= set(identity['design_versions'])
    assert {'job_media_v1', 'job_diagnostics_v1', 'job_diagnostics_v2', 'job_diagnostics_v3', 'job_diagnostics_v4',
            'bind_template_v3', 'bind_template_v4', 'device_capabilities_v1', 'job_reasons_v1', 'job_declared_copies_v1'} <= set(identity['capabilities'])
    assert f"engine-p{identity['protocol']}-v{identity['labelize_version']}-r{identity['revision']}" == tag
    binary = 'labelize-studio-engine' + ('.exe' if 'windows' in target else '')
    with tarfile.open(root / f'labelize-studio-engine-{target}.tar.gz') as archive:
        assert json.load(archive.extractfile('engine.json')) == manifest
        assert hashlib.sha256(archive.extractfile('Cargo.lock').read()).hexdigest() == manifest['lock_sha256']
        assert hashlib.sha256(archive.extractfile(binary).read()).hexdigest() == manifest['binary_sha256']
print('Verified four engine packages and manifests')
