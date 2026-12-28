"""F16: exercise the real Docker build failure guard with local HTTP fixtures."""
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import time

ROOT = Path(__file__).resolve().parents[1]
FNM_URL = 'https://codeload.github.com/Schniz/fnm/tar.gz/$asset'


def docker(*args, check=True):
    return subprocess.run(['docker', *args], text=True, capture_output=True,
                          check=check, timeout=90)


def worker_state(name):
    value = json.loads(docker('inspect', name).stdout)[0]
    return (value['Id'], value['Image'], value['State']['Running'])


def build_script(script):
    bash = 'bash'
    if os.name == 'nt':
        git = shutil.which('git.exe')
        if not git:
            raise RuntimeError('Git for Windows is required to exercise the shell wrapper')
        bash = str(Path(git).resolve(strict=True).parents[1] / 'bin' / 'bash.exe')
    # Text mode on Windows would send CRLF into the production bash -s path.
    result = subprocess.run([bash, '-s'], input=script.encode('utf-8'), capture_output=True,
                            timeout=90)
    return subprocess.CompletedProcess(result.args, result.returncode,
                                       result.stdout.decode('utf-8'), result.stderr.decode('utf-8'))


def production_fragments():
    source = (ROOT / 'src/sh.rs').read_text(encoding='utf-8')
    dockerfiles = re.findall(r'pub const DF: &str = include_str!\("(worker\.Dockerfile)"\);', source)
    wrappers = re.findall(r'pub fn dkup\(h: &Ho, cpu: i64\) -> String \{.*?r#"(.*?)"#,',
                          source, re.S)
    if len(dockerfiles) != 1 or len(wrappers) != 1:
        raise RuntimeError('Expected exactly one production Dockerfile and wrapper')
    dockerfile = (ROOT / 'src' / dockerfiles[0]).read_bytes().decode('utf-8')
    fragment = dockerfile.split('# Pinned fnm source. Only a temporary 618 response permits one cache refresh.\n', 1)[1]
    fragment = fragment.split('\n# End of fnm download.', 1)[0]
    if not fragment.startswith('RUN ') or fragment.count(FNM_URL) != 1:
        raise RuntimeError('Unexpected fnm production block')
    start = 'install -m 755 /tmp/cli/fnm-built /usr/local/bin/fnm'
    end = 'test "$(fnm --version)" = \'fnm 1.39.0\''
    if dockerfile.count(start) != 1 or dockerfile.count(end) != 1:
        raise RuntimeError('Expected exactly one fnm installation block')
    install = dockerfile[dockerfile.index(start):dockerfile.index(end) + len(end)]
    return fragment.removeprefix('RUN ') + '\n# INSTALL\n' + install, wrappers[0]


