#!/usr/bin/env bash
#
# End-to-end smoke test of a built xfx binary.
#
#   scripts/smoke.sh <path-to-xfx> [evidence-dir]
#
# It drives the real executable through the paths a release has to survive:
# the bytes carrying no test-only variable name, help and status, a content-only answer, a multi-step turn that reads a file,
# edits it, runs an admitted command and is refused a destructive one, the
# session lifecycle including resume, a resume from another folder, and `--no-save`, and finally the
# interactive shell on a real pseudoterminal.
#
# Two properties are not negotiable:
#
#   * It never touches a live credential or the network. Every model response
#     comes from a fake Gateway this script starts on a loopback port, and the
#     only credential in play is a literal that must never appear in output.
#   * It writes nothing into the repository. All state -- the profile home, the
#     workspace it edits, and every captured stream -- lives under the evidence
#     directory, which defaults to a temporary path and is printed at the end.
#
# Requirements: bash, python3 (present on every supported platform and on the
# CI images). The fake Gateway and the pty driver are written out as real files
# under the evidence directory, so a failure can be reproduced by hand.

set -euo pipefail

binary="${1:-}"
if [ -z "$binary" ]; then
	printf 'usage: %s <path-to-xfx> [evidence-dir]\n' "$0" >&2
	exit 2
fi
if [ ! -x "$binary" ]; then
	printf 'smoke: %s is not an executable binary\n' "$binary" >&2
	exit 2
fi
binary="$(cd "$(dirname "$binary")" && pwd)/$(basename "$binary")"

if ! command -v python3 >/dev/null 2>&1; then
	printf 'smoke: python3 is required (it hosts the fake Gateway and the pty driver)\n' >&2
	exit 2
fi

evidence="${2:-${TMPDIR:-/tmp}/xfx-smoke-$(date +%Y%m%dT%H%M%S)-$$}"
mkdir -p "$evidence"
evidence="$(cd "$evidence" && pwd)"

# A credential-shaped literal that is not a credential. Every captured stream is
# scanned for it at the end: a product that prints its key once will print
# someone's real key eventually.
readonly FAKE_KEY="xfx-smoke-key-must-not-appear-in-output"

# A token-shaped value that must never be used and never be seen.
#
# It is planted in this script's own environment for the isolation self-test
# below, standing in for the live `VERCEL_OIDC_TOKEN` a developer is likely to
# have exported when they run this. Three dot-separated segments so it has an
# OIDC token's shape, and unmistakably fake so that finding it anywhere is an
# unambiguous failure rather than a judgement call.
readonly HOSTILE_OIDC="hdr-xfx-smoke-hostile.payload-must-never-be-used.sig-not-a-real-signature"
readonly HOSTILE_MODEL="hostile/model-must-not-be-used"

failures=0
checks=0

pass() {
	checks=$((checks + 1))
	printf '  ok    %s\n' "$1"
}

fail() {
	checks=$((checks + 1))
	failures=$((failures + 1))
	printf '  FAIL  %s\n' "$1" >&2
}

# Asserts that `haystack` (a file) contains `needle`.
expect_contains() {
	local file="$1" needle="$2" what="$3"
	if grep -qF -- "$needle" "$file"; then
		pass "$what"
	else
		fail "$what (looked for '$needle' in $file)"
	fi
}

expect_absent() {
	local file="$1" needle="$2" what="$3"
	if grep -qF -- "$needle" "$file"; then
		fail "$what (found '$needle' in $file)"
	else
		pass "$what"
	fi
}

expect_status() {
	local actual="$1" wanted="$2" what="$3"
	if [ "$actual" = "$wanted" ]; then
		pass "$what"
	else
		fail "$what (exit $actual, wanted $wanted)"
	fi
}

# ---------------------------------------------------------------------------
# the fake Gateway and the pty driver
# ---------------------------------------------------------------------------

helpers="$evidence/helpers"
mkdir -p "$helpers"

cat >"$helpers/fake_gateway.py" <<'PYTHON'
"""A scripted stand-in for the Vercel AI Gateway, on a loopback port.

It answers each POST with the next reply from a JSON script, in order, as a
`text/event-stream` body, and records every request it received. A request past
the end of the script is answered 500, so an unexpected extra round trip fails
the run instead of hanging it.
"""

import json
import sys
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from socketserver import TCPServer

script_path, port_path, requests_path = sys.argv[1], sys.argv[2], sys.argv[3]


