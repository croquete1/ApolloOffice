"""Bounded, non-executing repository inspection at an exact Git commit."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import hashlib
import json
import pathlib
import os
import re
import shutil
import subprocess
import sys
import urllib.request

MAX_FILES = 32
MAX_BYTES = 56000
MAX_BLOB_BYTES = 200000
GIT_TIMEOUT = 15
# Replacement refs must not substitute objects behind an exact base SHA.
GIT = ('git', '--no-replace-objects')


def git(*args):
    return subprocess.check_output([*GIT, *args], timeout=GIT_TIMEOUT)


@contextmanager
def git_batch(option):
    args = [*GIT, 'cat-file', option]
    with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as process:
        try:
            yield process
            process.stdin.close()
            if process.wait(timeout=GIT_TIMEOUT):
                raise subprocess.CalledProcessError(process.returncode, args)
            if process.stdout.read(1):
                raise ValueError('unexpected trailing Git output')
        finally:
            if process.poll() is None:
                process.kill()


def batch_size(process, oid):
    if not re.fullmatch(r'(?:[0-9a-f]{40}|[0-9a-f]{64})', oid):
        raise ValueError('invalid Git object ID')
    encoded = oid.encode('ascii')
    process.stdin.write(encoded + b'\n')
    process.stdin.flush()
    header = process.stdout.readline(128)
    match = re.fullmatch(encoded + rb' blob ([0-9]+)\n', header)
    if not match:
        raise ValueError('unexpected Git blob header')
    return int(match[1])


def batch_content(process, oid, size):
    if batch_size(process, oid) != size:
        raise ValueError('inconsistent Git blob size')
    raw = process.stdout.read(size)
    if len(raw) != size or process.stdout.read(1) != b'\n':
        raise ValueError('incomplete Git blob')
    return raw


def file_evidence(path, raw, names, issue, remaining):
    name = pathlib.PurePosixPath(path).name
    limit = min(20000 if name in names else 4000, remaining)
    text = raw.decode('utf-8', 'replace')
    location = re.search(re.escape(name) + r':(\d+)', issue)
    if location and len(raw) > limit:
        lines = text.splitlines(keepends=True)
        # Issue line hints are untrusted. Keep the bounded prefix if the
        # hint cannot identify an actual line; never convert huge integers.
        hint = location[1]
        if len(hint) <= 10 and 1 <= int(hint) <= len(lines):
            start = max(0, int(hint) - 65)
            text = ''.join(lines[start:])
    # The encoded text is valid UTF-8; ignore only an incomplete final codepoint.
    text = text.encode()[:limit].decode('utf-8', 'ignore')
    emitted = text.encode('utf-8')
    return {'path': path, 'content': text, 'sha256': hashlib.sha256(raw).hexdigest(),
            'truncated': emitted != raw}, len(emitted)


def selected_files(wanted, entries, names, issue):
    files = []
    used = 0
    inventory_incomplete = False
    # Request a single OID at a time. Even a size lookup past the budget
    # could cause a partial clone to fetch a blob it will never use.
    # Keep the original deadline per request. On timeout, stop Git before
    # joining the single worker blocked on its pipe (including on Windows).
    with ThreadPoolExecutor(max_workers=1) as reader, ExitStack() as commands:
        metadata = contents = None
        for path in dict.fromkeys(wanted):
            if len(files) >= MAX_FILES or used >= MAX_BYTES:
                break
            # Reject symlinks/gitlinks; inspect tracked blobs, never local files.
            mode, oid = entries[path]
            if mode not in ('100644', '100755'):
                inventory_incomplete = True
                continue
            if metadata is None:
                metadata = commands.enter_context(git_batch('--batch-check'))
            size = reader.submit(batch_size, metadata, oid).result(timeout=GIT_TIMEOUT)
            if size > MAX_BLOB_BYTES:
                inventory_incomplete = True
                continue
            if contents is None:
                contents = commands.enter_context(git_batch('--batch'))
            raw = reader.submit(batch_content, contents, oid, size).result(timeout=GIT_TIMEOUT)
            item, emitted = file_evidence(path, raw, names, issue, MAX_BYTES - used)
            inventory_incomplete |= item['truncated']
            files.append(item)
            used += emitted
    return files, used, inventory_incomplete


class PinnedRedirectHandler(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        # Redirects cannot establish the identity of a pinned remote object.
        return None


def open_pinned(request, *, timeout):
    return urllib.request.build_opener(PinnedRedirectHandler()).open(request, timeout=timeout)


def scan(base, issue):
    if not re.fullmatch(r'(?:[0-9a-f]{40}|[0-9a-f]{64})', base):
        raise ValueError('exact base commit required')
    actual = git('rev-parse', '--verify', base + '^{commit}').decode('ascii').strip()
    if actual != base:
        raise ValueError('exact base commit required')
    # NUL-delimited tree records preserve literal paths and their exact object IDs.
    entries = {}
    undecodable_paths = False
    for record in git('ls-tree', '-r', '-z', base).split(b'\0'):
        if not record:
            continue
        metadata, raw_path = record.split(b'\t', 1)
        mode, _, oid = metadata.decode('ascii').split()
        try:
            path = raw_path.decode('utf-8')
        except UnicodeDecodeError:
            undecodable_paths = True
            continue
        entries[path] = (mode, oid)
    paths = list(entries)
    manifests = {'pyproject.toml', 'package.json', 'Cargo.toml', 'go.mod', 'build.gradle',
                 'build.gradle.kts', 'settings.gradle', 'settings.gradle.kts', 'constants.gradle',
                 'gradle.properties', 'Makefile', 'tox.ini', 'pytest.ini', '.gitmodules',
                 'AGENTS.md', 'CONTRIBUTING.md', 'README.md', 'requirements.txt'}
    names = set(re.findall(r'[A-Za-z0-9_.-]+\.(?:java|kt|py|rs|go|js|ts|tsx|c|cpp|h)', issue))
    wanted = [p for p in paths if pathlib.PurePosixPath(p).name in names]
    wanted += sorted((p for p in paths if pathlib.PurePosixPath(p).name in manifests), key=lambda p: (p.count('/'), p))
    workflows = [p for p in paths if p.startswith('.github/workflows/') and p.endswith(('.yml', '.yaml'))]
    wanted += workflows[:4]
    files, used, skipped = selected_files(wanted, entries, names, issue)
    inventory_incomplete = skipped or undecodable_paths or len(workflows) > 4
    unresolved = []
    modules = next((f for f in files if f['path'] == '.gitmodules'), None)
    sections = {}
    if modules is not None:
        try:
            if modules['truncated']:
                raise ValueError('truncated .gitmodules')
            # Git's syntax differs from INI (quoted values, case-insensitive
            # section/key names and repeated keys). Read the exact tracked blob
            # with the native parser; never load includes or working-tree config.
            records = git('config', '--no-includes', '--null', '--list',
                          '--blob', entries['.gitmodules'][1])
            for record in records.decode('utf-8').split('\0'):
                if not record:
                    continue
                key, separator, value = record.partition('\n')
                if not key.startswith('submodule.'):
                    continue
                name, _, field = key[len('submodule.'):].rpartition('.')
                if not name or field not in ('path', 'url'):
                    continue
                section = sections.setdefault(name, {})
                if not separator or field in section:
                    raise ValueError('ambiguous .gitmodules key')
                section[field] = value
        except (ValueError, subprocess.SubprocessError):
            unresolved.append({'reason': 'unreadable, ambiguous or truncated .gitmodules; dependency constraints unresolved'})
            sections = {}
    path_counts = {}
    for section in sections.values():
        path = section.get('path', '')
        path_counts[path] = path_counts.get(path, 0) + 1
    accounted = set()
    # Read constants at the EXACT gitlink commit, not dependency default branch.
    # Credential-free GitHub raw HTTPS only, bounded files and timeouts.
    for index, section in enumerate(sections.values()):
        path = section.get('path', '')
        url = section.get('url', '')
        match = re.fullmatch(r'https://github\.com/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+?)(?:\.git)?/?', url)
        entry = entries.get(path)
        if not entry or entry[0] != '160000':
            continue
        revision = entry[1]
        if path in accounted:
            continue
        accounted.add(path)
        if path_counts[path] > 1:
            unresolved.append({'path': path, 'revision': revision, 'reason': 'ambiguous pinned dependency configuration'})
            continue
        if not match:
            unresolved.append({'path': path, 'revision': revision, 'reason': 'unsupported pinned dependency URL'})
            continue
        if index >= 2:
            inventory_incomplete = True
            unresolved.append({'path': path, 'revision': revision, 'reason': 'pinned dependency constants exceed inspection count budget'})
            continue
        remote = match[1]
        if len(files) >= MAX_FILES or used >= MAX_BYTES:
            inventory_incomplete = True
            unresolved.append({'path': path, 'revision': revision, 'reason': 'pinned dependency constants exceed inspection budget'})
            continue
        limit = min(8000, MAX_BYTES - used)
        reason = 'pinned dependency constants unavailable'
        found = False
        for name in ['constants.gradle']:
            try:
                req = urllib.request.Request(f'https://raw.githubusercontent.com/{remote}/{revision}/{name}')
                with open_pinned(req, timeout=5) as res:
                    raw = res.read(limit + 1)
                if len(raw) > limit:
                    inventory_incomplete = True
                    reason = 'pinned dependency constants exceed inspection budget'
                    continue
                files.append({'path': f'{path}/{name}', 'content': raw.decode(), 'dependency_revision': revision,
                              'sha256': hashlib.sha256(raw).hexdigest(), 'truncated': False})
                used += len(raw)
                found = True
            except Exception:
                pass
        if not found:
            unresolved.append({'path': path, 'revision': revision, 'reason': reason})
    # The tree is authoritative even if .gitmodules was missing or unreadable.
    # Bound additional diagnostics without hiding the number of omitted gitlinks.
    missing = 0
    for path, (mode, revision) in entries.items():
        if mode == '160000' and path not in accounted:
            missing += 1
            if missing <= MAX_FILES:
                unresolved.append({'path': path, 'revision': revision, 'reason': 'pinned dependency configuration unavailable'})
    if missing > MAX_FILES:
        unresolved.append({'reason': 'additional unconfigured gitlinks omitted from diagnostics',
                           'omitted_count': missing - MAX_FILES})
    inventory_incomplete |= bool(unresolved)
    sdk = []
    desugaring = []
    for f in files:
        for value in re.findall(r'minSdk(?:Version)?\s*(?:[=:]\s*|\(\s*)?(\d+)', f['content']):
            # Android API levels are positive signed 32-bit integers. Bound
            # conversion of untrusted evidence before calling int().
            if len(value) > 10 or not 1 <= int(value) <= 2147483647:
                inventory_incomplete = True
                continue
            sdk.append({'value': int(value), 'path': f['path'], 'revision': f.get('dependency_revision', base)})
        if re.search(r'coreLibraryDesugaring(?:Enabled)?\s*(?:[=(]\s*)?true|isCoreLibraryDesugaringEnabled\s*=\s*true', f['content']):
            desugaring.append(f['path'])
    tools = {}
    for tool in ['python3', 'java', 'javac', 'node', 'npm', 'cargo', 'go', 'gradle']:
        executable = shutil.which(tool)
        if executable:
            try:
                out = subprocess.run([executable, '-version' if tool in ('java', 'javac') else '--version'], capture_output=True, timeout=3, text=True)
                tools[tool] = (out.stdout+out.stderr).strip()[:180]
            except Exception:
                tools[tool] = 'present; version probe unavailable'
        else:
            tools[tool] = 'missing'
    tools['android_sdk'] = 'present' if any((pathlib.Path(os.environ.get(k, '/nonexistent'))/'platforms').is_dir() for k in ['ANDROID_HOME', 'ANDROID_SDK_ROOT']) else 'missing'
    test_paths = [p for p in paths if re.search(r'(^|/)(tests?|__tests__)(/|\.)|test_', p)]
    test_paths_omitted = max(0, len(test_paths) - 60)
    return {'base': base, 'files': files, 'tools': tools, 'min_sdk': sdk, 'library_desugaring_evidence': desugaring,
            'unresolved_dependencies': unresolved, 'inventory_truncated': inventory_incomplete or len(wanted) > MAX_FILES or used >= MAX_BYTES or test_paths_omitted > 0,
            'test_paths': test_paths[:60], 'test_paths_omitted': test_paths_omitted}


if __name__ == '__main__':
    print(json.dumps(scan(sys.argv[1], sys.argv[2])))