def fault_dockerfile(image, fragment, statuses, valid_archive=False):
    # Run the production shell block in an isolated RUN. Negative cases keep
    # the production pins. The positive control uses a fixture-only checksum
    # for a tarball made from the installed fnm. The full build separately
    # verifies the source, compiler, unit tests and executable inventory.
    program = """import hashlib, http.server, io, os, re, shutil, subprocess, sys, tarfile, threading, urllib.parse
requests = []
paths = []
body = b'not the pinned fnm archive'
shell, install = FRAGMENT.split('\\n# INSTALL\\n')
path = '/usr/local/bin/fnm'
reference = '/tmp/fnm-reference'
destination = os.stat('/usr/local/bin', follow_symlinks=False)
if ((os.geteuid(), os.getegid()) != (65532, 65532)
        or destination.st_uid != os.geteuid() or destination.st_mode & 0o7777 != 0o700
        or os.path.lexists(path) or shutil.which('fnm') is not None
        or os.access(reference, os.W_OK) or not os.access(reference, os.X_OK)):
    sys.exit(90)
print('APOLLO_FNM_ISOLATED_DESTINATION', flush=True)
if __FIXTURE_VALID_ARCHIVE__:
    with open(reference, 'rb') as binary:
        verified_binary = binary.read()
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode='w:gz') as archive:
        entry = tarfile.TarInfo('fnm-built')
        entry.size = len(verified_binary)
        archive.addfile(entry, io.BytesIO(verified_binary))
    body = buffer.getvalue()
    digest = hashlib.sha256(body).hexdigest()
    shell, count = re.subn(r'checksum=[0-9a-f]{64}', 'checksum=' + digest, shell)
    if count != 1:
        sys.exit(96)
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        requests.append(self.headers.get('Cache-Control'))
        paths.append(urllib.parse.urlsplit(self.path))
        status = STATUSES[min(len(requests)-1, len(STATUSES)-1)]
        self.send_response(status)
        self.end_headers()
        if status == 200:
            self.wfile.write(body)
server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
threading.Thread(target=server.serve_forever, daemon=True).start()
if shell.count("--proto '=https'") != 2:
    sys.exit(93)
shell = shell.replace(URL, 'http://127.0.0.1:%d/$asset' % server.server_port)
shell = shell.replace("--proto '=https'", "--proto '=http'")
try:
    result = subprocess.run(['/bin/sh', '-c', shell], timeout=30)
finally:
    server.shutdown()
    server.server_close()
print('APOLLO_FNM_FIXTURE_REQUESTS ' + repr(requests), flush=True)
if requests != ([None, 'no-cache'] if len(STATUSES) == 2 else [None]):
    sys.exit(97)
if paths[0].query or paths[0].path != '/d2555b46362ad8888213b76822631561371ce199':
    sys.exit(95)
if len(STATUSES) == 2:
    if paths[1].path != paths[0].path or not re.fullmatch(r'apollo_refresh=[0-9]+', paths[1].query):
        sys.exit(94)
    print('APOLLO_FNM_FIXTURE_FRESH_URL', flush=True)
if __FIXTURE_VALID_ARCHIVE__ and result.returncode == 0:
    with open('/tmp/fnm-source.tgz', 'rb') as downloaded:
        if downloaded.read() != body:
            sys.exit(91)
    os.mkdir('/tmp/cli')
    with tarfile.open('/tmp/fnm-source.tgz', 'r:gz') as archive:
        with open('/tmp/cli/fnm-built', 'xb') as payload:
            payload.write(archive.extractfile('fnm-built').read())
    os.unlink('/tmp/fnm-source.tgz')
    subprocess.run(['/bin/sh', '-ec', install], check=True, timeout=30)
    with open(path, 'rb') as binary:
        if binary.read() != verified_binary:
            sys.exit(98)
    if (shutil.which('fnm') != path or not os.access(path, os.X_OK)
            or os.stat(path).st_mode & 0o7777 != 0o755 or os.path.exists('/tmp/fnm.part')):
        sys.exit(99)
    os.unlink('/tmp/cli/fnm-built')
    os.rmdir('/tmp/cli')
    print('APOLLO_FNM_VALID_ARCHIVE_INSTALLED', flush=True)
if result.returncode and os.path.exists('/tmp/fnm-source.tgz'):
    sys.exit(92)
sys.exit(result.returncode)
"""
    # Bind fixture inputs as Python literals instead of replacing arbitrary
    # substrings in executable code (including diagnostic marker names).
    program = '\n'.join((
        f'STATUSES = {statuses!r}',
        f'__FIXTURE_VALID_ARCHIVE__ = {valid_archive!r}',
        f'FRAGMENT = {fragment!r}',
        f'URL = {FNM_URL!r}',
        program,
    ))
    compile(program, '<fnm Docker fixture>', 'exec')
    # Keep the final image's service identity and the exact installation
    # fragment. Only this RUN sees an empty, writable installation directory.
    # BuildKit discards writes to the bind mount when the instruction ends.
    return (f'FROM {image} AS fnm-fixture\n'
            'RUN ["mkdir", "-m", "700", "/tmp/empty-fnm"]\n'
            f'FROM {image}\n'
            'RUN --mount=type=bind,from=fnm-fixture,source=/usr/local/bin/fnm,target=/tmp/fnm-reference,ro '
            '--mount=type=bind,from=fnm-fixture,source=/tmp/empty-fnm,target=/usr/local/bin,rw '
            + json.dumps(['python3', '-c', program]) + '\n')


