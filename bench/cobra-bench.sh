#!/bin/sh
set -e
dir=${1:-/tmp/difftrim-cobra}
bin=${DIFFTRIM:-difftrim}
cd "$dir"
export GOTOOLCHAIN=local
run() {
  "$bin" --plain --base main --head feature --match 'FAIL: TestExactArgs' "$@" --json /tmp/difftrim-bench.json \
    -- go test -count=1 -skip TestFailGen ./... >/dev/null 2>&1
  python3 -c "import json;d=json.load(open('/tmp/difftrim-bench.json'));print(' '.join(f'{k}={d[k]}' for k in ['mode','jobs','tests' if 'tests' in d else 'runs','wall_secs'] ), d.get('failing_alone',''), d.get('result_plus',''), d.get('result_minus',''))"
}
"$bin" --clean >/dev/null
run -j 1
run -j 4
run -j 1 --no-deps
run -j 4 --naive
run -j 1 --naive
rm -f /tmp/difftrim-bench.json
