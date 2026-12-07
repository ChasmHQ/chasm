"""Offline regression tests for the portable skill validator."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


PACKAGE = Path(__file__).resolve().parents[1]


class ValidatorTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.sandbox = Path(self.temp.name)
        self.package = self.sandbox / 'relocated' / 'chasm-bugbounty'
        shutil.copytree(PACKAGE, self.package, ignore=shutil.ignore_patterns('__pycache__', '*.pyc'))
        self.manifest_path = self.package / 'references' / 'source-manifest.json'
        self.manifest = json.loads(self.manifest_path.read_text(encoding='utf-8'))

    def save_manifest(self):
        self.manifest_path.write_text(json.dumps(self.manifest, indent=2), encoding='utf-8')

    def validate(self, *args, expected=0):
        result = subprocess.run(
            [sys.executable, '-I', str(self.package / 'scripts' / 'validate_skill.py'), *map(str, args)],
            cwd=self.sandbox, text=True, capture_output=True, check=False,
        )
        self.assertEqual(result.returncode, expected, (result.stdout, result.stderr))
        self.assertEqual(result.stderr, '', result.stderr)
        payload = json.loads(result.stdout)
        self.assertEqual(payload['status'], 'passed' if expected == 0 else 'failed')
        return payload

    def fixture_source(self):
        source = self.sandbox / 'source'
        for item in self.manifest['files']:
            path = source / item['path']
            path.parent.mkdir(parents=True, exist_ok=True)
            data = (self.package / self.manifest['bundledDocumentation']['destination']).read_bytes() if item['path'] == self.manifest['bundledDocumentation']['source'] else ('fixture ' + item['path']).encode()
            path.write_bytes(data)
            item['sha256'] = hashlib.sha256(data).hexdigest()
        self.save_manifest()
        return source

    def test_relocated_package_and_both_capture_states(self):
        for state in (False, True):
            with self.subTest(dirty=state):
                self.manifest['workingTreeHasUncommittedSnapshotFiles'] = state
                self.save_manifest()
                result = self.validate()
                self.assertFalse(result['sourceHashesChecked'])
        self.manifest['workingTreeHasUncommittedSnapshotFiles'] = 'false'
        self.save_manifest()
        self.assertIn('Capture working-tree state', str(self.validate(expected=1)['failures']))

    def test_explicit_source_hashes_and_tampering(self):
        source = self.fixture_source()
        self.assertTrue(self.validate('--source-root', source)['sourceHashesChecked'])
        (source / self.manifest['files'][1]['path']).write_text('tampered', encoding='utf-8')
        self.assertIn('Source snapshot matches', str(self.validate('--source-root', source, expected=1)['failures']))
        (self.package / self.manifest['bundledDocumentation']['destination']).write_text('tampered', encoding='utf-8')
        self.assertIn('digest matches manifest', str(self.validate(expected=1)['failures']))

    def test_reject_manifest_escapes_without_reading_targets(self):
        source = self.fixture_source()
        outside = self.sandbox / 'outside'
        outside.write_bytes(b'disposable sentinel')
        digest = hashlib.sha256(outside.read_bytes()).hexdigest()
        original = self.manifest['files'][0]['path']
        for value in ('../outside', '/outside', 'C:/outside', 'C:outside', r'..\outside', 'link'):
            with self.subTest(path=value):
                if value == 'link':
                    try:
                        (source / 'link').symlink_to(outside)
                    except OSError as exc:
                        self.skipTest(f'Cannot create symlink on this system: {exc}')
                self.manifest['files'][0].update(path=value, sha256=digest)
                self.save_manifest()
                failures = str(self.validate('--source-root', source, expected=1)['failures'])
                self.assertIn('Manifest file 0 path', failures)
                self.assertNotIn('Source snapshot matches: ' + value, failures)
        self.manifest['files'][0]['path'] = original
        for field, value in (('source', '../outside'), ('destination', '../../outside'), ('destination', 'C:/outside')):
            with self.subTest(field=field, path=value):
                doc = self.manifest['bundledDocumentation']
                old = doc[field]
                doc[field] = value
                self.save_manifest()
                self.assertIn('Bundled documentation', str(self.validate('--source-root', source, expected=1)['failures']))
                doc[field] = old

    def test_reject_escaping_markdown_links_and_bundled_symlink(self):
        outside = self.sandbox / 'outside.md'
        outside.write_text('disposable sentinel', encoding='utf-8')
        extra = self.package / 'extra.md'
        for target in ('../outside.md', '/outside.md', 'C:/outside.md', 'C:outside.md', '%2e%2e/outside.md'):
            with self.subTest(target=target):
                extra.write_text(f'[bad]({target})\n', encoding='utf-8')
                self.assertIn('Link in extra.md', str(self.validate(expected=1)['failures']))
        link = self.package / 'outside-link.md'
        try:
            link.symlink_to(outside)
        except OSError as exc:
            self.skipTest(f'Cannot create symlink on this system: {exc}')
        extra.write_text('[bad](outside-link.md)\n', encoding='utf-8')
        self.assertIn('escapes its root', str(self.validate(expected=1)['failures']))
        self.manifest['bundledDocumentation']['destination'] = 'outside-link.md'
        self.save_manifest()
        self.assertIn('Bundled documentation destination', str(self.validate(expected=1)['failures']))

    def test_missing_and_malformed_files_are_structured_failures(self):
        path = self.package / 'examples' / 'requests.json'
        original = path.read_text(encoding='utf-8')
        path.unlink()
        self.assertIn('cannot read file', str(self.validate(expected=1)['failures']))
        path.write_text('{broken', encoding='utf-8')
        self.assertIn('invalid JSON', str(self.validate(expected=1)['failures']))
        for invalid in ('null', '{}', '[]'):
            path.write_text(invalid, encoding='utf-8')
            self.assertIn('expected a nonempty JSON object', str(self.validate(expected=1)['failures']))
        path.write_text(original, encoding='utf-8')
        (self.package / 'SKILL.md').write_text('---\nname: [\n---\n', encoding='utf-8')
        self.assertIn('invalid YAML', str(self.validate(expected=1)['failures']))
        self.manifest_path.write_text('{broken', encoding='utf-8')
        self.assertIn('invalid JSON', str(self.validate(expected=1)['failures']))
        self.save_manifest()
        self.assertIn('Source root', str(self.validate('--source-root', self.sandbox / 'missing', expected=1)['failures']))


if __name__ == '__main__':
    unittest.main()
