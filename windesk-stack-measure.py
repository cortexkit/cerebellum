import re
import sys
from pathlib import Path

base = sys.argv[1]
paths = list(Path('.').glob(f'{base}*.s'))
assert paths, 'missing Windows assembly'
frames = []
for path in paths:
    for block in re.split(r'^\s*\.seh_proc\s+', path.read_text(), flags=re.M)[1:]:
        name = block.split()[0]
        frame = 0
        x15 = 0
        for line in block.splitlines()[1:22]:
            if m := re.match(r'^\s*mov\s+x15, #(\S+)', line):
                x15 = int(m[1], 0)
            elif m := re.match(r'^\s*movk\s+x15, #(\S+), lsl #(\d+)', line):
                x15 |= int(m[1], 0) << int(m[2])
            elif re.match(r'^\s*sub\s+sp, sp, x15, lsl #4', line):
                frame += x15 * 16
                break
            elif m := re.match(r'^\s*sub\s+sp, sp, #(\d+)(?:, lsl #(\d+))?', line):
                frame += int(m[1]) << int(m[2] or 0)
        if frame >= 1024:
            frames.append((frame, name))
assert frames
for frame, name in sorted(frames, reverse=True)[:30]:
    print(f'{frame:8} {name[:250]}')
