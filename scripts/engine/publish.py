#!/usr/bin/env python3
"""Verify staged release assets before publishing off the Studio latest channel."""
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys

REPO = 'GOODBOY008/labelize-studio'
RELEASES = f'repos/{REPO}/releases'
# Drafts have a pending tag and cannot be found by REST /releases/tags/{tag}.
LOOKUP = '''query($tag:String!,$ref:String!){
  repository(owner:"GOODBOY008",name:"labelize-studio"){
    release(tagName:$tag){databaseId isDraft}
    ref(qualifiedName:$ref){target{oid __typename}}
  }
}'''


def gh(*args):
    return subprocess.check_output(['gh', *args], text=True)


def lookup(tag, commit):
    data = json.loads(gh('api', 'graphql', '-f', f'query={LOOKUP}', '-f', f'tag={tag}',
                         '-f', f'ref=refs/tags/{tag}'))['data']['repository']
    if data['ref']:
        obj = data['ref']['target']
        kind, sha = obj['__typename'].lower(), obj['oid']
        while kind == 'tag':
            obj = json.loads(gh('api', f'repos/{REPO}/git/tags/{sha}'))['object']
            kind, sha = obj['type'], obj['sha']
        if kind != 'commit' or sha != commit:
            raise ValueError('Existing engine tag belongs to a different source commit')
    release = data['release']
    if release:
        if not release['isDraft']:
            raise ValueError('Engine release is already published')
        draft = json.loads(gh('api', f"{RELEASES}/{release['databaseId']}"))
        if not draft['draft'] or draft['tag_name'] != tag or draft['target_commitish'] != commit:
            raise ValueError('Engine draft belongs to a different tag or source commit')
    return release


def verify_assets(files, release):
    assets = {asset['name']: asset for asset in release['assets']}
    if len(assets) != len(release['assets']) or assets.keys() != {f.name for f in files}:
        raise ValueError('Unexpected, missing or duplicate release assets')
    for file in files:
        asset = assets[file.name]
        if (asset['state'] != 'uploaded' or asset['size'] != file.stat().st_size or
                asset.get('digest') != 'sha256:' + hashlib.sha256(file.read_bytes()).hexdigest()):
            raise ValueError(f'Uploaded asset verification failed: {file.name}')


def publish(directory, tag, commit):
    if (not re.fullmatch(r'engine-p1-v[0-9]+\.[0-9]+\.[0-9]+-r[1-9][0-9]*', tag)
            or not re.fullmatch(r'[0-9a-f]{40}', commit)):
        raise ValueError('Invalid engine tag or source commit')
    release = lookup(tag, commit)
    if release:
        release_id = release['databaseId']
    else:
        draft = json.loads(gh('api', '--method', 'POST', RELEASES, '-f', f'tag_name={tag}',
                              '-f', f'target_commitish={commit}', '-f', f'name={tag}', '-F', 'draft=true',
                              '-f', 'make_latest=false', '-f', 'body=Compatible Labelize rendering engine for Studio. '
                              'Install through Settings → Software update.'))
        release_id = draft['id']

    files = sorted(directory.iterdir())
    gh('release', 'upload', tag, '--repo', REPO, '--clobber', *map(str, files))
    resource = f'{RELEASES}/{release_id}'
    verify_assets(files, json.loads(gh('api', resource)))
    # Recheck the pending tag and draft immediately before making it visible.
    current = lookup(tag, commit)
    if not current or current['databaseId'] != release_id:
        raise ValueError('Engine release changed during upload')
    gh('api', '--method', 'PATCH', resource, '-F', 'draft=false', '-f', 'make_latest=false')


if __name__ == '__main__':
    publish(pathlib.Path(sys.argv[1]), sys.argv[2], os.environ['GITHUB_SHA'])
    print('Published verified engine packages without replacing the Studio latest release')
