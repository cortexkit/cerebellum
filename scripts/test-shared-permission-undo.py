"""Exercise the two generations of older shared-permission readers on Linux.

Run in a checkout with history. Each Cargo invocation builds one revision
from an archive. All test processes in a trial use the same files: copying
the files would itself trigger a pause and hide a missing version check.
"""

import json
import os
from pathlib import Path
import signal
import subprocess
import tarfile
import tempfile
import time


ROOT = Path(__file__).resolve().parents[1]
TEST = 'fleet_permissions::tests::key_book::replay_mark::check_mark'
# The two readers differ in how they recognize a computer that left and
# rejoined its group. Neither waits for Connected Devices when the local mark
# confirms which shared removals this computer already received.
READERS = {
    '0.2.1': 'a92d1edf26e5ab641432e9845837c53b9d6eeffa',
    '0.3.2': 'c5b019f1054468f650005e9d643f2a4dc2590c89',
}


def build(tmp, revision, version=None):
    source = tmp / revision
    source.mkdir()
    with tempfile.TemporaryFile() as archive:
        subprocess.run(['git', 'archive', revision], cwd=ROOT, check=True, stdout=archive)
        archive.seek(0)
        with tarfile.open(fileobj=archive) as files:
            files.extractall(source, filter='data')
    crate = 'cerebellum' if version else 'cerebellum-permissions'
    suite = source / 'crates' / crate / 'src/fleet_permissions/tests/key_book'
    suite.mkdir(exist_ok=True)
    with suite.with_suffix('.rs').open('a') as tests:
        tests.write('\nmod replay_mark;\n')
    fixture = ROOT / 'scripts/fixtures/shared-permission-reader.rs'
    with (suite / 'replay_mark.rs').open('xb') as entry:
        entry.write(fixture.read_bytes())
    env = dict(os.environ, CARGO_TARGET_DIR=str(source / 'target'),
               CARGO_BUILD_BUILD_DIR=str(source / 'target/build'), CARGO_INCREMENTAL='0',
               CARGO_PROFILE_TEST_DEBUG='0', CARGO_PROFILE_DEV_DEBUG='0')
    metadata = json.loads(subprocess.check_output(
        ['cargo', 'metadata', '--format-version', '1', '--locked', '--no-deps'],
        cwd=source, env=env))
    package, = [pkg for pkg in metadata['packages'] if pkg['name'] == crate]
    if version and package['version'] != version:
        raise RuntimeError(f'{revision}: expected {version}, got {package["version"]}')
    report = subprocess.check_output(
        ['cargo', 'test', '--lib', '--locked', '-p', crate, '--no-run',
         '--message-format=json-render-diagnostics'], cwd=source, env=env, text=True)
    artifact, = [item for item in map(json.loads, report.splitlines())
                 if item.get('executable') and item['target']['name'] == crate.replace('-', '_')]
    if (artifact['package_id'] != package['id'] or
            Path(artifact['manifest_path']) != source / 'crates' / crate / 'Cargo.toml'):
        raise RuntimeError(f'{revision}: executable from another revision')
    binary = Path(artifact['executable'])
    if not binary.resolve().is_relative_to(source / 'target'):
        raise RuntimeError(f'{revision}: executable outside the isolated target')
    return binary


def run(root, binary, phase):
    env = dict(os.environ, PHASE=phase, REPLAY_ROOT=str(root))
    cmd = [binary, '--exact', TEST, '--nocapture']
    if phase.startswith('kill-'):
        barrier = root / 'at-barrier'
        if barrier.exists():
            raise RuntimeError('unexpected earlier stop')
        with subprocess.Popen(cmd, env=env) as child:
            until = time.monotonic() + 15
            while not barrier.exists() and child.poll() is None and time.monotonic() < until:
                time.sleep(0.01)
            if child.poll() is None:
                child.kill()
            if child.wait(timeout=10) != -signal.SIGKILL or barrier.read_bytes() != b'waiting':
                raise RuntimeError(f'{phase}: not stopped at the expected point')
        return
    result = subprocess.run(cmd, env=env, stdout=subprocess.PIPE, text=True, timeout=30)
    print(result.stdout, flush=True)
    result.check_returncode()
    if '1 passed; 0 failed' not in result.stdout or 'observed ' not in result.stdout:
        raise RuntimeError(f'{phase}: missing check')


def check(tmp, version, old, current, mode):
    print(version, mode, flush=True)
    root = tmp / (version + '-' + mode)
    root.mkdir()
    (root / 'this-is-a-test').touch()
    run(root, old, 'seed')
    if mode in ('held', 'ordinary-undo'):
        run(root, current, 'change')
        run(root, current, 'warm')
        run(root, old, mode)
        run(root, old, 'held-again' if mode == 'held' else 'legacy')
    elif mode == 'kill-read':
        # A read alone cannot stop the older version using its saved permissions.
        files = [root / 'cerebellum/journal/fleet-permissions.json',
                 root / 'cerebellum/fleet-guard/fleet-guard.mark']
        original = [f.read_bytes() for f in files]
        run(root, current, mode)
        if original != [f.read_bytes() for f in files]:
            raise RuntimeError('expected to stop before the first write')
        run(root, old, 'legacy')
        run(root, current, 'change')
        run(root, old, 'held')
    else:
        run(root, current, mode)
        run(root, old, 'held')
        run(root, old, 'held-again')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as work:
        tmp = Path(work).resolve()
        current = build(tmp, 'HEAD')
        for version, revision in READERS.items():
            old = build(tmp, revision, version)
            for mode in ('held', 'ordinary-undo', 'kill-read', 'kill-saved', 'no-mark'):
                check(tmp, version, old, current, mode)
    print('Ten independent trials passed, including four deliberate interruptions.')
