#!/usr/bin/env bash
#
# Proves that scripts/check-preview-contract.sh fails what it exists to fail.
#
#   scripts/test-preview-contract.sh
#
# A contract check that passes the real workflow has only shown that it passes
# the real workflow. The checks that keep a preview per epic -- the path filter,
# the trigger set, the epoch gate in preflight and the condition on the jobs
# behind it, the epoch file itself -- and the ones that keep the tap key inside
# its `main`-only environment are each one line that can be deleted in a hurry,
# and a check that no longer notices the deletion goes on reporting `ok`.
#
# So each case below breaks one of those things in a scratch copy of the tree,
# runs the contract check against the copy, and requires exit 1 together with
# the problem that names that break: a mutant caught for some other reason is
# not proof the check for this one works. An unbroken copy has to pass first,
# or every "caught" mutant could be the harness failing everything. And the
# unbroken copy, stopped right after the check installs its EXIT trap, must
# fail: a check that stops early must not pass.
#
# Requires what the contract check requires: ruby and git.

set -euo pipefail

# BSD grep -- macOS's -- puts `GREP_OPTIONS` in front of every argument list:
# a `-v` there makes "the log names this mutant's own break" true of any
# log with another line, so a mutant caught for another reason counts. (GNU grep 3.8 ignores it.) This script's options are its own;
# scripts/test-gate-env.sh holds it to that.
unset GREP_OPTIONS

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

check="$repo_root/scripts/check-preview-contract.sh"
work="$(mktemp -d "${TMPDIR:-/tmp}/xfx-preview-mutants.XXXXXX")"
# A run that stops before its last line fails: under bash 3.2 a script
# stopped by an error of its own (an unset variable under `set -u`) leaves
# through its EXIT trap with the trap's status, 0, and would read as a pass.
# Any exit before `finished=1` keeps the status bash gives it, or is 1 where
# bash gives 0.
# No trap on HUP, INT or TERM: one there ran the cleanup and went on without
# its scratch directory; without one the shell runs this trap and dies of the
# signal.
finished=0
trap 'stopped=$?; rm -rf "$work"; [ "$finished" = 1 ] || exit "$((stopped == 0 ? 1 : stopped))"' EXIT

failures=0
caught=0
passed=0

# A scratch tree holding what the contract check reads from one: every
# workflow, the epoch file and the README.
tree_for() {
	local root="$work/$1"
	mkdir -p "$root/.github/workflows"
	cp .github/workflows/*.yml "$root/.github/workflows/"
	cp .github/preview-epoch "$root/.github/preview-epoch"
	cp README.md "$root/README.md"
	printf '%s\n' "$root"
}

# One edit to the workflow text, refused unless it lands exactly once: a
# mutation that matched nothing would leave the real workflow, which passes,
# and report that as a check that failed to catch it.
#
#   mutate <root> <case> [workflow file, preview.yml when left out]
mutate() {
	ruby - "$1/.github/workflows/${3:-preview.yml}" "$2" <<'RUBY'
path, name = ARGV
text = File.read(path)

paths_line = "    paths: [.github/preview-epoch]\n"
job_condition = "    if: needs.preflight.outputs.publish == 'true'\n"
environment_line = "    environment: preview\n"

once = lambda do |from, to|
  count = text.scan(from).length
  abort "mutation #{name}: #{from.inspect} occurs #{count} times, expected once" unless count == 1
  text = text.sub(from) { to }
end

# The condition is the same line in both jobs; this removes the one in `job`.
unconditional = lambda do |job|
  start = text.index("\n  #{job}:\n") or abort "mutation #{name}: no #{job} job"
  finish = text.index(/\n  [a-z]+:\n/, start + 1) || text.length
  at = text.index(job_condition, start)
  abort "mutation #{name}: #{job} has no condition to remove" if at.nil? || at > finish
  text = text[0...at] + text[(at + job_condition.length)..]
end

# The line a workflow's `rustup <verb>` command is on, and the exact release
# it names there -- its first word after the verb that is neither an option
# nor an option's value, wherever the options stand -- so a mutant moves with
# the pin and with the command's spelling.
rustup_line = lambda do |verb|
  line = text[/^ *rustup #{verb} [^\n]*\n/] or abort "mutation #{name}: no `rustup #{verb}` line"
  value_next = false
  release = line.split.drop(1 + verb.split.length).find do |word|
    if value_next
      value_next = false
    elsif word.start_with?("-")
      value_next = %w[--profile -c --component -t --target].include?(word)
      false
    else
      true
    end
  end
  abort "mutation #{name}: `rustup #{verb}` names no exact release" unless release.to_s.match?(/\A[0-9]+(?:\.[0-9]+)+\z/)
  [line, release]
end

# `line` with the release it names swapped for `to`.
swap = lambda do |line, release, to|
  line.sub(/(?<= )#{Regexp.escape(release)}(?=[ \n])/) { to }
end

# `line` continued after its `rustup` word onto a further-indented line.
continued = lambda do |line|
  line.sub(/\A( *)rustup /) { "#{Regexp.last_match(1)}rustup \\\n#{Regexp.last_match(1)}  " }
end

# The workflow's install rewritten with its options first and the toolchain
# last: a spelling the check must pass, and one the mutants must still read.
options_first = lambda do
  line, release = rustup_line.("toolchain install")
  options = line.split.drop(3) - [release]
  once.(line, "#{line[/\A */]}rustup toolchain install #{options.join(" ")} #{release}\n")
