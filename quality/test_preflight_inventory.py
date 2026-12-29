"""Regression coverage for bounded Git inventory completeness."""
import concurrent.futures
import hashlib
import importlib.util
import io
import os
import pathlib
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch


HERE = pathlib.Path(__file__).resolve().parent


class PreflightInventoryTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        env = {key: value for key, value in os.environ.items() if not key.startswith('GIT_')}
        env.update(GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull,
                   GIT_TERMINAL_PROMPT='0')
        isolated = patch.dict(os.environ, env, clear=True)
        isolated.start()
        self.addCleanup(isolated.stop)
        previous = pathlib.Path.cwd()
        os.chdir(temp.name)
        self.addCleanup(os.chdir, previous)
        self.git('init', '-q')
        self.git('config', 'user.name', 'Fixture')
        self.git('config', 'user.email', 'fixture@localhost')
        spec = importlib.util.spec_from_file_location('preflight', HERE / 'preflight.py')
        self.preflight = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.preflight)

    def git(self, *args):
        return subprocess.check_output(['git', *args], text=True).strip()

    def scan(self):
        self.git('add', '.')
        self.git('commit', '-qm', 'fixture')
        base = self.git('rev-parse', 'HEAD')
        with patch.object(self.preflight.shutil, 'which', return_value=None):
            return self.preflight.scan(base, '')

    def test_complete_inventory(self):
        pathlib.Path('build.gradle').write_bytes(b'minSdkVersion 17\n')
        facts = self.scan()
        self.assertFalse(facts['inventory_truncated'])
        self.assertEqual([f['value'] for f in facts['min_sdk']], [17])

    def test_batch_reads_distinct_paths_and_repeated_blobs_in_order(self):
        self.git('config', 'core.autocrlf', 'false')
        blobs = [b'', b'a\0b\n\xff', b'x' * 200001, b'a\0b\n\xff', b'last\n']
        for index, raw in enumerate(blobs):
            folder = pathlib.Path(str(index))
            folder.mkdir()
            (folder / 'README.md').write_bytes(raw)
        with patch.object(subprocess, 'Popen', wraps=subprocess.Popen) as started:
            facts = self.scan()
        readers = [call.args[0] for call in started.call_args_list if 'cat-file' in call.args[0]]
        self.assertEqual(len(readers), 2)
        self.assertTrue(all('--no-replace-objects' in cmd for cmd in readers))
        self.assertTrue(facts['inventory_truncated'])
        self.assertEqual([(f['path'], f['sha256']) for f in facts['files']], [
            (f'{i}/README.md', hashlib.sha256(blobs[i]).hexdigest()) for i in [0, 1, 3, 4]
        ])

    def test_missing_blob_beyond_budget_is_never_requested(self):
        for count, size in [(14, 4000), (32, 1)]:
            with self.subTest(count=count):
                for index in range(count):
                    folder = pathlib.Path(f'{index:02d}')
                    folder.mkdir(exist_ok=True)
                    (folder / 'README.md').write_bytes(b'x' * size)
                self.git('add', '.')
                missing = 'a' * len(self.git('hash-object', '00/README.md'))
                for path in ('zz/README.md', 'missing.py'):
                    self.git('update-index', '--add', '--cacheinfo', f'100644,{missing},{path}')
                tree = self.git('write-tree', '--missing-ok')
                base = self.git('commit-tree', tree, '-m', 'fixture')
                with patch.object(self.preflight.shutil, 'which', return_value=None):
                    facts = self.preflight.scan(base, '')
                self.assertEqual(len(facts['files']), count)
                self.assertTrue(facts['inventory_truncated'])
                with patch.object(self.preflight.shutil, 'which', return_value=None):
                    with self.assertRaisesRegex(ValueError, 'unexpected Git blob header'):
                        self.preflight.scan(base, 'missing.py')

    def test_batch_rejects_mismatched_and_incomplete_blobs(self):
        oid = 'a' * 40
        header = f'{oid} blob 3\n'.encode()
        for reply in [b'', header[:-1], header.replace(b'a', b'b') + b'abc\n',
                      header.replace(b'blob', b'tree') + b'abc\n',
                      header.replace(b'3', b'4') + b'abcd\n',
                      header + b'ab', header + b'abc', header + b'abc!']:
            with self.subTest(reply=reply):
                process = SimpleNamespace(stdin=io.BytesIO(), stdout=io.BytesIO(reply))
                with self.assertRaises(ValueError):
                    self.preflight.batch_content(process, oid, 3)

    def test_batch_timeout_stops_blocked_reader(self):
        slow_git = (sys.executable, '-I', '-c', 'import time; time.sleep(30)')
        children = []
        popen = subprocess.Popen

        def start(*args, **kwargs):
            child = popen(*args, **kwargs)
            children.append(child)
            return child

        entries = {'README.md': ('100644', 'a' * 40)}
        with patch.object(self.preflight, 'GIT', slow_git), \
             patch.object(self.preflight, 'GIT_TIMEOUT', 0.2), \
             patch.object(subprocess, 'Popen', start):
            with self.assertRaises(concurrent.futures.TimeoutError):
                self.preflight.selected_files(entries, entries, set(), '')
        self.assertEqual(len(children), 1)
        self.assertIsNotNone(children[0].returncode)

    def test_oversized_manifest_marks_inventory_incomplete(self):
        pathlib.Path('build.gradle').write_bytes(b' ' * 200001 + b'minSdkVersion 17\n')
        facts = self.scan()
        self.assertTrue(facts['inventory_truncated'])
        self.assertEqual(facts['files'], [])

    def test_partial_manifest_marks_inventory_incomplete(self):
        pathlib.Path('build.gradle').write_bytes(b' ' * 4000 + b'minSdkVersion 17\n')
        facts = self.scan()
        self.assertTrue(facts['files'][0]['truncated'])
        self.assertTrue(facts['inventory_truncated'])

    def test_invalid_utf8_below_limit_marks_inventory_incomplete(self):
        pathlib.Path('build.gradle').write_bytes(b'\xff')
        facts = self.scan()
        self.assertEqual(facts['files'][0]['content'], '\ufffd')
        self.assertTrue(facts['files'][0]['truncated'])
        self.assertTrue(facts['inventory_truncated'])

    def test_multibyte_boundary_respects_content_budget(self):
        pathlib.Path('build.gradle').write_bytes(b' ' * 3999 + 'é'.encode('utf-8'))
        facts = self.scan()
        self.assertLessEqual(len(facts['files'][0]['content'].encode('utf-8')), 4000)
        self.assertTrue(facts['files'][0]['truncated'])
        self.assertTrue(facts['inventory_truncated'])


if __name__ == '__main__':
    unittest.main()