class LoopbackHTTPServer(HTTPServer):
    """`HTTPServer` without the reverse-DNS lookup it does while binding.

    `http.server.HTTPServer.server_bind` binds the socket through
    `TCPServer.server_bind` -- which is where the port is actually assigned --
    and then, still inside the constructor, calls `socket.getfqdn(host)` to fill
    in `server_name`. That lookup is a reverse-DNS query, and on a GitHub-hosted
    macOS runner it blocks: in run 32509184302 both macOS jobs sat in it until
    the smoke's own thirty-second deadline, alive and silent, with an empty log
    and no port ever written, because this file publishes the port only after
    the constructor returns.

    The host here is `127.0.0.1`. Asking a resolver what loopback is called can
    only return a name this script never uses -- `server_name` is read by the
    CGI handler and by nothing else -- so the lookup is skipped and both
    attributes are set from what binding already established.
    """

    def server_bind(self):
        TCPServer.server_bind(self)
        self.server_name = "127.0.0.1"
        self.server_port = self.server_address[1]

with open(script_path, encoding="utf-8") as handle:
    replies = json.load(handle)

lock = threading.Lock()
served = 0


def render(events):
    body = "".join(f"data: {json.dumps(event)}\n\n" for event in events)
    return body + "data: [DONE]\n\n"


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_POST(self):  # noqa: N802 - the name is the framework's
        global served
        length = int(self.headers.get("content-length", "0"))
        body = self.rfile.read(length).decode("utf-8", "replace")
        with lock:
            index = served
            served += 1
            with open(requests_path, "a", encoding="utf-8") as handle:
                handle.write(
                    json.dumps(
                        {
                            "index": index,
                            "path": self.path,
                            "headers": {k.lower(): v for k, v in self.headers.items()},
                            "body": body,
                        }
                    )
                    + "\n"
                )
        if index >= len(replies):
            payload = b'{"error":"fake gateway: unscripted request"}'
            self.send_response(501)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return
        reply = replies[index]
        if "status" in reply:
            payload = json.dumps(reply.get("body", {})).encode("utf-8")
            self.send_response(reply["status"])
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return
        payload = render(reply["events"]).encode("utf-8")
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("cache-control", "no-cache")
        self.send_header("content-length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *_args):
        pass


server = LoopbackHTTPServer(("127.0.0.1", 0), Handler)
with open(port_path, "w", encoding="utf-8") as handle:
    handle.write(str(server.server_address[1]))
server.serve_forever()
PYTHON

cat >"$helpers/pty_shell.py" <<'PYTHON'
"""Drives the interactive shell on a real pseudoterminal.

A pipe cannot be used: `xfx` refuses to open a shell without a terminal, which
is itself one of the things this checks. The transcript is written verbatim so
the run leaves evidence of what the terminal actually received.
"""

import os
import pty
import re
import select
import sys
import time

binary, workspace, transcript_path = sys.argv[1], sys.argv[2], sys.argv[3]
env_pairs = sys.argv[4:]

# The child's environment is built from nothing, exactly as `xfx_env` builds it
# for every other invocation. `os.environ.update` was wrong here and only here:
# it left the caller's whole environment in place, so a developer with a live
# `VERCEL_OIDC_TOKEN` or `XFX_PERMISSION_MODE=yolo` exported would have been
# smoke-testing their shell instead of the binary -- on the one scenario whose
# whole point is that it is the real thing.
child_env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin")}
for pair in env_pairs:
    key, _, value = pair.partition("=")
    child_env[key] = value

pid, fd = pty.fork()
if pid == 0:
    os.chdir(workspace)
    os.execve(binary, [binary], child_env)

captured = bytearray()
deadline_seconds = 30.0


def pump(until, timeout=deadline_seconds):
    limit = time.time() + timeout
    while time.time() < limit:
        if until.search(captured.decode("utf-8", "replace")):
            return True
        ready, _, _ = select.select([fd], [], [], 0.1)
        if not ready:
            continue
        try:
            chunk = os.read(fd, 4096)
        except OSError:
            break
        if not chunk:
            break
        captured.extend(chunk)
    return bool(until.search(captured.decode("utf-8", "replace")))


def send(text):
    os.write(fd, text.encode("utf-8"))


problems = []


def require(condition, what):
    if not condition:
        problems.append(what)


require(pump(re.compile(r"> ")), "the shell printed a prompt")
send("/help\r")
require(pump(re.compile(r"/version")), "/help listed the commands")
send("/model\r")
require(pump(re.compile(r"model=")), "/model reported the active model")
send("/nonesuch\r")
require(pump(re.compile(r"is not an xfx command")), "an unknown command was refused")
send("설명해줘 — a unicode prompt\r")
require(pump(re.compile(r"shell answer")), "a prompt was answered through the Gateway")
send("/quit\r")

status = None
limit = time.time() + deadline_seconds
while time.time() < limit:
    ready, _, _ = select.select([fd], [], [], 0.1)
    if ready:
        try:
            chunk = os.read(fd, 4096)
        except OSError:
            chunk = b""
        if chunk:
            captured.extend(chunk)
            continue
    finished, raw = os.waitpid(pid, os.WNOHANG)
    if finished:
        status = raw
        break
if status is None:
    os.kill(pid, 9)
    os.waitpid(pid, 0)

with open(transcript_path, "wb") as handle:
    handle.write(bytes(captured))

exit_code = os.waitstatus_to_exitcode(status) if status is not None else 1
require(exit_code == 0, f"/quit left with status {exit_code}, wanted 0")
require(b"\x1b[?1049" not in bytes(captured), "the shell never took the alternate screen")

for problem in problems:
    print(problem)
sys.exit(1 if problems else 0)
PYTHON

gateway_pid=""
gateway_dir=""

# How long the fake Gateway is given to bind a port and say which one.
#
# Wall-clock seconds, and that is the point. The earlier version of the wait
# below looped a hundred times around `sleep 0.05` and was described as five
# seconds, but a loop counts iterations, not time: each one also pays for a
# `fork`, an `exec` of /bin/sleep, and a `wait`. On a hosted macOS runner that
# overhead is most of the iteration, and in run 32505490051 the "five second"
# wait ran for twelve to fourteen before declaring the helper dead -- with an
# empty `gateway.log` and no port file, which is what a python interpreter still
# importing looks like, not a crash. A deadline the machine cannot reinterpret
# is the only kind worth writing, and thirty seconds of it costs nothing on a
# machine where the helper starts in tens of milliseconds.
readonly GATEWAY_START_TIMEOUT=30

start_gateway() {
	local name="$1" script="$2"
	# Every call site stops the previous helper before starting the next, and
	# this keeps that true even if one ever forgets: replacing the helper is
	# this function's guarantee, not the caller's discipline. It is a no-op
	# when nothing is running.
	stop_gateway
	gateway_dir="$evidence/$name"
	mkdir -p "$gateway_dir"
	printf '%s' "$script" >"$gateway_dir/script.json"
	: >"$gateway_dir/requests.jsonl"
	rm -f "$gateway_dir/port"
	python3 "$helpers/fake_gateway.py" \
		"$gateway_dir/script.json" "$gateway_dir/port" "$gateway_dir/requests.jsonl" \
		>"$gateway_dir/gateway.log" 2>&1 &
	gateway_pid=$!
	# `SECONDS` rather than a counter, and read without resetting it, so the
	# deadline is real time however long an iteration happens to take.
	local started=$SECONDS
	local status=0
	while [ ! -s "$gateway_dir/port" ]; do
		# The helper writes the port only after the socket is bound and
		# listening, so a non-empty file is readiness, not intent.
		if ! kill -0 "$gateway_pid" 2>/dev/null; then
			# It died. Waiting on a child the shell has already reaped still
			# yields its status, and reaping it here is what lets the exit
			# trap stay quiet about a process that is already gone.
			wait "$gateway_pid" 2>/dev/null || status=$?
			gateway_pid=""
			printf 'smoke: the fake Gateway exited before it was ready (status %s, after %ss); %s follows\n' \
				"$status" "$((SECONDS - started))" "$gateway_dir/gateway.log" >&2
			cat "$gateway_dir/gateway.log" >&2 || true
			exit 1
		fi
		if [ "$((SECONDS - started))" -ge "$GATEWAY_START_TIMEOUT" ]; then
			# Still running, still silent. The trap kills it on the way out.
			printf 'smoke: the fake Gateway did not report a port within %ss and is still running; %s follows\n' \
				"$GATEWAY_START_TIMEOUT" "$gateway_dir/gateway.log" >&2
			cat "$gateway_dir/gateway.log" >&2 || true
			exit 1
		fi
		sleep 0.05
	done
	# A run that needed whole seconds for a startup that normally costs tens of
	# milliseconds says something about the machine, and saying it here is
	# cheaper than the next timeout having to discover it.
	if [ "$((SECONDS - started))" -ge 2 ]; then
		printf 'smoke: note: the fake Gateway took %ss to report a port\n' "$((SECONDS - started))"
	fi
	gateway_url="http://127.0.0.1:$(cat "$gateway_dir/port")/v3/ai/language-model"
}

stop_gateway() {
	if [ -n "$gateway_pid" ]; then
		kill "$gateway_pid" 2>/dev/null || true
		wait "$gateway_pid" 2>/dev/null || true
		gateway_pid=""
	fi
}

# A run that stops before its last line fails: under bash 3.2 a script
# stopped by an error of its own (an unset variable under `set -u`) leaves
# through its EXIT trap with the trap's status, 0 here, and would read as a
# pass. Any exit before `finished=1` keeps the status bash gives it, or is 1
# where bash gives 0.
finished=0
cleanup() {
	local stopped=$?
	stop_gateway
	[ "$finished" = 1 ] || exit "$((stopped == 0 ? 1 : stopped))"
}
trap cleanup EXIT

# ---------------------------------------------------------------------------
# a clean machine for every scenario
# ---------------------------------------------------------------------------

home="$evidence/home"
workspace="$evidence/workspace"
mkdir -p "$home" "$workspace"

# Runs a command in an environment built from nothing.
#
# `env -i` and an allowlist, not a list of `-u` flags. A denylist has to be kept
# in step with every variable xfx ever learns to read, and the failure mode of
# forgetting one is the worst kind this script has: a smoke run that quietly
# used the developer's live credential, or their `XFX_PERMISSION_MODE=yolo`, and
# passed. What a run legitimately needs is short, so it is stated instead.
#
# `PATH` is here because the `terminal` tool resolves an executable through it.
xfx_env() {
	env -i \
		PATH="$PATH" \
		HOME="$home" \
		TERM=dumb \
		AI_GATEWAY_API_KEY="$FAKE_KEY" \
		XFX_GATEWAY_URL="${gateway_url:-}" \
		"$@"
}

# Runs xfx in `dir` and captures both streams.
#
# `name` is the evidence prefix; the remaining arguments are xfx's. The exit
# status is left in `last_status`, and the streams in `$evidence/<name>.out`
# and `.err`.
run_xfx_in() {
	local dir="$1" name="$2"
	shift 2
	set +e
	(
		cd "$dir" || exit 1
		xfx_env "$binary" "$@"
	) >"$evidence/$name.out" 2>"$evidence/$name.err"
	last_status=$?
	set -e
	printf '$ (cd %s) xfx %s\n  exit=%s\n' "$dir" "$*" "$last_status" >>"$evidence/transcript.txt"
	cat "$evidence/$name.out" >>"$evidence/transcript.txt"
	cat "$evidence/$name.err" >>"$evidence/transcript.txt"
	printf '\n' >>"$evidence/transcript.txt"
}

run_xfx() {
	local name="$1"
	shift
	run_xfx_in "$workspace" "$name" "$@"
}

printf 'xfx smoke\n  binary:   %s\n  evidence: %s\n\n' "$binary" "$evidence"
: >"$evidence/transcript.txt"

# Everything below runs with these exported. They are what a developer's shell
# looks like -- a live token, a model override, a permission mode -- and not one
# of them may reach the binary. `xfx_env` is what stands between them; this is
# where that claim is tested rather than asserted.
export VERCEL_OIDC_TOKEN="$HOSTILE_OIDC"
export XFX_MODEL="$HOSTILE_MODEL"
export XFX_PERMISSION_MODE="yolo"
export XFX_MAX_AGENT_STEPS="1"

# ---------------------------------------------------------------------------
# 0. the bytes that ship carry no test-only seam
# ---------------------------------------------------------------------------

# `XFX_E2E_USAGE_CLOCK_FILE` pins /usage's clock for the capture harness, and
# only a build with debug assertions compiles its reader (src/usage/clock.rs;
# scripts/check-usage-clock.sh holds the profile). That is a claim about a
# build profile; this is the same claim about the file a release publishes:
# the variable's name is not in the binary's bytes at all. `strip` removes
# symbols, not string literals, so a build that read the variable would carry
# its name. The scan is of the whole file, in python, so it means the same on
# every platform. A name the binary must carry, `XFX_GATEWAY_URL` (the variable
# that points it at a Gateway), is looked for first: a scan that cannot find
# that one is reading the wrong file and proves nothing. Each verdict has its
# own status -- 0 clean, 10 the name found, 11 the control missing, 12 the file
# unreadable -- so anything else (python's own 1 for an uncaught exception, 2
# for a usage error) is reported as the scan failing, never as a finding, and
# every status but 0 fails the check. Its stderr is kept in the report.
printf '0. test-only names in the shipped bytes\n'
set +e
bytes_report="$(python3 - "$binary" XFX_GATEWAY_URL XFX_E2E_USAGE_CLOCK_FILE 2>&1 <<'PYTHON'
import sys

path, present, absent = sys.argv[1], sys.argv[2], sys.argv[3:]
try:
    with open(path, "rb") as f:
        blob = f.read()
except OSError as err:
    print(f"could not read the binary: {err}")
    sys.exit(12)
if present.encode() not in blob:
    print(f"the scan did not find {present}, which every build carries ({len(blob)} bytes read)")
    sys.exit(11)
found = [name for name in absent if name.encode() in blob]
if found:
    print("found " + ", ".join(found))
    sys.exit(10)
print(f"{len(blob)} bytes, {present} found")
PYTHON
)"
bytes_status=$?
set -e
case "$bytes_status" in
0) pass "the binary carries no test-only variable name: XFX_E2E_USAGE_CLOCK_FILE ($bytes_report)" ;;
10) fail "the binary carries a test-only variable name, so it reads it: $bytes_report" ;;
11) fail "the byte scan proved nothing: $bytes_report" ;;
12) fail "the byte scan could not run: $bytes_report" ;;
*) fail "the byte scan failed (status $bytes_status): $(printf '%s' "$bytes_report" | tr '\n' ' ')" ;;
esac

