"""Read-only GitHub release backup. Never deletes, edits or publishes a release.

Requires an already authenticated gh CLI. Tokens are never read or printed here.
The output lives outside the source repository and includes all uploaded assets,
metadata, verified SHA-256 values and an optional ZIP archive.
"""
import argparse
import concurrent.futures
import hashlib
import json
import pathlib
import re
import subprocess
import zipfile


def gh(*args):
    p = subprocess.run(['gh', *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if p.returncode:
        raise RuntimeError('GitHub CLI request failed (exit %s); no credentials printed' % p.returncode)
    return p.stdout.decode('utf-8-sig')


def digest(path):
    h = hashlib.sha256()
    with path.open('rb') as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b''):
            h.update(chunk)
    return h.hexdigest()


def verify_release(folder, release, tool=None):
    results = []
    for asset in release['assets']:
        name = asset['name']
        p = folder / name
        if not p.is_file() or p.stat().st_size != asset['size']:
            raise RuntimeError('Missing/truncated asset: ' + name)
        row = dict(asset, sha256=digest(p))
        if name.endswith(('.exe', '.zip')):
            sums = folder / (name + '.sha256')
            if not sums.exists():
                raise RuntimeError('Checksum is missing: ' + name)
            parts = sums.read_text(encoding='utf-8-sig').split()
            if not parts or parts[0].lower() != row['sha256'] or (len(parts) > 1 and parts[1].lstrip('*') != name):
                raise RuntimeError('Checksum mismatch: ' + name)
            row['checksum_verified'] = True
            signature = folder / (name + '.sig')
            row['signature'] = 'not-present' if not signature.exists() else 'pending-verification'
            if signature.exists() and name.endswith('.exe') and tool:
                result = subprocess.run([str(tool), str(p), release['tag'].removeprefix('v')], capture_output=True)
                row['signature'] = 'valid' if result.returncode == 0 else 'invalid'
                if result.returncode:
                    raise RuntimeError('Release signature mismatch: ' + name)
        results.append(row)
    return results


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--out', type=pathlib.Path, required=True)
    ap.add_argument('--repo', action='append', default=[])
    ap.add_argument('--verify-tool', type=pathlib.Path)
    ap.add_argument('--verify-only', action='store_true')
    ap.add_argument('--zip', action='store_true')
    args = ap.parse_args()
    root = args.out.resolve()
    source_root = pathlib.Path(__file__).resolve().parents[3]
    if root == source_root or source_root in root.parents:
        ap.error('Backup destination must be outside the source repository')
    root.mkdir(parents=True, exist_ok=True)
    manifest_path = root / 'manifest.json'
    if args.verify_only:
        releases = json.loads(manifest_path.read_text(encoding='utf-8'))['releases']
    else:
        releases = []
        for repo in args.repo or ['editorhelper/Editor-Helper', 'editorhelper/editorhelper-beta']:
            if not re.fullmatch(r'[\w.-]+/[\w.-]+', repo):
                ap.error('Invalid repository name')
            pages = json.loads(gh('api', '--paginate', '--slurp', f'repos/{repo}/releases?per_page=100'))
            for r in (r for page in pages for r in page):
                tag = r['tag_name']
                if not re.fullmatch(r'[A-Za-z0-9_.+-]+', tag) or tag in {'.', '..'}:
                    raise RuntimeError('Unsafe tag')
                assets = []
                for a in r['assets']:
                    name = a['name']
                    if name != pathlib.Path(name).name or '/' in name or '\\' in name or ':' in name or name in {'.', '..'}:
                        raise RuntimeError('Unsafe asset name')
                    assets.append({k: a.get(k) for k in ['id', 'name', 'size', 'browser_download_url', 'digest', 'download_count']})
                releases.append(dict(repo=repo, id=r['id'], tag=tag, draft=r['draft'], prerelease=r['prerelease'],
                    name=r.get('name'), body=r.get('body'), target_commitish=r.get('target_commitish'),
                    created_at=r.get('created_at'), updated_at=r.get('updated_at'), immutable=r.get('immutable', False),
                    published_at=r['published_at'], html_url=r['html_url'], assets=assets))

        def download(r):
            folder = root / r['repo'].split('/')[1] / r['tag']
            folder.mkdir(parents=True, exist_ok=True)
            if r['assets']:
                gh('release', 'download', r['tag'], '--repo', r['repo'], '--dir', str(folder), '--pattern', '*', '--skip-existing')
            return r
        with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
            for r in pool.map(download, releases):
                print('Backed up', r['repo'], r['tag'], flush=True)

    for r in releases:
        folder = root / r['repo'].split('/')[1] / r['tag']
        r['assets'] = verify_release(folder, r, args.verify_tool)
    manifest_path.write_text(json.dumps({'format': 1, 'releases': releases}, ensure_ascii=False, indent=2), encoding='utf-8')
    print('Verified checksums:', sum(a.get('checksum_verified', False) for r in releases for a in r['assets']), flush=True)
    if args.zip:
        archive = root.with_suffix('.zip')
        with zipfile.ZipFile(archive, 'w', compression=zipfile.ZIP_STORED, allowZip64=True) as z:
            for p in sorted(root.rglob('*')):
                if p.is_file(): z.write(p, p.relative_to(root).as_posix())
        archive.with_suffix('.zip.sha256').write_text(digest(archive) + '  ' + archive.name + '\n', encoding='ascii')
        with zipfile.ZipFile(archive) as z:
            if z.testzip(): raise RuntimeError('Backup ZIP verification failed')
        print('Archive verified:', archive, flush=True)


if __name__ == '__main__':
    main()
