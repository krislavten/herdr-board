#!/usr/bin/env bash
# Provider-free real Herdr + Board; the held fake Pi stands in for KT #92.
set -euo pipefail
. "$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)/lib.sh"
trap e2e_cleanup EXIT
e2e_enable_fake_pi
e2e_boot

step 'HERDR MUTATION: dispatch a managed Pi in an owned workspace'
e2e_ws_create board-pi-identity-e2e
col_create '{"name":"Identity Execute","trigger":"auto"}' >/dev/null
card_json="$("$BOARD_BIN" card new --title 'Pi identity' --description 'Disposable managed Pi identity probe' \
  --harness pi --model p17/pi-identity --effort low --space-kind workspace --space-ref "$E2E_WS" --json)"
card="$(printf '%s' "$card_json" | jget id)"
e2e_board_herdr_mutate -- move "$card" 'Identity Execute' --json >/dev/null

step 'Observe a pre-promotion refusal, then a durable binding for the same process'
pane="$(python3 - "$BOARD_DB" "$E2E_TMP" "$card" <<'PY'
import pathlib, re, sqlite3, sys, time

path, tmp, card = sys.argv[1:]
db = sqlite3.connect(pathlib.Path(path).as_uri() + '?mode=ro', uri=True)
end = time.monotonic() + 45
while time.monotonic() < end:
    binding = db.execute('''SELECT i.run_id, i.pane_id, i.terminal_id, i.pid, i.generation, i.mismatch
                            FROM managed_pi_identity i JOIN runs r ON i.run_id = r.id
                            WHERE r.card_id = ? AND r.started_at IS NOT NULL AND r.ended_at IS NULL''', (card,)).fetchone()
    if binding:
        run, pane, terminal, pid, generation, marker = binding
        trace = pathlib.Path(tmp) / f'fake-pi-identity-{run}.log'
        if trace.is_file():
            receipts = re.findall(r'(?m)^(before_promotion=unavailable|registered) pid=(\d+)\n', trace.read_text())
            # The DB row can be visible before fake Pi appends its success
            # receipt. Wait for complete, newline-terminated evidence.
            if any(kind == 'registered' for kind, _ in receipts):
                assert receipts == [('before_promotion=unavailable', str(pid)), ('registered', str(pid))]
                assert terminal and generation and marker is None
                print(pane)
                break
    if db.execute('SELECT 1 FROM runs WHERE card_id = ? AND ended_at IS NOT NULL', (card,)).fetchone():
        raise SystemExit('Run finalized before the managed Pi binding and receipts were present')
    time.sleep(0.25)
else:
    raise SystemExit('No managed Pi binding and matching fixture trace')
PY
)" || fail 'pre-promotion refusal / successful registration proof missing'
run="$(card_field "$card" runs[-1].id)"
trace="$E2E_TMP/fake-pi-identity-$run.log"
[ -n "$pane" ] && [ -f "$trace" ] || fail 'run/pane trace missing'
before="$(hrpc pane.get "{\"pane_id\":\"$pane\"}")"

step 'Exit only the owned fixture Pi; a single sample cannot mark mismatch'
python3 - "$BOARD_DB" "$trace" "$run" <<'PY' || fail 'managed Pi mismatch lifecycle check failed'
import pathlib, sqlite3, sys, time

path, trace, run = sys.argv[1:]
db = sqlite3.connect(pathlib.Path(path).as_uri() + '?mode=ro', uri=True)
def state():
    return db.execute('''SELECT i.mismatch, r.ended_at, r.outcome, r.herdr_pane_id
                         FROM managed_pi_identity i JOIN runs r ON i.run_id = r.id
                         WHERE i.run_id = ?''', (run,)).fetchone()
base = state()
assert base and base[:3] == (None, None, None) and base[3]
pathlib.Path(trace + '.exit').touch(exist_ok=False)
start = time.monotonic()
while time.monotonic() - start < 95:
    value = state()
    if time.monotonic() - start < 20:
        assert value == base
    if value == ('gone', None, None, base[3]):
        print(f'  mismatch persisted after {time.monotonic() - start:.1f}s; run remains open')
        break
    assert value == base
    time.sleep(0.4)
else:
    raise SystemExit('The fixture exit did not produce a durable mismatch')
PY

after="$(hrpc pane.get "{\"pane_id\":\"$pane\"}")"
view="$("$BOARD_BIN" card show "$card" --json)"
python3 - "$before" "$after" "$view" "$pane" <<'PY' || fail 'retained pane / exactly one comment check failed'
import json, sys
before, after, view = (json.loads(raw) for raw in sys.argv[1:4])
pane = sys.argv[4]
x, y = before['pane'], after['pane']
assert x['pane_id'] == y['pane_id'] == pane
assert x['terminal_id'] == y['terminal_id'] and x['terminal_id']
comments = [c for c in view['comments'] if 'Managed Pi process mismatch' in c['body']]
assert len(comments) == 1 and comments[0]['author'] == 'system'
PY
ok 'pre-promotion retry bound the real process; exit marked once without finalizing or removing its pane'