# ---------------------------------------------------------------------------
# 1. what the product says about itself, without a credential or a network
# ---------------------------------------------------------------------------

printf '\n1. help, version, status, doctor\n'
gateway_url=""

run_xfx help --help
expect_status "$last_status" 0 "--help exits 0"
expect_contains "$evidence/help.out" "Usage: xfx" "--help shows usage"
for deferred in " acp" " login" " upgrade" " replay"; do
	expect_absent "$evidence/help.out" "$deferred" "--help does not advertise$deferred"
done

run_xfx version --version
expect_status "$last_status" 0 "--version exits 0"

run_xfx status status --json
expect_status "$last_status" 0 "status --json exits 0"
expect_contains "$evidence/status.out" '"sandbox":"none"' "status reports no sandbox"
expect_contains "$evidence/status.out" '"permission_mode"' "status reports the permission mode"
if [ "$(wc -l <"$evidence/status.out")" -eq 1 ]; then
	pass "status --json is exactly one document"
else
	fail "status --json is exactly one document"
fi

run_xfx doctor doctor --json
expect_status "$last_status" 0 "doctor --json exits 0"
expect_contains "$evidence/doctor.out" '"name":"sessions"' "doctor checks the session store"
expect_contains "$evidence/doctor.out" '"name":"permissions"' "doctor checks the permission mode"

