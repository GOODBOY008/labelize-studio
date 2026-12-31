import unittest

from release import adapter_revision


class AdapterRevisionTests(unittest.TestCase):
    def test_default_and_manual_rebuild(self):
        self.assertEqual(adapter_revision('1.15.0', None), 2)
        self.assertEqual(adapter_revision('1.15.0', 3), 3)
        self.assertEqual(adapter_revision('1.16.0', None), 3)
        self.assertEqual(adapter_revision('1.16.6', None), 3)
        self.assertEqual(adapter_revision('1.16.6', 4), 4)
        self.assertEqual(adapter_revision('1.16.7', None), 6)
        self.assertEqual(adapter_revision('1.16.8', None), 3)
        self.assertEqual(adapter_revision('9.0.0', None), 1)

    def test_disallow_aliases_and_invalid_revisions(self):
        for version, requested in [
            ('1.15.0', 1), ('1.16.0', 2),
            ('1.16.6', 1), ('1.16.6', 2),
            ('1.16.7', 5), ('1.16.8', 1), ('1.16.8', 2),
            ('9.0.0', 0), ('9.0.0', 100000),
        ]:
            with self.assertRaises(ValueError):
                adapter_revision(version, requested)
