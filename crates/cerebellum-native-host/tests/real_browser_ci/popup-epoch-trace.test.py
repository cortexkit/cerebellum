#!/usr/bin/env python3
"""Exercise the instrumented copy with fake Chrome, never the operator's browser."""

from pathlib import Path
import runpy
import shutil
import subprocess
from tempfile import TemporaryDirectory


if __name__ == "__main__":
    here = Path(__file__).resolve().parent
    prepare = runpy.run_path(str(here / "extension-session.py"))["prepare_fixture_extension"]
    with TemporaryDirectory() as root:
        extension = prepare(here.parents[3] / "extension", Path(root), windows=True)
        source = here / "popup-epoch-trace.test.mjs"
        test = extension / "tests" / source.name
        shutil.copyfile(source, test)
        subprocess.run(["node", "--test", test], check=True, timeout=30)