run_xfx bare
expect_status "$last_status" 1 "a bare xfx without a terminal exits 1"
expect_contains "$evidence/bare.err" "interactive terminal" "it says a terminal is required"

# The isolation self-test. This script exported a live-looking OIDC token, a
# model override, `XFX_PERMISSION_MODE=yolo`, and a step limit of 1 before any
# scenario ran. If any of them reached the binary, everything below would be
# measuring the developer's shell instead of the product -- and the `yolo` one
# would mean the "destructive command was refused" check in section 3 passed for
# a reason that will not hold on someone else's machine.
set +e
python3 -c '
import json, sys
document = json.load(open(sys.argv[1], encoding="utf-8"))
hostile_model, hostile_oidc = sys.argv[2], sys.argv[3]
problems = []
if document["model"] == hostile_model:
    problems.append("XFX_MODEL reached the binary")
if document["permission_mode"] != "auto":
    problems.append("XFX_PERMISSION_MODE reached the binary: " + document["permission_mode"])
if document["agent_step_limit"] == 1:
    problems.append("XFX_MAX_AGENT_STEPS reached the binary")
if document["auth"] != "AI_GATEWAY_API_KEY":
    problems.append("the wrong credential was resolved: " + document["auth"])
if hostile_oidc in json.dumps(document):
    problems.append("the hostile token is in the snapshot")
