"""Run the MVP acceptance suite without installing, restarting, pushing, or opening live data."""
import argparse
import json
from pathlib import Path
import re
import subprocess
import sys
import time

parser = argparse.ArgumentParser()
parser.add_argument('--output', type=Path, default=Path('target/mvp1-verification'))
args = parser.parse_args()
repo = Path(__file__).resolve().parents[1]
output = args.output.resolve()
output.mkdir(parents=True, exist_ok=True)
commands = [('cargo-test', ['cargo', 'test', '--workspace'])]
commands += [(path.stem, ['node', str(path)]) for path in sorted((repo / 'scripts').glob('test_*.mjs'))]
commands += [('release-build', ['cargo', 'build', '--release', '--workspace'])]
results = []
for name, command in commands:
    log = output / (name + '.log')
    print('RUN ' + ' '.join(command), flush=True)
    started = time.monotonic()
    with log.open('w', encoding='utf-8') as stream:
        result = subprocess.run(command, cwd=repo, stdout=stream, stderr=subprocess.STDOUT)
    text = log.read_text(encoding='utf-8', errors='replace')
    record = dict(name=name, command=command, exit_code=result.returncode,
                  elapsed_seconds=round(time.monotonic()-started, 2),
                  rust_warnings=len(re.findall(r'^warning(?:\[|:)', text, re.M)),
                  passed=sum(int(n) for n in re.findall(r'test result: ok\. (\d+) passed;', text)),
                  log=str(log))
    results.append(record)
    (output / 'summary.json').write_text(json.dumps(results, indent=2), encoding='utf-8')
    print(json.dumps(record), flush=True)
    if result.returncode or record['rust_warnings']:
        print(text[-8000:], flush=True)
        sys.exit(result.returncode or 1)
print('All workspace tests, frontend scripts, and release build passed with zero Rust warnings.', flush=True)
