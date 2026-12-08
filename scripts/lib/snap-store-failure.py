#!/usr/bin/env python3
"""Recognize a Snap Store outage in a failed Chromium apt/dpkg transaction."""

import re
import sys
from pathlib import Path


HEADER = 'error: cannot perform the following tasks:'
# Chromium and the base and graphics snaps the Chromium snap pulls in with it.
SNAP = r'(?:chromium|core[a-z0-9-]*|mesa-\d+)'
NETWORK_ERROR = (
    r'(?:context deadline exceeded|(?:net/http: )?request canceled(?: while waiting for connection)?)'
    r'(?: \(Client\.Timeout exceeded while awaiting headers\))?'
    r'|(?:read tcp \S+: read: )?connection reset(?: by peer)?'
    r'|(?:dial tcp \S+: )?i/o timeout|(?:net/http: )?TLS handshake timeout'
)
STORE = r'https://api\.snapcraft\.io/'
# The Store answered, but only with a timeout or a server error (never a
# refusal such as 403 or 404, which says something about the request).
STORE_UNAVAILABLE = r'got unexpected HTTP status code (?:408|429|5\d\d) via GET to'
TASK = re.compile(
    rf'- (?:Download snap "{SNAP}" \(\d+\) from channel "[^"]+" '
    rf'\(Get "{STORE}api/v1/snaps/download/[^"\s]+": (?:{NETWORK_ERROR})\)'
    rf'|Fetch and check assertions for snap "{SNAP}" \(\d+\) '
    rf'\((?:Get "{STORE}v2/assertions/[^"\s]+": (?:{NETWORK_ERROR})'
    rf'|cannot fetch assertion: {STORE_UNAVAILABLE} "{STORE}v2/assertions/[^"\s]+")\)'
    rf'|Ensure prerequisites for "chromium" are available '
    rf'\(cannot install prerequisite "[a-z0-9-]+": Post "{STORE}v2/snaps/refresh": (?:{NETWORK_ERROR})\))'
)

# Only ordinary apt/dpkg progress and snap's terminal progress may precede the
# failure block. Do not ignore arbitrary lines: they can be another failure.
PROGRESS = re.compile(
    r'Reading package lists\.\.\.|Building dependency tree\.\.\.|Reading state information\.\.\.'
    r'|The following NEW packages will be installed:|chromium-browser'
    r'|\d+ upgraded, \d+ newly installed, \d+ to remove and \d+ not upgraded\.'
    r'|Need to get [\d.,]+ \w+(?:/[\d.,]+ \w+)? of archives\.'
    r'|After this operation, [\d.,]+ \w+ of additional disk space will be used\.'
    r'|Get:\d+ .+ \[[\d.,]+ \w+\]|Fetched [\d.,]+ \w+ in \d+s \([\d.,]+ \w+/s\)'
    r'|Preconfiguring packages \.\.\.|Selecting previously unselected package chromium-browser\.'
    r'|\(Reading database \.\.\.(?: \d+%| \d+ files and directories currently installed\.\))?'
    r'|Preparing to unpack \S*/chromium-browser_[^/\s]+\.deb \.\.\.'
    r'|Setting up chromium-browser \([^)]+\) \.\.\.'
    r'|={1,2}> (?:Installing the chromium snap|Checking connectivity with the snap store)'
    r'|[0-9T:Z-]+ INFO Waiting for automatic snapd restart\.\.\.'
    r'|(?:Ensure prerequisites for "chromium" are available'
    r'|Download snap "[a-z0-9-]+" \(\d+\) from channel "[^"]+"'
    r'|(?:Fetch and check assertions for|Mount) snap "[a-z0-9-]+" \(\d+\)'
    r'|Setup snap "[a-z0-9-]+" \(\d+\) security profiles'
    r'|Automatically connect eligible plugs and slots of snap "[a-z0-9-]+"'
    r'|Process delayed security backend side effects for affected snaps)'
    r'\s{2,}(?:[/\\|-]|\d+%\s+[\d.]+\w*/s\s+[\d.]+\w+)'
)
UNPACK = re.compile(r'dpkg: error processing archive (\S*/chromium-browser_[^/\s]+\.deb) \(--unpack\):')
CONFIGURE = 'dpkg: error processing package chromium-browser (--configure):'
SUMMARY = 'Errors were encountered while processing:'
NEEDRESTART = 'needrestart is being skipped since dpkg has failed'
APT_ERROR = 'E: Sub-process /usr/bin/dpkg returned an error code (1)'


def store_failure(log):
    plain_log = re.sub(r'\x1b\[[0-?]*[ -/]*[@-~]', '', log)
    lines = [line.strip() for line in plain_log.splitlines() if line.strip()]
    try:
        header = lines.index(HEADER)
    except ValueError:
        return False
    if not all(PROGRESS.fullmatch(line) for line in lines[:header]):
        return False
    end = header + 1
    while end < len(lines) and TASK.fullmatch(lines[end]):
        end += 1
    if end == header + 1 or end == len(lines):
        return False

    # Permit only dpkg's error for the Chromium wrapper, then apt's summary.
    # Another snap task, failing package or other diagnostic rejects the log.
    unpack = UNPACK.fullmatch(lines[end])
    if unpack:
        summary_item = unpack[1]
        script = 'new chromium-browser package pre-installation script'
    elif lines[end] == CONFIGURE:
        summary_item = 'chromium-browser'
        script = 'installed chromium-browser package post-installation script'
    else:
        return False
    return lines[end + 1:] in (
        [f'{script} subprocess returned error exit status 1', SUMMARY, summary_item, *trailer]
        for trailer in ([], [APT_ERROR], [NEEDRESTART, APT_ERROR])
    )