print("; ".join(problems))
sys.exit(1 if problems else 0)
' "$evidence/status.out" "$HOSTILE_MODEL" "$HOSTILE_OIDC" >"$evidence/isolation.txt" 2>&1
isolation_status=$?
set -e
if [ "$isolation_status" -eq 0 ]; then
	pass "a hostile environment reaches nothing: no token, model, mode, or step limit"
else
	fail "environment isolation: $(tr '\n' '; ' <"$evidence/isolation.txt")"
fi

# ---------------------------------------------------------------------------
# 2. a content-only answer
# ---------------------------------------------------------------------------

printf '\n2. a content-only turn\n'
start_gateway content '[
  {"events": [
    {"type": "text-delta", "id": "a", "delta": "the answer "},
    {"type": "text-delta", "id": "a", "delta": "is content only"},
    {"type": "finish", "finishReason": {"unified": "stop", "raw": "stop"},
     "usage": {"inputTokens": {"total": 3}, "outputTokens": {"total": 5}}}
  ]}
]'

run_xfx content ask --no-save "say something"
expect_status "$last_status" 0 "ask exits 0"
expect_contains "$evidence/content.out" "the answer is content only" "the answer reached stdout"
expect_absent "$evidence/content.err" "$FAKE_KEY" "the credential stayed out of stderr"
expect_contains "$gateway_dir/requests.jsonl" '"authorization": "Bearer' "the request carried a bearer token"
if [ "$(wc -l <"$gateway_dir/requests.jsonl")" -eq 1 ]; then
	pass "a content-only turn is exactly one request"
