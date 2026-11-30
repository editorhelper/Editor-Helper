"""Offline regression checks: no real GitHub writes, tokens, installers or API calls."""
import hashlib
import importlib.util
import json
import os
import pathlib
import subprocess
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('release_backup', HERE / 'backup-releases.py')
backup = importlib.util.module_from_spec(spec)
spec.loader.exec_module(backup)


class BackupTests(unittest.TestCase):
    def test_checksum_verification_detects_modified_asset(self):
        with tempfile.TemporaryDirectory(prefix='eh-release-tools-') as tmp:
            root = pathlib.Path(tmp)
            name = 'EditorHelper-Setup-1.2.3.exe'
            data = b'MZ safe fixture, never executed'
            (root / name).write_bytes(data)
            (root / (name + '.sha256')).write_text(hashlib.sha256(data).hexdigest() + '  ' + name, encoding='ascii')
            release = {'tag': 'v1.2.3', 'assets': [{'name': name, 'size': len(data)}, {'name': name + '.sha256', 'size': (root / (name + '.sha256')).stat().st_size}]}
            rows = backup.verify_release(root, release)
            self.assertTrue(rows[0]['checksum_verified'])
            self.assertEqual(rows[0]['signature'], 'not-present')
            (root / name).write_bytes(b'MZ changed-but-not-executed!!!')
            with self.assertRaises(RuntimeError):
                backup.verify_release(root, release)


@unittest.skipUnless(os.name == 'nt', 'PowerShell release guard runs on Windows')
class PublishGuardTests(unittest.TestCase):
    def test_default_preview_and_missing_authorization_never_call_github(self):
        with tempfile.TemporaryDirectory(prefix='eh-publish-guard-') as tmp:
            root = pathlib.Path(tmp)
            name = 'EditorHelper-Setup-1.2.3.exe'
            files = {name: b'safe fixture - never execute', name + '.sha256': b'fixture', name + '.sig': b'fixture'}
            rows = []
            for key, data in files.items():
                (root / key).write_bytes(data)
                rows.append({'name': key, 'sha256': hashlib.sha256(data).hexdigest(), 'size': len(data)})
            manifest = {'version': '1.2.3', 'channel': 'stable', 'sourceCommit': '0' * 40, 'sourceDirty': False,
                        'files': rows, 'signature': 'EHUPD1 verified', 'installerTest': 'passed'}
            (root / 'release-manifest.json').write_text(json.dumps(manifest), encoding='utf-8')
            marker = root / 'unexpected-gh-call.txt'
            (root / 'gh.cmd').write_text('@echo off\r\necho unexpected>"' + str(marker) + '"\r\nexit /b 99\r\n', encoding='ascii')
            env = dict(os.environ, PATH=str(root) + os.pathsep + os.environ['PATH'], EH_RELEASE_OWNER_SESSION='')
            base = ['powershell', '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', str(HERE / 'publish-stable.ps1'), '-PreparedDir', str(root)]
            for extra, expected in [([], 0), (['-Publish', '-ConfirmVersion', 'wrong'], 1), (['-Publish', '-ConfirmVersion', '1.2.3'], 1)]:
                result = subprocess.run(base + extra, env=env, capture_output=True, timeout=20)
                self.assertEqual(result.returncode, expected, result.stderr.decode(errors='replace'))
                self.assertFalse(marker.exists(), 'GitHub must not be called without all explicit publication guards')

    def test_wrong_version_stops_prepare_before_build(self):
        result = subprocess.run(['powershell', '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', str(HERE / 'prepare-release.ps1'), '-Version', '9999.0.0'], capture_output=True, timeout=20)
        self.assertNotEqual(result.returncode, 0)


if __name__ == '__main__':
    unittest.main()
