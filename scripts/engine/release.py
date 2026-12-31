#!/usr/bin/env python3
"""Discover upstream releases, pin an isolated build, and package protocol-1 engines."""
import argparse
import hashlib
import json
import os
import pathlib
import re
import subprocess
import tarfile
import tempfile
import tomllib
import urllib.error
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parents[2]


def api(path):
    headers = {'Accept': 'application/vnd.github+json', 'User-Agent': 'LabelizeStudio-engine-builder'}
    if os.environ.get('GH_TOKEN'):
        headers['Authorization'] = 'Bearer ' + os.environ['GH_TOKEN']
    with urllib.request.urlopen(urllib.request.Request('https://api.github.com/repos/' + path, headers=headers), timeout=30) as response:
        return json.load(response)


def version(value):
    if not re.fullmatch(r'(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)', value):
        raise ValueError('Expected a stable X.Y.Z version')
    return value


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def adapter_revision(candidate, requested):
    revisions = json.loads((ROOT / 'crates/engine/adapter-revisions.json').read_text())
    minimum = revisions.get(candidate, 1)
    revision = minimum if requested is None else requested
    if not minimum <= revision <= 99999:
        raise ValueError(f'Expected adapter revision {minimum} to 99999 for {candidate}')
    return revision


def discover(args):
    if args.locked:
        with (ROOT / 'crates/engine/Cargo.toml').open('rb') as source:
            pin = tomllib.load(source)['dependencies']['labelize']['version']
        if not pin.startswith('='):
            raise ValueError('Expected an exact Labelize version')
        candidate = version(pin[1:])
        write_outputs(candidate, adapter_revision(candidate, args.revision), True)
        return
    upstream = api('GOODBOY008/labelize/releases/' + ('tags/v' + version(args.version) if args.version else 'latest'))
    candidate = version(upstream['tag_name'].removeprefix('v'))
    if upstream['draft'] or upstream['prerelease']:
        raise ValueError('Only stable Labelize releases can be packaged')
    revision = adapter_revision(candidate, args.revision)
    tag = f'engine-p1-v{candidate}-r{revision}'
    try:
        existing = api('GOODBOY008/labelize-studio/releases/tags/' + tag)
        needed = existing['draft']
    except urllib.error.HTTPError as error:
        if error.code != 404:
            raise
        needed = True
    # A GitHub release can appear before cargo publish has finished.
    request = urllib.request.Request(f'https://crates.io/api/v1/crates/labelize/{candidate}', headers={'User-Agent': 'LabelizeStudio-engine-builder'})
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            crate = json.load(response)['version']
        needed = needed and not crate['yanked'] and crate['num'] == candidate
    except urllib.error.HTTPError as error:
        if error.code != 404:
            raise
        needed = False
    write_outputs(candidate, revision, needed)


def write_outputs(candidate, revision, needed):
    values = {'needed': str(needed).lower(), 'version': candidate,
              'tag': f'engine-p1-v{candidate}-r{revision}', 'revision': str(revision)}
    if os.environ.get('GITHUB_OUTPUT'):
        with open(os.environ['GITHUB_OUTPUT'], 'a', encoding='utf-8') as output:
            for key, value in values.items():
                output.write(f'{key}={value}\n')
    print(json.dumps(values))


def prepare(args):
    candidate = version(args.version)
    manifest = ROOT / 'crates/engine/Cargo.toml'
    content, count = re.subn(r'(?m)^(labelize = \{ version = ")=[^"]+(".*)$', rf'\g<1>={candidate}\2', manifest.read_text())
    if count != 1:
        raise ValueError('Expected one exact Labelize dependency')
    manifest.write_text(content)
    subprocess.run(['cargo', 'update', '-p', 'labelize', '--precise', candidate], cwd=ROOT, check=True)
    metadata = json.loads(subprocess.check_output(['cargo', 'metadata', '--format-version', '1', '--locked'], cwd=ROOT))
    resolved = [p['version'] for p in metadata['packages'] if p['name'] == 'labelize']
    if resolved != [candidate]:
        raise ValueError(f'Unexpected resolved Labelize dependencies: {resolved}')


def package(args):
    binary = pathlib.Path(args.binary).resolve()
    out = pathlib.Path(args.output).resolve()
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='engine-info-') as temporary:
        info = pathlib.Path(temporary) / 'engine.json'
        subprocess.run([str(binary), 'info', '--output', str(info)], check=True)
        identity = json.loads(info.read_text())
    if identity['protocol'] != 1 or not all(v in identity['design_versions'] for v in range(1, 6)):
        raise ValueError('Incompatible runtime metadata')
    required = {'detect', 'render', 'vector_pdf', 'preview', 'design_zpl', 'export_template',
                'job_media_v1', 'job_diagnostics_v1', 'job_diagnostics_v2', 'job_diagnostics_v3', 'job_diagnostics_v4',
                'bind_template_v3', 'bind_template_v4', 'device_capabilities_v1', 'device_feedback_v1', 'job_reasons_v1', 'job_declared_copies_v1'}
    if not required.issubset(identity['capabilities']):
        raise ValueError('Engine does not implement the job protocol')
    with (ROOT / 'crates/engine/Cargo.toml').open('rb') as stream:
        pinned = tomllib.load(stream)['dependencies']['labelize']['version']
    if pinned != '=' + version(identity['labelize_version']):
        raise ValueError('Engine identity differs from pinned SDK version')
    manifest = {'identity': identity, 'binary_sha256': sha(binary), 'source_commit': os.environ.get('GITHUB_SHA'), 'lock_sha256': sha(ROOT / 'Cargo.lock')}
    metadata = out / f"engine-{identity['target']}.json"
    metadata.write_text(json.dumps(manifest, indent=2) + '\n')
    archive = out / f"labelize-studio-engine-{identity['target']}.tar.gz"
    # Enumerate regular entries explicitly; never embed symlinks or host paths.
    with tarfile.open(archive, 'w:gz') as bundle:
        bundle.add(binary, arcname=binary.name, recursive=False)
        bundle.add(metadata, arcname='engine.json', recursive=False)
        bundle.add(ROOT / 'Cargo.lock', arcname='Cargo.lock', recursive=False)
        for source, destination in [(ROOT / 'LICENSE', 'LICENSE'), (ROOT / 'THIRD_PARTY_NOTICES.md', 'THIRD_PARTY_NOTICES.md')]:
            bundle.add(source, arcname=destination, recursive=False)
        licenses = ROOT / 'licenses'
        if not licenses.is_dir() or not (licenses / 'INDEX.md').is_file():
            raise ValueError('Run scripts/package/collect-licenses.py before packaging')
        for source in sorted(licenses.rglob('*')):
            if source.is_symlink():
                raise ValueError('License bundle contains a symlink')
            if source.is_file():
                bundle.add(source, arcname='licenses/' + source.relative_to(licenses).as_posix(), recursive=False)
    print(json.dumps({'tag': f"engine-p1-v{identity['labelize_version']}-r{identity['revision']}", 'archive': str(archive), 'metadata': str(metadata)}))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='command', required=True)
    discovery = commands.add_parser('discover')
    discovery.add_argument('--version', default='')
    discovery.add_argument('--locked', action='store_true', help='Build the checked-in pin for PR validation')
    discovery.add_argument('--revision', type=int)
    pin = commands.add_parser('prepare')
    pin.add_argument('--version', required=True)
    bundle = commands.add_parser('package')
    bundle.add_argument('--binary', required=True)
    bundle.add_argument('--output', default='dist/engine')
    args = parser.parse_args()
    {'discover': discover, 'prepare': prepare, 'package': package}[args.command](args)
