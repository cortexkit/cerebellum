"""Exercise the v0.3.2 reader against the actual startup move, on Linux.

A checkout without Git history can pass an archive made with
`git archive --format=tar.gz v0.3.2`. The archived commit is checked before use.
"""

import argparse
import gzip
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile


ROOT = Path(__file__).resolve().parents[1]
TAG = 'v0.3.2'
COMMIT = 'c5b019f1054468f650005e9d643f2a4dc2590c89'
FIXTURE = 'journal::call_records::startup::tests::move_for_the_historical_reader_trial'


def build_old(work, supplied):
    archive = work / 'old.tar.gz'
    if supplied:
        shutil.copyfile(supplied, archive)
    else:
        subprocess.run(['git', 'archive', '--format=tar.gz', f'--output={archive}', TAG],
                       cwd=ROOT, check=True)
    commit = subprocess.check_output(['git', 'get-tar-commit-id'],
                                     input=gzip.decompress(archive.read_bytes())).decode().strip()
    if commit != COMMIT:
        raise RuntimeError(f'{TAG}: expected archive of {COMMIT}, got {commit}')
    source = work / 'old'
    source.mkdir()
    with tarfile.open(archive, 'r:gz') as files:
        files.extractall(source, filter='data')
    examples = source / 'crates/cerebellum/examples'
    shutil.copyfile(ROOT / 'scripts/fixtures/call-records-reader-032.rs',
                    examples / 'call_records_reader_032.rs')
    target = source / 'target'
    environment = dict(os.environ, CARGO_TARGET_DIR=str(target),
                       CARGO_BUILD_BUILD_DIR=str(target / 'build'), CARGO_INCREMENTAL='0')
    subprocess.run(['cargo', 'build', '--locked', '-p', 'cerebellum', '--example',
                    'call_records_reader_032', '--example', 'format_versions'],
                   cwd=source, env=environment, check=True)
    return target / 'debug/examples'


def reader_report(binary, home):
    return json.loads(subprocess.check_output([binary], env=dict(os.environ, XDG_DATA_HOME=str(home))))


def refuses_undo(work, current, old, home):
    report = reader_report(current, home)
    report['supported'] = reader_report(old, home)['supported']
    ceiling = report['supported']['call-records']
    if ceiling >= 7:
        raise RuntimeError('the historical reader is not older than the active format')
    floor = home / 'cortexkit/cerebellum/calls/format-floor.json'
    result = subprocess.run([ROOT / 'scripts/lib/format-floor-gate.sh', work / 'formats.json'],
                            input=json.dumps(report), capture_output=True, text=True, cwd=ROOT)
    print(result.stderr, end='', flush=True)
    if result.returncode != 1 or f'call-records: on disk at version 7, this build reads up to {ceiling}  ({floor})' not in result.stderr:
        raise RuntimeError('the calls floor did not block the historical reader after restore')


def trial(work, supplied):
    executables = build_old(work, supplied)
    old = executables / 'call_records_reader_032'
    home = work / 'data'
    home.mkdir()
    (home / 'this-is-a-test').write_bytes(b'local-call-records-undo')
    historical_env = dict(os.environ, XDG_DATA_HOME=str(home))
    subprocess.run([old, 'seed', home], env=historical_env, check=True)
    journal = home / 'cortexkit/cerebellum/journal'
    original = work / 'original-journal'
    shutil.copytree(journal, original)
    subprocess.run(['cargo', 'test', '--locked', '-p', 'cerebellum', '--lib', FIXTURE,
                    '--', '--ignored', '--exact'], cwd=ROOT, check=True,
                   env=dict(os.environ, CALL_UNDO_FIXTURE=str(home)))
    subprocess.run([old, 'refuse', home], env=historical_env, check=True)
    assert (home / 'effects').read_bytes() == b'effect\n'

    shutil.rmtree(journal)
    original.rename(journal)
    report = subprocess.check_output(['cargo', 'build', '--locked', '-p', 'cerebellum',
                                      '--example', 'format_versions', '--message-format=json'], cwd=ROOT)
    artifacts = [obj['executable'] for line in report.splitlines() if (obj := json.loads(line)).get('executable')
                 and obj['target']['name'] == 'format_versions']
    current, = artifacts
    refuses_undo(work, current, executables / 'format_versions', home)
    assert (home / 'effects').read_bytes() == b'effect\n'
    print('ok: v0.3.2 refuses the marker, and the calls floor blocks undo after journal restore')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--archive', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='call-records-undo-') as scratch:
        trial(Path(scratch).resolve(), args.archive)
