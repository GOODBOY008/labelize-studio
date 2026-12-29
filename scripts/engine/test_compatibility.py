import io
import json
from pathlib import Path
import unittest
from unittest.mock import patch
from argparse import Namespace
import urllib.error

from compatibility import legacy_cpcl, verify_delivery
from release import discover


class CompatibilityTests(unittest.TestCase):
    def test_upgrade_preserves_the_old_program(self):
        self.assertIn(b'BARCODE 128 2 3 80 79 80 ABC123', legacy_cpcl())

    def test_fail_closed_on_false_success_or_a_different_engine(self):
        identity = {'labelize_version': '1.16.4'}
        output = Path('label.pdf')
        saved = dict(engine=identity, state='saved', output_files=[str(output)])
        rejected = dict(engine=identity, state='failed', output_files=[])
        verify_delivery(saved, True, identity, {output})
        verify_delivery(rejected, False, identity, set())
        for job, ok, added in [(saved, False, {output}), (rejected, False, {output}),
                               (saved, True, set()), (rejected, True, set()),
                               (dict(rejected, engine={}), False, set())]:
            with self.assertRaises(ValueError):
                verify_delivery(job, ok, identity, added)

    def test_candidate_discovery_is_independent_of_promotion(self):
        version = '1.16.5'
        for request in (None, version):  # Scheduled latest or explicit workflow input.
            for published in (False, True):
                upstream = dict(tag_name='v' + version, draft=False, prerelease=False)
                absent = urllib.error.HTTPError('example', 404, 'missing', {}, None)
                response = io.BytesIO(json.dumps(dict(version=dict(num=version, yanked=False))).encode())
                with patch('release.api', side_effect=[upstream, dict(draft=False) if published else absent]), \
                        patch('release.urllib.request.urlopen', return_value=response), \
                        patch('release.write_outputs') as output:
                    discover(Namespace(locked=False, version=request, revision=None))
                    output.assert_called_once_with(version, 1, not published)
        workflow = (Path(__file__).resolve().parents[2] / '.github/workflows/engine.yml').read_text()
        self.assertIn('  publish:\n    needs: [discover, validate, compatibility]', workflow)