def store_transaction_failure(manager, status, log):
    # apt-get reports transaction errors as 100; dpkg reports failed package
    # actions as 1, distinct from fatal errors (2). A matching transcript
    # cannot explain an abnormal exit after the failure was printed.
    return (manager, status) in (('apt-get', '100'), ('dpkg', '1')) and store_failure(log)


def self_test():
    # GitHub Ubuntu 24.04 outage excerpts, with IPs and Store object IDs replaced.
    download = ('- Download snap "core26" (750) from channel "stable" '
                '(Get "https://api.snapcraft.io/api/v1/snaps/download/core26_750.snap": '
                'read tcp 192.0.2.1:43364->192.0.2.2:443: read: connection reset by peer)')
    assertion = ('- Fetch and check assertions for snap "core26" (750) '
                 '(Get "https://api.snapcraft.io/v2/assertions/snap-revision/revision?max-format=0": '
                 'net/http: request canceled while waiting for connection '
                 '(Client.Timeout exceeded while awaiting headers))')
    prerequisite = ('- Ensure prerequisites for "chromium" are available '
                    '(cannot install prerequisite "gnome-core26": Post '
                    '"https://api.snapcraft.io/v2/snaps/refresh": context deadline exceeded)')
    assertion_status = ('- Fetch and check assertions for snap "mesa-2604" (123) '
                        '(cannot fetch assertion: got unexpected HTTP status code 408 via GET to '
                        '"https://api.snapcraft.io/v2/assertions/snap-revision/revision?max-format=0")')
    archive = '/var/cache/apt/archives/chromium-browser_2%3a1snap1-0ubuntu2_amd64.deb'
    preamble = [
        'Reading package lists...', 'The following NEW packages will be installed:', '  chromium-browser',
        'Need to get 0 B/50.0 kB of archives.',
        'Get:2 http://azure.archive.ubuntu.com/ubuntu noble/universe amd64 chromium-browser amd64 2:1snap1-0ubuntu2 [50.0 kB]',
        '=> Installing the chromium snap', '2026-12-01T18:07:36Z INFO Waiting for automatic snapd restart...',
        'Download snap "core26" (750) from channel "stable"     /',
    ]
    unpack = [f'dpkg: error processing archive {archive} (--unpack):',
              ' new chromium-browser package pre-installation script subprocess returned error exit status 1',
              SUMMARY, f' {archive}', APT_ERROR]
    configure = [CONFIGURE,
                 ' installed chromium-browser package post-installation script subprocess returned error exit status 1',
                 SUMMARY, ' chromium-browser']
    header = '\x1b[0m\x1b[?25h\x1b[K' + HEADER
    cases = (
        ('successful install', ['Setting up chromium-browser (2:1snap1-0ubuntu2) ...'], False),
        ('download reset', [*preamble, header, download, *unpack], True),
        ('assertion request canceled', [header, assertion, *unpack], True),
        ('prerequisite deadline', [header, prerequisite, *unpack], True),
        ('graphics snap assertion timeout', [header, assertion_status, *unpack], True),
        ('assertion server error', [header, assertion_status.replace('code 408', 'code 503'), *unpack], True),
        ('assertion refused', [header, assertion_status.replace('code 408', 'code 404'), *unpack], False),
        ('unknown snap assertion timeout', [header, assertion_status.replace('"mesa-2604"', '"snapd"'), *unpack], False),
        ('network timeout during configure', [header, download.replace(
            'read tcp 192.0.2.1:43364->192.0.2.2:443: read: connection reset by peer', 'i/o timeout'), *configure], True),
        ('hostname alone', ['curl: (28) Failed to connect to api.snapcraft.io: timeout', *unpack], False),
        ('different snap', [header, download.replace('"core26"', '"snapd"'), *unpack], False),
        ('prerequisite server response', [header, prerequisite.replace('context deadline exceeded', 'status 403'), *unpack], False),
        ('non-network assertion error', [header, '- Verify snap "chromium" (invalid assertion)', *unpack], False),
        ('mixed snap tasks', [header, download, '- Mount snap "chromium" (permission denied)', *unpack], False),
        ('mixed apt errors', ['E: Failed to fetch unrelated.deb', header, download, *unpack], False),
        ('mixed dpkg errors', [header, download, *unpack[:-1], ' other-package', APT_ERROR], False),
        ('wrong package script', [header, download, *unpack[:1], unpack[1].replace('status 1', 'status 2'), *unpack[2:]], False),
        ('missing install failure', [header, download], False),
    )
    for name, lines, expected in cases:
        if store_failure('\n'.join(lines)) != expected:
            sys.exit(f'{name}: expected store_failure={expected}')

    transactions = (
        ('ordinary install failure', 'apt-get', '100', unpack, True),
        ('abnormal install exit', 'apt-get', '137', unpack, False),
        ('ordinary recovery failure', 'dpkg', '1', configure, True),
        ('fatal recovery exit', 'dpkg', '2', configure, False),
        ('abnormal recovery exit', 'dpkg', '143', configure, False),
    )
    for name, manager, status, trailer, expected in transactions:
        if store_transaction_failure(manager, status, '\n'.join([header, download, *trailer])) != expected:
            sys.exit(f'{name}: expected store_transaction_failure={expected}')
    print(f'Snap Store classifier: {len(cases) + len(transactions)} cases passed')


if __name__ == '__main__':
    if sys.argv[1:] == ['--self-test']:
        self_test()
    elif len(sys.argv) == 4:
        manager, status, log_path = sys.argv[1:]
        sys.exit(0 if store_transaction_failure(manager, status, Path(log_path).read_text()) else 1)
    else:
        sys.exit('usage: snap-store-failure.py (apt-get|dpkg) STATUS LOG | --self-test')
