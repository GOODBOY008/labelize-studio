import hashlib
import json
import pathlib
import tempfile
import unittest
from unittest.mock import patch

from publish import RELEASES, publish

TAG = 'engine-p1-v1.13.0-r2'
COMMIT = 'a' * 40


class Host:
    """A draft can be queried by pending tag in GraphQL, and by numeric ID in REST."""

    def __init__(self, release=None, ref=None):
        self.release = release
        self.ref = ref
        self.writes = []
        self.bad_digest = False

    def gh(self, *args):
        if args[:2] == ('api', 'graphql'):
            pending = None if self.release is None else {'databaseId': 42, 'isDraft': self.release['draft']}
            return json.dumps({'data': {'repository': {'release': pending, 'ref': self.ref}}})
        if args == ('api', f'{RELEASES}/42'):
            return json.dumps(self.release)
        if args[:4] == ('api', '--method', 'POST', RELEASES):
            assert self.release is None and 'draft=true' in args and 'make_latest=false' in args
            self.writes.append('create')
            self.release = {'id': 42, 'draft': True, 'tag_name': TAG, 'target_commitish': COMMIT, 'assets': []}
            return json.dumps(self.release)
        if args[:2] == ('release', 'upload'):
            self.writes.append('upload')
            self.release['assets'] = []
            for name in args[args.index('--clobber') + 1:]:
                file = pathlib.Path(name)
                self.release['assets'].append({
                    'name': file.name, 'size': file.stat().st_size, 'state': 'uploaded',
                    'digest': 'bad' if self.bad_digest else 'sha256:' + hashlib.sha256(file.read_bytes()).hexdigest(),
                })
            return ''
        if args[:4] == ('api', '--method', 'PATCH', f'{RELEASES}/42'):
            assert 'draft=false' in args and 'make_latest=false' in args
            self.writes.append('publish')
            self.release['draft'] = False
            return '{}'
        raise AssertionError(f'Unexpected command: {args}')


class PublishTests(unittest.TestCase):
    def run_publish(self, host):
        with tempfile.TemporaryDirectory() as directory, patch('publish.gh', host.gh):
            path = pathlib.Path(directory)
            (path / 'SHA256SUMS').write_text('example')
            publish(path, TAG, COMMIT)

    def test_create_and_resume(self):
        fresh = Host()
        self.run_publish(fresh)
        self.assertEqual(fresh.writes, ['create', 'upload', 'publish'])

        previous = dict(fresh.release, draft=True)
        resumed = Host(previous)
        self.run_publish(resumed)
        self.assertEqual(resumed.writes, ['upload', 'publish'])

        for release in [fresh.release, dict(previous, target_commitish='b' * 40)]:
            host = Host(release)
            with self.assertRaises(ValueError):
                self.run_publish(host)
            self.assertEqual(host.writes, [])

    def test_ref_conflict_before_creation(self):
        host = Host(ref={'target': {'__typename': 'Commit', 'oid': 'b' * 40}})
        with self.assertRaisesRegex(ValueError, 'source commit'):
            self.run_publish(host)
        self.assertEqual(host.writes, [])

    def test_bad_upload_remains_a_draft(self):
        host = Host()
        host.bad_digest = True
        with self.assertRaisesRegex(ValueError, 'asset verification'):
            self.run_publish(host)
        self.assertEqual(host.writes, ['create', 'upload'])
        self.assertTrue(host.release['draft'])