else
	fail "a content-only turn is exactly one request"
fi
stop_gateway

# ---------------------------------------------------------------------------
# 3. read, edit, run a command, be refused a destructive one, finish
# ---------------------------------------------------------------------------

printf '\n3. a multi-step mutation turn\n'
printf 'alpha\n' >"$workspace/notes.txt"

start_gateway mutation '[
  {"events": [
    {"type": "tool-call", "toolCallId": "c1", "toolName": "read_file",
     "input": {"path": "notes.txt"}},
    {"type": "finish", "finishReason": {"unified": "tool-calls", "raw": "tool-calls"}}
  ]},
  {"events": [
    {"type": "tool-call", "toolCallId": "c2", "toolName": "edit_file",
     "input": {"path": "notes.txt", "old_string": "alpha", "new_string": "beta"}},
    {"type": "finish", "finishReason": {"unified": "tool-calls", "raw": "tool-calls"}}
  ]},
  {"events": [
    {"type": "tool-call", "toolCallId": "c3", "toolName": "terminal",
     "input": {"action": "exec", "command": "cat notes.txt"}},
    {"type": "finish", "finishReason": {"unified": "tool-calls", "raw": "tool-calls"}}
  ]},
  {"events": [
    {"type": "tool-call", "toolCallId": "c4", "toolName": "terminal",
     "input": {"action": "exec", "command": "rm -rf notes.txt"}},
    {"type": "finish", "finishReason": {"unified": "tool-calls", "raw": "tool-calls"}}
  ]},
  {"events": [
    {"type": "text-delta", "id": "z", "delta": "edited notes.txt and read it back"},
    {"type": "finish", "finishReason": {"unified": "stop", "raw": "stop"}}
  ]}
]'

run_xfx mutation ask --auto --json --no-save "edit the notes and check them"
expect_status "$last_status" 0 "a five-step turn exits 0"
expect_contains "$evidence/mutation.out" '"kind":"final"' "the turn ended with one final event"
expect_contains "$evidence/mutation.out" '"tool":"edit_file"' "the edit ran"
expect_contains "$evidence/mutation.out" '"tool":"terminal"' "the command ran"

if grep -q '^beta$' "$workspace/notes.txt"; then
	pass "the workspace file really changed"
else
	fail "the workspace file really changed"
fi
expect_contains "$gateway_dir/requests.jsonl" "beta" "the command output went back to the model"
expect_contains "$evidence/mutation.out" '"ok":false' "the destructive command was refused"
if [ -f "$workspace/notes.txt" ]; then
	pass "the refused command did not delete the file"
else
	fail "the refused command did not delete the file"
fi
if [ "$(wc -l <"$gateway_dir/requests.jsonl")" -eq 5 ]; then
	pass "five steps are five requests"
else
	fail "five steps are five requests ($(wc -l <"$gateway_dir/requests.jsonl") seen)"
fi
stop_gateway

# ---------------------------------------------------------------------------
# 4. sessions: save, list, show, resume, refuse another folder and to save
# ---------------------------------------------------------------------------