def run_acceptance():
    name = os.environ.get('APOLLO_OFFICE_CONTAINER', '')
    if (os.environ.get('APOLLO_OFFICE_REAL_DOCKER') != '1' or
            not re.fullmatch(r'apollo-ci-[0-9]+-[0-9]+', name)):
        raise SystemExit('Requires explicitly authorized disposable CI Docker worker')
    original = worker_state(name)
    assert original[2], 'Normal acceptance worker must still be running'
    image = docker('inspect', '-f', '{{.Config.Image}}', name).stdout.strip()
    if not re.fullmatch(r'apollo-office-build:[0-9a-f]{10}', image):
        raise RuntimeError('Unexpected production worker image tag')
    assert docker('image', 'inspect', '-f', '{{.Id}}', image).stdout.strip() == original[1]
    fragment, wrapper = production_fragments()
    fixture = name + '-build-failure'
    tags = [f'apollo-office-ci-failure:{name}-{label}'
            for label in ('404', '200', '618-618', '618-200', '618-valid')]
    if docker('ps', '--all', '--quiet', '--filter', f'name=^/{fixture}$').stdout.strip():
        raise RuntimeError('Fixture container already exists')
    volumes = [fixture + suffix for suffix in ('-work', '-cargo', '-npm-downloads')]
    if set(volumes).intersection(docker('volume', 'ls', '-q').stdout.splitlines()):
        raise RuntimeError('Fixture volume already exists')
    for tag in tags:
        if docker('image', 'ls', '-q', tag).stdout.strip():
            raise RuntimeError('Fixture image already exists')
    disposable = docker('run', '-d', '--init', '--network', 'none', '--name', fixture,
                        '--pull=never', '--cap-drop=ALL', '--security-opt=no-new-privileges',
                        original[1], 'sleep', 'infinity').stdout.strip()
    if not re.fullmatch(r'[0-9a-f]{64}', disposable):
        raise RuntimeError('No verified disposable worker ID')
    try:
        before = worker_state(fixture)
        assert before == (disposable, original[1], True)
        for statuses, tag, marker in (
                ([404], tags[0], 'APOLLO_FNM_DOWNLOAD_FAILED curl=22 http=404'),
                ([200], tags[1], 'APOLLO_FNM_CHECKSUM_FAILED'),
                ([618, 618], tags[2], 'APOLLO_FNM_DOWNLOAD_FAILED curl=22 http=618'),
                ([618, 200], tags[3], 'APOLLO_FNM_CHECKSUM_FAILED')):
            df = fault_dockerfile(image, fragment, statuses)
            shell = wrapper.format('fixture', ct=fixture, im=tag, DF=df,
                                   cpu=1, work=fixture+'-work', cargo=fixture+'-cargo',
                                   npm=fixture+'-npm-downloads')
            command = 'BUILDKIT_PROGRESS=plain docker build -t '
            assert shell.count(command) == 1
            shell = shell.replace(command, 'BUILDKIT_PROGRESS=plain docker build --network=none --no-cache -t ', 1)
            started = time.monotonic()
            result = build_script(shell)
            assert result.returncode == 4, (result.returncode, result.stdout, result.stderr)
            # A real output line must end with the diagnostic; the echoed RUN
            # instruction itself is not evidence that the branch was executed.
            assert any(line.rstrip().endswith(marker)
                       for line in result.stdout.splitlines()), result.stdout
            assert any(line.rstrip().endswith('APOLLO_FNM_ISOLATED_DESTINATION')
                       for line in result.stdout.splitlines()), result.stdout
            expected = [None, 'no-cache'] if len(statuses) == 2 else [None]
            assert any(line.rstrip().endswith('APOLLO_FNM_FIXTURE_REQUESTS ' + repr(expected))
                       for line in result.stdout.splitlines()), result.stdout
            assert any(line.rstrip().endswith('APOLLO_FNM_REFRESH_618')
                       for line in result.stdout.splitlines()) == (len(statuses) == 2)
            assert any(line.rstrip().endswith('APOLLO_FNM_FIXTURE_FRESH_URL')
                       for line in result.stdout.splitlines()) == (len(statuses) == 2)
            assert 'worker image build failed; existing container preserved' in result.stderr
            assert worker_state(fixture) == before
            assert worker_state(name) == original
            assert docker('image', 'inspect', tag, check=False).returncode != 0
            print(f'F16 Docker failed build: HTTP {statuses}, preserved worker, '
                  f'{time.monotonic()-started:.3f}s', flush=True)
        # Successful build only: do not run the replacement wrapper, whose
        # success path would intentionally change the fixture container.
        tag = tags[4]
        df = fault_dockerfile(image, fragment, [618, 200], valid_archive=True)
        started = time.monotonic()
        result = subprocess.run(['docker', 'build', '--progress=plain',
                                 '--network=none', '--no-cache', '-t', tag, '-'],
                                input=df, text=True, capture_output=True, timeout=90)
        output = result.stdout + '\n' + result.stderr
        assert result.returncode == 0, output
        for marker in ('APOLLO_FNM_ISOLATED_DESTINATION',
                       'APOLLO_FNM_REFRESH_618',
                       'APOLLO_FNM_FIXTURE_FRESH_URL',
                       "APOLLO_FNM_FIXTURE_REQUESTS [None, 'no-cache']",
                       'APOLLO_FNM_VALID_ARCHIVE_INSTALLED'):
            assert any(line.rstrip().endswith(marker) for line in output.splitlines()), output
        assert docker('image', 'inspect', tag).returncode == 0
        assert worker_state(fixture) == before
        assert worker_state(name) == original
        print(f'F16 Docker recovery: HTTP [618, 200], valid fixture archive installed, '
              f'{time.monotonic()-started:.3f}s', flush=True)
    finally:
        docker('rm', '-f', disposable)
        if set(volumes).intersection(docker('volume', 'ls', '-q').stdout.splitlines()):
            raise RuntimeError('Unexpected fixture volumes after a failed build')
        for tag in tags:
            if docker('image', 'ls', '-q', tag).stdout.strip():
                docker('image', 'rm', tag)


if __name__ == '__main__':
    run_acceptance()
