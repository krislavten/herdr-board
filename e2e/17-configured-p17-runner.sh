#!/usr/bin/env bash
# 17-configured-p17-runner.sh — unmanaged protocol-22/current harness contract.
# The p17 filename is retained as a historical catalog name for compatibility.
# The disposable runner records startup/env evidence and never invokes a provider.
set -euo pipefail
. "$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)/lib.sh"

e2e_init
e2e_build
e2e_isolate
RUNNER="$E2E_TMP/p17-runner.sh"
PUBLIC="$E2E_TMP/public board"
EXIT_RECEIPT="$E2E_TMP/public-board-pane-exited"
cat >"$RUNNER" <<'RUNNER'
#!/usr/bin/env bash
set -euo pipefail
: "${BOARD_BIN:?BOARD_BIN required}"
: "${BOARD_CARD_ID:?BOARD_CARD_ID required}"
: "${BOARD_RUN_ID:?BOARD_RUN_ID required}"
: "${BOARD_PROMPT:?BOARD_PROMPT required}"
: "${BOARD_SYSTEM_PROMPT:?BOARD_SYSTEM_PROMPT required}"
: "${BOARD_SOCKET:?BOARD_SOCKET required}"
: "${HERDR_SOCKET_PATH:?HERDR_SOCKET_PATH required}"
out="$(dirname "$BOARD_SOCKET")/p17-runner-$BOARD_RUN_ID.json"
python3 - "$out" "$PWD" "$BOARD_CARD_ID" "$BOARD_RUN_ID" "$BOARD_PROMPT" "$BOARD_SYSTEM_PROMPT" "$BOARD_SOCKET" "$HERDR_SOCKET_PATH" "$BOARD_BIN" "$@" <<'PY'
import json, sys
path, cwd, card_id, run_id, prompt, system, board_socket, herdr_socket, board_bin, *argv = sys.argv[1:]
with open(path, "w", encoding="utf-8") as f:
    json.dump({"cwd": cwd, "card_id": int(card_id), "run_id": int(run_id),
               "prompt": prompt, "system_prompt": system,
               "herdr_socket": herdr_socket, "board_socket": board_socket,
               "board_bin": board_bin, "argv": argv}, f, ensure_ascii=False, indent=2)
PY
if [[ "$BOARD_PROMPT" != 'p17 exit fixture'* ]]; then
  "$BOARD_BIN" comment "p17 runner: exact startup/env evidence recorded"
  # Agent-originated callback, not a scenario-side infrastructure command.
  "$BOARD_BIN" done --outcome ok
fi
# Keep the pane alive for the structural checks, then let the bridge's own
# exit callback call the same public CLI. Always bound the wait.
for ((i=0; i<600; i++)); do
  [ ! -f "$(dirname "$out")/release-$BOARD_RUN_ID" ] || exit 0
  sleep 0.1
done
exit 1
RUNNER
chmod 700 "$RUNNER"
e2e_script_resource_register configured-runner p17-configured-runner "$RUNNER" \
  || fail "cannot record configured runner digest"
e2e_defer "e2e_script_remove_owned p17-configured-runner '$RUNNER'"
# Set a transparent CLI entrypoint at the daemon level rather than overriding
# BOARD_BIN in the runner's argv. The path deliberately contains a space.
python3 - "$HERDR_BOARD_CONFIG" "$RUNNER" "$BOARD_BIN" "$PUBLIC" "$EXIT_RECEIPT" <<'PY'
import json, shlex, sys
from pathlib import Path
p, runner, board, public, receipt = sys.argv[1:]
config = Path(p)
text = config.read_text().replace("[daemon]\n", "[daemon]\npublic_cli_path = " + json.dumps(public) + "\n", 1)
args = [runner, "literal argument with spaces", "line one\nline two", "{effort}"]
config.write_text(text + '\n[harness.p17-runner]\nefforts = ["low"]\nargv = ' + json.dumps(args) + "\n")
Path(public).write_text(
    '#!/bin/sh\nif [ "$1" = __pane-exited ]; then\n'
    f'  printf "%s\\n" "$*" >> {shlex.quote(receipt)}\nfi\n'
    f'exec {shlex.quote(board)} "$@"\n'
)
PY
chmod 700 "$PUBLIC"
e2e_script_resource_register temp-script p17-public-cli "$PUBLIC" \
  || fail "cannot record public CLI digest"
e2e_defer "e2e_script_remove_owned p17-public-cli '$PUBLIC'"
e2e_daemon_start
e2e_ws_create p17-runner; WS_ID="$E2E_WS"
workspace_panes="$(hrpc pane.list "{\"workspace_id\":\"$WS_ID\"}")"
EXPECTED_PANE_CWD="$(printf '%s' "$workspace_panes" | python3 -c '
import json, sys
panes=json.load(sys.stdin).get("panes", [])
cwds=[p.get("cwd") for p in panes if p.get("cwd")]
assert cwds, panes
print(cwds[0])
')"
printf '  disposable workspace pane cwd: %s\n' "$EXPECTED_PANE_CWD"
EXEC_ID="$(col_create '{"name":"P17 Runner","trigger":"auto"}')"

step "Dispatch configured harness through the protocol-22/current runner bridge"
card_json="$($BOARD_BIN card new --title 'P17 configured' \
  --description $'configured prompt with spaces\nand a newline' --harness p17-runner --effort low \
  --space-kind workspace --space-ref "$WS_ID" --json)"