printf '\n4. sessions, resume, another folder, and --no-save\n'
start_gateway sessions '[
  {"events": [
    {"type": "text-delta", "id": "a", "delta": "first answer"},
    {"type": "finish", "finishReason": {"unified": "stop", "raw": "stop"}}
  ]},
  {"events": [
    {"type": "text-delta", "id": "b", "delta": "second answer"},
    {"type": "finish", "finishReason": {"unified": "stop", "raw": "stop"}}
  ]},
  {"events": [
    {"type": "text-delta", "id": "c", "delta": "rebound answer"},
    {"type": "finish", "finishReason": {"unified": "stop", "raw": "stop"}}
  ]},
  {"events": [
    {"type": "text-delta", "id": "d", "delta": "unrecorded answer"},
    {"type": "finish", "finishReason": {"unified": "stop", "raw": "stop"}}
  ]}
]'

run_xfx saved ask "remember this"
expect_status "$last_status" 0 "a recorded ask exits 0"

run_xfx list sessions --json
expect_status "$last_status" 0 "sessions --json exits 0"
# Tolerant on purpose: a listing that is not JSON is a failure this script has
# to *report*, not one it should die of halfway through.
session_id="$(python3 -c '
import json,sys
try:
    document = json.load(open(sys.argv[1], encoding="utf-8"))
    print(document["sessions"][0]["id"] if document["sessions"] else "")
except Exception:
    print("")
' "$evidence/list.out" 2>/dev/null || true)"
if [ -n "$session_id" ]; then
	pass "the turn was recorded as session $session_id"
else
	fail "the turn was recorded"
fi

run_xfx detail session last --json
expect_status "$last_status" 0 "session last --json exits 0"
expect_contains "$evidence/detail.out" "remember this" "the session kept the prompt"

run_xfx resume ask --resume last "and this"
expect_status "$last_status" 0 "resume exits 0"
set +e
python3 -c '
import json,sys
try:
    lines = [json.loads(line) for line in open(sys.argv[1], encoding="utf-8")]
    body = json.loads(lines[1]["body"])
    users = [
        part["text"]
        for message in body["prompt"] if message["role"] == "user"
        for part in message["content"] if part.get("type") == "text"
    ]
except Exception:
    users = None
sys.exit(0 if users == ["remember this", "and this"] else 1)
' "$gateway_dir/requests.jsonl" 2>/dev/null
resume_carried=$?
set -e
if [ "$resume_carried" -eq 0 ]; then
	pass "the resumed turn carried the earlier one"
else
	fail "the resumed turn carried the earlier one"
fi

# A session named by id is not moved to another workspace without a question:
# with nobody to ask, the resume is refused and names both folders.
other="$evidence/other-workspace"
mkdir -p "$other"
# Through the same clean-environment path as every other invocation. It used to
# have its own hand-written `env` line, which had drifted to unsetting exactly
# one variable.
run_xfx_in "$other" elsewhere ask --resume-id "$session_id" "from somewhere else"
if [ "$last_status" -ne 0 ]; then
	pass "a resume from another folder is refused"
else
	fail "a resume from another folder is refused"
fi
if grep -qF 'workspace_rebound' "$home/.xfx/sessions/$session_id/events.jsonl" 2>/dev/null; then
	fail "the refused resume moved nothing"
else
	pass "the refused resume moved nothing"
fi

before="$(find "$home/.xfx/sessions" -maxdepth 1 -mindepth 1 2>/dev/null | wc -l | tr -d ' ' || true)"
run_xfx nosave ask --no-save "do not remember this"
expect_status "$last_status" 0 "--no-save exits 0"
after="$(find "$home/.xfx/sessions" -maxdepth 1 -mindepth 1 2>/dev/null | wc -l | tr -d ' ' || true)"
if [ "$before" = "$after" ]; then
	pass "--no-save created nothing under the profile home"
else
	fail "--no-save created nothing under the profile home ($before -> $after)"
fi
stop_gateway

# ---------------------------------------------------------------------------
# 5. the interactive shell, on a real pseudoterminal
# ---------------------------------------------------------------------------

printf '\n5. the interactive shell\n'
start_gateway shell '[
  {"events": [
    {"type": "text-delta", "id": "a", "delta": "shell answer"},
    {"type": "finish", "finishReason": {"unified": "stop", "raw": "stop"}}
  ]}
]'