end

case name
when "paths-dropped" then once.(paths_line, "")
when "paths-everything" then once.(paths_line, "    paths: [\"**\"]\n")
when "paths-renamed" then once.(paths_line, "    paths: [.github/epoch]\n")
when "tags-added" then once.(paths_line, paths_line + "    tags: [\"preview-*\"]\n")
when "dispatch-added" then once.(paths_line, paths_line + "  workflow_dispatch:\n")
when "gate-removed"
  lines = text.lines
  start = lines.index("      - name: Publish only if this push bumps the preview epoch\n") or
    abort "mutation #{name}: no epoch gate step"
  finish = (start + 1...lines.length).find { |i| lines[i].match?(/\A      (- |#)|\A  \S/) }
  text = (lines[0...start] + lines[finish..]).join
when "gate-always-publishes" then once.("if [ \"$changed\" = \"$epoch\" ]; then", "if true; then")
when "build-unconditional" then unconditional.("build")
when "publish-unconditional" then unconditional.("publish")
# The id preflight names the build with, not stamped, or stamped from
# something else: the binary would say another build's minute, or none.
when "id-unstamped" then once.("          XFX_BUILD_ID: ${{ needs.preflight.outputs.build_id }}\n", "")
when "id-from-sha" then once.("XFX_BUILD_ID: ${{ needs.preflight.outputs.build_id }}",
                              "XFX_BUILD_ID: ${{ needs.preflight.outputs.sha12 }}")
when "id-unchecked" then once.("[0-9]{4}-[0-9]{2}-[0-9]{2}-[0-9]{4}-[0-9a-f]{12}", "[0-9a-z-]+")
# The binary stamped and never asked: the step still names build_id (it is
# passed in), but nothing compares the version line with it.
when "version-unasserted"
  once.("          if not str(status.get(\"version\")).endswith(f\" (preview {build_id})\"):\n" \
        "              problems.append(\n" \
        "                  f\"version is {status.get('version')!r}, expected it to end ' (preview {build_id})'\"\n" \
        "              )\n", "")
when "environment-dropped" then once.(environment_line, "")
when "environment-renamed" then once.(environment_line, "    environment: production\n")
when "environment-on-preflight"
  once.("    name: preflight\n", "    name: preflight\n" + environment_line)
when "key-without-environment"
  once.("    timeout-minutes: 75\n",
        "    timeout-minutes: 75\n    env:\n      TAP_PUSH_KEY: ${{ secrets.TAP_PUSH_KEY }}\n")
when "build-whole-context"
  once.("    timeout-minutes: 75\n", "    timeout-minutes: 75\n    env:\n      ALL: ${{ toJSON(secrets) }}\n")
when "build-bracket-key"
  once.("    timeout-minutes: 75\n", "    timeout-minutes: 75\n    env:\n      KEY: ${{ secrets['TAP_PUSH_KEY'] }}\n")
# A `}}` inside a string literal is not the end of the expression to GitHub;
# a scanner that stops there never reaches the read that follows it.
when "build-brace-literal"
  once.("    timeout-minutes: 75\n",
        "    timeout-minutes: 75\n    env:\n      ALL: ${{ contains('}}', 'x') || toJSON(secrets) }}\n")
when "publish-action-whole-context"
  once.("      - name: Collect every asset\n",
        "      - name: Report\n        uses: actions/github-script@v7\n        with:\n" \
        "          script: ${{ toJSON(secrets) }}\n\n      - name: Collect every asset\n")
# The build's toolchain moved off ci.yml's pin: to a channel, to another exact
# release, or in its default alone. The pin is read from the workflow, as the
# check reads it from ci.yml, so moving the pin leaves these mutants standing.
# The same three edits break release.yml, sweep.yml and sweep-full.yml, which
# are held to ci.yml's pin as well.
when "toolchain-stable", "release-stable"
  line, release = rustup_line.("toolchain install")
  once.(line, swap.(line, release, "stable"))
when "toolchain-other-version", "sweep-other-version"
  line, release = rustup_line.("toolchain install")
  once.(line, swap.(line, release, "1.98.0"))
when "default-stable", "sweep-full-default-stable", "ci-default-stable"
  line, release = rustup_line.("default")
  once.(line, swap.(line, release, "stable"))
# A backslash at a line's end continues the command: the shell runs these as
# `rustup toolchain install stable ...` and `rustup default stable`.
when "release-continued-stable"
  line, release = rustup_line.("toolchain install")
  once.(line, swap.(continued.(line), release, "stable"))
when "sweep-continued-default-stable"
  line, release = rustup_line.("default")
  once.(line, swap.(continued.(line), release, "stable"))
# ci.yml's own pin: a second install on its install line, after `;`, and a
# ci.yml with no mapping in it at all.
when "ci-second-install"
  line, = rustup_line.("toolchain install")
  once.(line, line.chomp + "; rustup toolchain install stable\n")
when "ci-empty" then text = "# ci.yml, emptied to one comment\n"
when "ci-null" then text = "null\n"
# The second review's four: what the shell runs as rustup, written so that a
# reader of words would miss it -- quoted words, `override`, a ` # ` inside a
# quoted argument ahead of the command, and the word itself split by a
# backslash-newline. Each must be refused or read, never read past.
when "ci-quoted-default"
  line, = rustup_line.("default")
  once.(line, line.chomp + "; rustup \"default\" \"stable\"\n")
when "ci-override-quoted"
  line, = rustup_line.("default")
  once.(line, line.chomp + "; rustup override set \"stable\"\n")
when "ci-comment-hidden"
  line, = rustup_line.("default")
  once.(line, line.chomp + "; printf '%s\\n' ' # setup'; rustup default stable\n")
when "ci-split-identifier"
  line, = rustup_line.("default")
  indent = line[/\A */]
  once.(line, "#{line}#{indent}rus\\\n#{indent}tup default stable\n")
# The third review's: a job that installs the pin and never makes it the
# default, so its bare cargo runs whatever the runner selected.
when "release-default-dropped", "sweep-default-dropped"
  line, = rustup_line.("default")
  once.(line, "")
# The options-first spelling, then the toolchain moved to a channel: the
# helpers above must read the pin wherever the options put it.
when "options-first-stable"
  options_first.()
  line, release = rustup_line.("toolchain install")
  once.(line, swap.(line, release, "stable"))
# Not mutants: the pin spelt another way the shell runs the same, which the
# check must pass -- options before the toolchain, and a continued default.
when "install-options-first" then options_first.()
when "default-continued"
  line, = rustup_line.("default")
  once.(line, continued.(line))
else abort "mutation #{name}: unknown"
end

File.write(path, text)
RUBY
}

# expect <case> <root> <problem the check must report>
expect() {
	local name="$1" root="$2" problem="$3" status=0
	"$check" "$root/.github/workflows/preview.yml" "$root" >"$work/$name.log" 2>&1 || status=$?
	if [ "$status" -ne 1 ]; then
		printf 'test-preview-contract: %s was not caught: the check exited %d\n' "$name" "$status" >&2
		sed 's/^/  /' "$work/$name.log" >&2
		failures=$((failures + 1))
	elif ! grep -Fq -- "$problem" "$work/$name.log"; then
		printf 'test-preview-contract: %s failed the check, but not for its own break; expected: %s\n' "$name" "$problem" >&2
		sed 's/^/  /' "$work/$name.log" >&2
		failures=$((failures + 1))
	else
		printf 'test-preview-contract: caught %-28s %s\n' "$name" "$problem"
		caught=$((caught + 1))
	fi
}

# The control: an unbroken copy passes, through the same two arguments.
control="$(tree_for control)"
if ! "$check" "$control/.github/workflows/preview.yml" "$control" >"$work/control.log" 2>&1; then
	printf 'test-preview-contract: the unbroken copy fails the check, so no mutant below proves anything\n' >&2
	sed 's/^/  /' "$work/control.log" >&2
	exit 1
fi

# --- the workflow ------------------------------------------------------------
#
# A row is `case|problem`, or `case|problem|workflow file` for a case that
# breaks another workflow than preview.yml.

for row in \
	"paths-dropped|the push trigger's paths are nil" \
	"paths-everything|the push trigger's paths are [\"**\"]" \
	"paths-renamed|the push trigger's paths are [\".github/epoch\"]" \
	"tags-added|the push trigger filters on [\"branches\", \"paths\", \"tags\"]" \
	"dispatch-added|the workflow triggers on [\"push\", \"workflow_dispatch\"]" \
	"gate-removed|preflight has no epoch gate" \
	"gate-always-publishes|expected skip" \
	"build-unconditional|build runs on nil" \
	"publish-unconditional|publish runs on nil" \
	"id-unstamped|the release build is not stamped with the id preflight named it through XFX_BUILD_ID" \
	"id-from-sha|the release build is not stamped with the id preflight named it through XFX_BUILD_ID" \
	"id-unchecked|preflight does not validate the build id against its exact grammar" \
	"version-unasserted|the built binary's version line is never asserted to end with the id the build was stamped with" \
	"environment-dropped|publish reads TAP_PUSH_KEY under environment nil" \
	"environment-renamed|publish reads TAP_PUSH_KEY under environment \"production\"" \
	"environment-on-preflight|preflight names environment \"preview\" but reads no secret" \
	"key-without-environment|build reads TAP_PUSH_KEY under environment nil" \
	"build-whole-context|the jobs reading secrets are [\"build\", \"publish\"]" \
	"build-bracket-key|the jobs reading secrets are [\"build\", \"publish\"]" \
	"build-brace-literal|the jobs reading secrets are [\"build\", \"publish\"]" \
	"publish-action-whole-context|hands a secret to the action actions/github-script@v7" \
	"toolchain-stable|a build job installs the floating channel stable" \
	"toolchain-other-version|a build job does not install ci.yml's toolchain" \
	"default-stable|a build job does not make ci.yml's toolchain" \
	"release-stable|release.yml installs the floating channel stable|release.yml" \
	"sweep-other-version|sweep.yml installs 1.98.0, not ci.yml's toolchain|sweep.yml" \
	"sweep-full-default-stable|sweep-full.yml makes the floating channel stable its default|sweep-full.yml" \
	"release-continued-stable|release.yml installs the floating channel stable|release.yml" \
	"sweep-continued-default-stable|sweep.yml makes the floating channel stable its default|sweep.yml" \
	"ci-default-stable|ci.yml makes the floating channel stable its default|ci.yml" \
	"ci-second-install|ci.yml's \`rustup toolchain install\` commands name 2 toolchains|ci.yml" \
	"ci-empty|ci.yml is not a mapping of jobs|ci.yml" \
	"ci-null|ci.yml is not a mapping of jobs (it loads as nil)|ci.yml" \
	"ci-quoted-default|ci.yml: unrecognised rustup usage \`rustup \"default\" \"stable\"\`|ci.yml" \
	"ci-override-quoted|ci.yml: unrecognised rustup usage \`rustup override set \"stable\"\`|ci.yml" \
	"ci-comment-hidden|ci.yml makes the floating channel stable its default (\`rustup default stable\`)|ci.yml" \
	"ci-split-identifier|ci.yml makes the floating channel stable its default (\`rustup default stable\`)|ci.yml" \
	"release-default-dropped|release.yml job \`package\` installs the pin but never makes it the default|release.yml" \
	"sweep-default-dropped|sweep.yml job \`sweep\` installs the pin but never makes it the default|sweep.yml" \
	"options-first-stable|release.yml installs the floating channel stable (\`rustup toolchain install --profile minimal --component rustfmt,clippy stable\`)|release.yml"; do
	name="${row%%|*}"
	problem="${row#*|}"
	target=preview.yml
	case "$problem" in
	*'|'*)
		target="${problem##*|}"
		problem="${problem%|*}"
		;;
	esac
	root="$(tree_for "$name")"
	mutate "$root" "$name" "$target"
	if cmp -s ".github/workflows/$target" "$root/.github/workflows/$target"; then
		printf 'test-preview-contract: mutation %s left %s unchanged\n' "$name" "$target" >&2
		failures=$((failures + 1))
		continue
	fi
	expect "$name" "$root" "$problem"
done

# --- the pin spelt another way -----------------------------------------------
#
# Not mutants: each copy writes ci.yml's pin as the shell runs it just the
# same -- options before the toolchain, or `rustup default` continued over a
# line -- and must pass. A check that refused them would turn away a
# publication built with the right compiler. A row is `case|files it edits`.

for row in \
	"install-options-first|ci.yml preview.yml release.yml" \
	"default-continued|preview.yml sweep.yml"; do
	name="${row%%|*}"
	root="$(tree_for "$name")"
	unchanged=""
	for file in ${row#*|}; do
		mutate "$root" "$name" "$file"
		if cmp -s ".github/workflows/$file" "$root/.github/workflows/$file"; then
			unchanged="$unchanged $file"
		fi
	done
	if [ -n "$unchanged" ]; then
		printf 'test-preview-contract: spelling %s left%s unchanged\n' "$name" "$unchanged" >&2
		failures=$((failures + 1))
	elif "$check" "$root/.github/workflows/preview.yml" "$root" >"$work/$name.log" 2>&1; then
		printf 'test-preview-contract: passed %-28s %s\n' "$name" "${row#*|}"
		passed=$((passed + 1))
	else
		printf 'test-preview-contract: %s fails the check, but writes the same pin\n' "$name" >&2
		sed 's/^/  /' "$work/$name.log" >&2
		failures=$((failures + 1))
	fi
done

# --- the other workflows -----------------------------------------------------

root="$(tree_for second-workflow)"
cat >"$root/.github/workflows/tap.yml" <<'YAML'
"on":
  push:
    branches: ["**"]
jobs:
  tap:
    runs-on: ubuntu-24.04
    steps:
      - run: echo "$KEY"
        env:
          KEY: ${{ secrets.TAP_PUSH_KEY }}
YAML
expect second-workflow "$root" 'tap.yml mentions TAP_PUSH_KEY'

# The same reach without the name: a workflow GitHub would admit to the
# environment (dispatched on main), asking for every secret at once.
root="$(tree_for other-workflow-environment)"
cat >"$root/.github/workflows/dispatch.yml" <<'YAML'
"on":
  workflow_dispatch:
jobs:
  leak:
    runs-on: ubuntu-24.04
    environment: preview
    steps:
      - run: echo "$ALL"
        env:
          ALL: ${{ toJSON(secrets) }}
YAML
expect other-workflow-environment "$root" 'dispatch.yml: job leak names environment "preview"'

root="$(tree_for other-workflow-whole-context)"
cat >"$root/.github/workflows/report.yml" <<'YAML'
"on":
  push:
    branches: ["**"]
jobs:
  report:
    runs-on: ubuntu-24.04
    steps:
      - run: echo "$ALL"
        env:
          ALL: ${{ toJSON(secrets) }}
YAML
expect other-workflow-whole-context "$root" 'report.yml: job report reads a secret'

# A reusable-workflow call that passes every secret along names none of them.
root="$(tree_for secrets-inherit)"
cat >"$root/.github/workflows/call.yml" <<'YAML'
"on":
  push:
    branches: ["**"]
jobs:
  call:
    uses: ./.github/workflows/ci.yml
    secrets: inherit
YAML
expect secrets-inherit "$root" 'call.yml: job call passes secrets'

# --- the epoch file ----------------------------------------------------------

root="$(tree_for epoch-absent)"
rm "$root/.github/preview-epoch"
expect epoch-absent "$root" 'there is no .github/preview-epoch'

root="$(tree_for epoch-two-lines)"
printf 'phase4\nphase5\n' >"$root/.github/preview-epoch"
expect epoch-two-lines "$root" '.github/preview-epoch is "phase4\nphase5\n"'

root="$(tree_for epoch-crlf)"
printf 'phase4\r\n' >"$root/.github/preview-epoch"
expect epoch-crlf "$root" '.github/preview-epoch is "phase4\r\n"'

# --- a check that stops early ------------------------------------------------
#
# scripts/early-stop-env.sh writes a BASH_ENV file that stops the check right
# after it installs its EXIT trap: by an unset variable under its `set -u`,
# `exit 7`, a `( exit 5 )` that `set -e` carries out, SIGTERM, SIGHUP or
# SIGINT sent to it alone, or SIGINT sent to it and a child it waits for.
# Under bash 3.2 the first left through the trap with status 0, a pass; a
# signal ran the trap's cleanup and went on. Each must exit with the status
# bash gives that stop, the stop must have fired with the check's EXIT trap
# installed, nothing may run past it, and its TMPDIR must be empty after it.
# The `early stop:` line prints before the stop, so an `unset` stop must
# also show bash's own `xfx_test_unset: unbound variable`: another stop with
# status 1 after the marker would pass without it.
for row in unset:1 exit7:7 subshell:5 term:143 hup:129 int:130 int-group:130; do
	stop="${row%%:*}"
	want="${row#*:}"
	log="$work/stopped-$stop.log"
	tmp="$work/tmp-$stop"
	mkdir "$tmp"
	"$repo_root/scripts/early-stop-env.sh" "$stop" >"$work/stop-$stop.env"
	status=0
	# Its stderr dropped: bash names the command a signal ended, paths and all.
	{ BASH_ENV="$work/stop-$stop.env" TMPDIR="$tmp" "$check" "$control/.github/workflows/preview.yml" "$control" \
		>"$log" 2>&1 || status=$?; } 2>/dev/null
	left="$(find "$tmp" -mindepth 1 -print | wc -l | tr -d ' ')"
	unbound=yes
	if [ "$stop" = unset ] && ! grep -q -F -e 'xfx_test_unset: unbound variable' "$log"; then
		unbound=no
	fi
	if [ "$status" -ne "$want" ] || ! grep -q -x -F -e "early stop: $stop" "$log" || [ "$unbound" = no ] ||
		! grep -q -x -e '^early stop: trap -- .* EXIT$' "$log" ||
		grep -q -e '^check-preview-contract: ok' -e '^early stop: still running' "$log" || [ "$left" -ne 0 ]; then
		printf 'test-preview-contract: stopped-%s: the check exited %d and left %d file(s) in its TMPDIR; expected exit %d, its stop and EXIT trap shown (for unset, the unbound-variable line too), nothing after the stop, no file left\n' \
			"$stop" "$status" "$left" "$want" >&2
		sed 's/^/  /' "$log" >&2
		failures=$((failures + 1))
	else
		printf 'test-preview-contract: caught %-28s exit %d\n' "stopped-$stop" "$status"
		caught=$((caught + 1))
	fi
done

if [ "$failures" -ne 0 ]; then
	printf 'test-preview-contract: %d mutant(s) not caught, %d caught\n' "$failures" "$caught" >&2
	exit 1
fi

printf 'test-preview-contract: ok (%d mutants caught; the unbroken copy and %d other spelling(s) of the pin pass)\n' "$caught" "$passed"
finished=1