CARD_ID="$(printf '%s' "$card_json" | jget id)"
mut "board move $CARD_ID 'P17 Runner' -> unmanaged pane run bridge"
e2e_board_herdr_mutate -- move "$CARD_ID" "P17 Runner" --json >/dev/null
outcome="$(wait_ok "$CARD_ID" 100)" || {
  printf '%s\n' '--- configured runner failure diagnostics (disposable session only) ---' >&2
  e2e_card_failure_diag "$CARD_ID"
  printf 'runner_records=%s\n' "$(find "$E2E_TMP" -maxdepth 1 -type f -name 'p17-runner-*.json' -printf . 2>/dev/null | wc -c)" >&2
  hrpc pane.list "{\"workspace_id\":\"$WS_ID\"}" >&2 2>/dev/null || true

  fail "configured runner outcome '$outcome'"
}
[ "$outcome" = ok ] || fail "configured runner did not complete ok (got '$outcome')"
RUN_ID="$(card_field "$CARD_ID" runs[-1].id)"
RECORD="$E2E_TMP/p17-runner-$RUN_ID.json"
SHOW="$E2E_TMP/p17-runner-show.json"
"$BOARD_BIN" card show "$CARD_ID" --json >"$SHOW"
[ -f "$RECORD" ] || fail "temporary runner did not execute (missing $RECORD)"
python3 - "$RECORD" "$SHOW" "$CARD_ID" "$RUN_ID" "$BOARD_SOCKET" "$HERDR_SOCKET_PATH" "$EXPECTED_PANE_CWD" "$PUBLIC" <<'PY'
import json, os, sys
x=json.load(open(sys.argv[1])); show=json.load(open(sys.argv[2]))
card, run, board, herdr, cwd, public = sys.argv[3:]
assert x["board_bin"] == public
assert x["card_id"] == int(card) and x["run_id"] == int(run)
assert x["argv"] == ["literal argument with spaces", "line one\nline two", "low"]
assert x["prompt"] == show["runs"][-1]["prompt_snapshot"]
assert x["prompt"].startswith("configured prompt with spaces\nand a newline\n\n")
assert x["system_prompt"].startswith("## herdr-board protocol\n")
assert "$BOARD_CARD_ID" in x["system_prompt"]
assert x["board_socket"] == board and x["herdr_socket"] == herdr
assert os.path.realpath(x["cwd"]) == os.path.realpath(cwd)
print("  configured argv preserved; card/run, BOARD_SYSTEM_PROMPT, sockets, canonical cwd exact")
PY

step "Assert configured pane structure and explicit completion behavior"
tabs_json="$(hrpc tab.list "{\"workspace_id\":\"$WS_ID\"}")"
panes_json="$(hrpc pane.list "{\"workspace_id\":\"$WS_ID\"}")"
python3 - "$tabs_json" "$panes_json" "$CARD_ID" <<'PY'
import json, re, sys
tabs=json.loads(sys.argv[1]).get("tabs",[]); panes=json.loads(sys.argv[2]).get("panes",[])
card=sys.argv[3]; card_tabs=[t for t in tabs if t.get("label")==f"card-{card}"]
assert len(card_tabs)==1
kp=[p for p in panes if p.get("tab_id")==card_tabs[0]["tab_id"]]
assert any(p.get("label") == f"card-{card}-anchor" and not p.get("agent") for p in kp)
assert any(re.search(rf"card-{card}-p17-runner(?:-r\d+)?$", p.get("label") or "") for p in kp)
print(f"  card tab {card_tabs[0]['tab_id']} has its shell anchor and configured runner pane")
PY
LAYOUT_PANE="$(printf '%s' "$panes_json" | python3 -c '
import json, re, sys
panes=json.load(sys.stdin).get("panes", [])
card=sys.argv[1]
matched=[p for p in panes if re.search(rf"card-{re.escape(card)}-p17-runner(?:-r\d+)?$", p.get("label") or "")]
assert len(matched) == 1
print(matched[0]["pane_id"])
' "$CARD_ID")"
layout_json="$(hrpc pane.layout "{\"pane_id\":\"$LAYOUT_PANE\"}")"
python3 - "$layout_json" "$LAYOUT_PANE" <<'PY'
import json, sys
pane_ids={p["pane_id"] for p in json.loads(sys.argv[1]).get("layout", {}).get("panes", [])}
assert sys.argv[2] in pane_ids
print("  pane.layout contains the exact configured runner pane")
PY

step "Exit a second configured runner before board done; verify the public CLI callback"
EXIT_CARD="$("$BOARD_BIN" card new --title 'P17 exit control' --description 'p17 exit fixture' \
  --harness p17-runner --effort low --space-kind workspace --space-ref "$WS_ID" --json | jget id)"
e2e_board_herdr_mutate -- move "$EXIT_CARD" "P17 Runner" --json >/dev/null
for ((i=0; i<100; i++)); do
  [[ "$(card_field "$EXIT_CARD" card.status)" != running ]] || break
  sleep 0.1
done
[[ "$(card_field "$EXIT_CARD" card.status)" = running ]] || fail "exit control did not start"
EXIT_RUN="$(card_field "$EXIT_CARD" runs[-1].id)"
: >"$E2E_TMP/release-$EXIT_RUN"
[[ "$(wait_ok "$EXIT_CARD" 60)" = fail ]] || fail "exit control did not finalize as fail"
grep -Fxq -- "__pane-exited --run-id $EXIT_RUN" "$EXIT_RECEIPT" || fail "public CLI missed exit argv"
[[ "$(card_field "$EXIT_CARD" runs[-1].result_summary)" = 'configured harness exited without calling board done' ]] \
  || fail "exit control did not finalize through run.pane_exited"
ok "public CLI received the exact exit argv and native Board finalized the open run"