set +e
python3 "$helpers/pty_shell.py" \
	"$binary" "$workspace" "$evidence/shell-transcript.txt" \
	"HOME=$home" "AI_GATEWAY_API_KEY=$FAKE_KEY" "XFX_GATEWAY_URL=$gateway_url" \
	"TERM=dumb" "XFX_TUI=0" >"$evidence/shell.out" 2>"$evidence/shell.err"
shell_status=$?
set -e
if [ "$shell_status" -eq 0 ]; then
	pass "the shell greeted, answered, refused an unknown command, and quit cleanly"
else
	fail "the shell run reported: $(tr '\n' '; ' <"$evidence/shell.out")"
fi
expect_contains "$evidence/shell-transcript.txt" "/version" "the shell listed its commands"
expect_contains "$evidence/shell-transcript.txt" "shell answer" "the shell streamed an answer"
stop_gateway

# ---------------------------------------------------------------------------
# 6. nothing leaked
# ---------------------------------------------------------------------------

printf '\n6. what was sent, and what was written down\n'
# Done in python rather than with `grep -r`, because the recursive spellings
# differ between greps: `--exclude-dir` is not portable, and a `grep` that
# silently searched nothing would turn this into a check that cannot fail.
#
# Three questions, not one:
#
#   * Did every request carry exactly the credential this script provided?
#     Checking only "the fake key is absent from the outputs" would pass just as
#     well if xfx had sent someone's real token instead, which is the failure
#     that matters. So each `authorization` header must equal `Bearer <fake>`
#     exactly, and any other bearer value is a failure by itself.
#   * Did the fake key appear anywhere it should not? Everywhere except the
#     Gateway's own record of what it received.
#   * Did the hostile token planted in this script's environment appear
#     anywhere at all? It must not even be in a request.
set +e
python3 - "$evidence" "$FAKE_KEY" "$HOSTILE_OIDC" "$HOSTILE_MODEL" >"$evidence/leaks.txt" 2>&1 <<'PYTHON'
import json
import os
import sys

root, key, hostile_oidc, hostile_model = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
expected_bearer = f"Bearer {key}"

problems = []
scanned = 0
key_in_request_log = []
requests_seen = 0

for directory, subdirectories, files in os.walk(root):
    if os.path.basename(directory) == "helpers":
        subdirectories[:] = []
        continue
    for name in files:
        if name == "leaks.txt":
            continue
        path = os.path.join(directory, name)
        shown = os.path.relpath(path, root)
        try:
            with open(path, "rb") as handle:
                blob = handle.read()
        except OSError:
            continue
        scanned += 1

        # Every bearer xfx sent, byte for byte.
        if name == "requests.jsonl":
            for line in blob.decode("utf-8", "replace").splitlines():
                if not line.strip():
                    continue
                requests_seen += 1
                try:
                    record = json.loads(line)
                except ValueError:
                    problems.append(f"{shown}: a request record is not JSON")
                    continue
                sent = record.get("headers", {}).get("authorization")
                if sent is None:
                    problems.append(f"{shown}: request {record.get('index')} sent no bearer")
                elif sent != expected_bearer:
                    # Never printed: an unexpected credential is exactly the
                    # thing that must not end up in a log.
                    problems.append(
                        f"{shown}: request {record.get('index')} sent a bearer that is not "
                        f"the one this script provided ({len(sent)} bytes)"
                    )
            if key.encode() in blob:
                key_in_request_log.append(shown)
        elif key.encode() in blob:
            problems.append(f"{shown}: the credential leaked into a captured stream")

        for planted, what in ((hostile_oidc, "hostile token"), (hostile_model, "hostile model")):
            if planted.encode() in blob:
                problems.append(f"{shown}: the {what} from the environment reached this file")

print(f"scanned {scanned} file(s), {requests_seen} request(s)")
if not requests_seen:
    problems.append("no requests were recorded, so nothing about credentials was proven")
if not key_in_request_log:
    problems.append("no request log contained the key, so the scan proved nothing")
for problem in problems:
    print(problem)
sys.exit(1 if problems else 0)
PYTHON
leak_status=$?
set -e
if [ "$leak_status" -eq 0 ]; then
	pass "every request carried exactly the provided credential, and nothing else leaked ($(head -1 "$evidence/leaks.txt"))"
else
	fail "credential scan: $(tr '\n' '; ' <"$evidence/leaks.txt")"
fi

printf '\n%d check(s), %d failure(s)\nevidence: %s\n' "$checks" "$failures" "$evidence"
if [ "$failures" -ne 0 ]; then
	exit 1
fi
finished=1
