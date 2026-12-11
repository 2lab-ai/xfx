#!/usr/bin/env bash
#
# Enforces the preview publication contract.
#
#   scripts/check-preview-contract.sh [path-to-preview-workflow [path-to-tree]]
#
# A preview build is only worth publishing if a user can install it with the
# exact command the README prints, and if what they then run can prove which
# commit it came from. That promise is spread across a workflow, a release, and
# a Homebrew formula in another repository, and none of those three can be
# checked by running the product: the failure modes are a tag nobody can parse,
# an asset named something the formula does not fetch, a release marked latest,
# a tap that was never pushed, and a formula rendered from a template that has
# since grown a placeholder. Every one of those ships green.
#
# So the contract is checked as *structure*: the workflow is parsed as YAML and
# interrogated -- triggers and the epoch file they filter on, the job graph and
# the epoch gate in front of it, the exact four native rows, the order of the
# gates against the build, the environment the binary is stamped with, the five
# assets, the release flags, the tap push and its freshness guard, and the
# version of the linter the workflow gates itself with -- rather than grepped as
# text. A `grep` cannot see that `publish` depends on `build`, that
# the smoke test runs after the binary was built and not before, or that a step
# is `continue-on-error`.
#
# The comparator that keeps the tap from being rolled back is not asserted at
# all: it is extracted from the workflow and executed here over real versions,
# because "the function is mentioned" and "the function orders versions
# correctly" are different claims and only the second one protects anyone. The
# epoch gate is treated the same way, executed over real commits.
#
# The optional arguments exist so a mutant can be checked in a scratch
# directory: the first names the workflow, the second the tree the epoch file
# and the README are read from (this repository when it is left out).
# `scripts/test-preview-contract.sh` uses both, and is how the assertions below
# are proved to be load bearing rather than decorative.
#
# Requires ruby (Psych is in its standard library, so YAML needs no gem) and,
# when it happens to be installed, actionlint.

set -euo pipefail

# BSD grep -- macOS's -- puts `GREP_OPTIONS` in front of every argument list:
# a `-v` there makes "the README carries the install command" true of any
# README with another line. (GNU grep 3.8 ignores it.) This script's options
# are its own; scripts/test-gate-env.sh holds it to that.
unset GREP_OPTIONS

# Git takes where a repository is, which index it lists, where it writes
# objects and which config and attributes apply from its environment:
# `GIT_DIR`, `GIT_INDEX_FILE`, `GIT_OBJECT_DIRECTORY`, `GIT_COMMON_DIR`,
# `GIT_CONFIG_*`, `GIT_ATTR_SOURCE` and more. One inherited from a caller --
# an exported shell, a hook -- sent the scratch commits the epoch
# gate runs over into another repository: `GIT_DIR`, `GIT_OBJECT_DIRECTORY`
# and `GIT_COMMON_DIR` each did, whatever `scratch_git` pins.
# This checks the checkout it is in, as CI does: that checkout's own
# `.git`, index and working tree. So every `GIT_*` goes before any git runs,
# read from the shell's own list of its variables, `${!GIT_@}`: no command to
# be missing (`compgen`, a readline builtin, is not in every bash). A name that
# is no identifier cannot be unset, and git reads none such.
# scripts/test-gate-env.sh holds it to that.
for name in "${!GIT_@}"; do
	case "$name" in
	*[!A-Za-z0-9_]*) ;;
	*) unset "$name" ;;
	esac
done

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

workflow="${1:-.github/workflows/preview.yml}"
tree="${2:-.}"
readme="$tree/README.md"

failures=0

fail() {
	printf 'check-preview-contract: %s\n' "$1" >&2
	failures=$((failures + 1))
}

# --- the contract constants --------------------------------------------------
#
# These are the same values the tap's own contract test holds, written once
# here so a drift between the two repositories is a failure on both sides
# rather than a preview that publishes assets no formula fetches.

# preview-YYYY-MM-DD-HHMMSS-<run_id>-<attempt>-<sha12>
export CONTRACT_TAG_GRAMMAR='^preview-([0-9]{4})-([0-9]{2})-([0-9]{2})-([0-9]{6})-([1-9][0-9]*)-([1-9][0-9]*)-([0-9a-f]{12})$'
# YYYY.MM.DD.HHMMSS.<run_id>.<attempt>
export CONTRACT_VERSION_GRAMMAR='^[0-9]{4}\.[0-9]{2}\.[0-9]{2}\.[0-9]{6}\.[1-9][0-9]*\.[1-9][0-9]*$'

export CONTRACT_ASSETS='xfx-macos-aarch64
xfx-macos-x86_64
xfx-linux-aarch64
xfx-linux-x86_64'

# The release carries exactly these five names and nothing else.
export CONTRACT_MANIFEST='SHA256SUMS
xfx-linux-aarch64
xfx-linux-x86_64
xfx-macos-aarch64
xfx-macos-x86_64'

# runner|rust target|published asset. Four native machines: every published
# binary was built and smoke-tested on the hardware it claims.
export CONTRACT_MATRIX='macos-15|aarch64-apple-darwin|xfx-macos-aarch64
macos-15-intel|x86_64-apple-darwin|xfx-macos-x86_64
ubuntu-24.04-arm|aarch64-unknown-linux-gnu|xfx-linux-aarch64
ubuntu-24.04|x86_64-unknown-linux-gnu|xfx-linux-x86_64'

# The whole gate, on the exact commit, before anything is packaged.
export CONTRACT_GATES='cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
./scripts/check-no-stubs.sh
./scripts/check-no-secrets.sh
./scripts/check-xfx-identity.sh'

# The oldest actionlint this workflow may pin. A linter is only worth running
# if it fails what GitHub would fail; one that predates the runner images the
# matrix above names does the opposite -- it rejects a machine GitHub has
# already built on. v1.7.7 (released 2025-01-19) has no `macos-15-intel` in its
# label table and failed run 32538186453 on all three workflows for it; the
# label first appears in v1.7.8 (2025-10-11). The floor is the current release
# rather than that first one, because a stale label table is exactly the
# failure mode, and pinning the newest known-good is what keeps it fresh.
export CONTRACT_ACTIONLINT_MINIMUM='1.7.12'

export CONTRACT_PLACEHOLDERS='@VERSION@
@TAG@
@SOURCE_SHA@
@SOURCE_SHA12@
@SHA_MACOS_AARCH64@
@SHA_MACOS_X86_64@
@SHA_LINUX_AARCH64@
@SHA_LINUX_X86_64@'

# The `--json` fields each `gh` subcommand accepts, pinned from
# `gh release <verb> --json` on gh 2.96.0. The two lists differ, and the
# difference is load bearing: `isLatest` belongs to `release list` only, and
# asking `release view` for it makes gh exit 1 on an unknown JSON field -- a
# publication failing for a reason that has nothing to do with the release.
# The pin is re-checked against the installed gh below so it cannot rot.
export CONTRACT_GH_RELEASE_VIEW_FIELDS='apiUrl assets author body createdAt databaseId id isDraft isImmutable isPrerelease name publishedAt tagName tarballUrl targetCommitish uploadUrl url zipballUrl'
export CONTRACT_GH_RELEASE_LIST_FIELDS='createdAt isDraft isImmutable isLatest isPrerelease name publishedAt tagName'

export CONTRACT_FORMULA_CLASS='XfxPreview'
export CONTRACT_FORMULA_TEMPLATE='Formula/xfx-preview.rb.tmpl'
export CONTRACT_FORMULA_RENDERED='Formula/xfx-preview.rb'
export CONTRACT_TAP_REMOTE='git@github.com:2lab-ai/homebrew-tap.git'
export CONTRACT_TAP_SECRET='TAP_PUSH_KEY'
# The GitHub environment that holds it. Its deployment branch policy is `main`
# only, which is set in the repository's settings and so cannot be read from
# here; what can be held here is that the key is asked for under that name, by
# the one job that needs it, and by no other workflow.
export CONTRACT_TAP_ENVIRONMENT='preview'
export CONTRACT_KEEP='15'
export CONTRACT_QUALIFIED_INSTALL='brew install 2lab-ai/tap/xfx-preview'
export CONTRACT_UNQUALIFIED_INSTALL='brew install xfx-preview'
export CONTRACT_CHANNEL='preview'
# The one file whose change publishes a preview: a merge that bumps it closes an
# epic, and every other push to main publishes nothing -- the path filter keeps
# the workflow from starting, and the epoch gate in preflight turns away a run
# the filter let through by exception.
export CONTRACT_EPOCH='.github/preview-epoch'
export CONTRACT_CHANNEL_VARIABLE='XFX_BUILD_CHANNEL'
export CONTRACT_ID_VARIABLE='XFX_BUILD_ID'
# YYYY-MM-DD-HHMM-<sha12>: what a preview's version line names it, the tag's
# minute and the commit (`xfx 0.2.0 (preview 2026-11-10-0019-ec40c7ad2e50)`).
export CONTRACT_ID_GRAMMAR='^[0-9]{4}-[0-9]{2}-[0-9]{2}-[0-9]{4}-[0-9a-f]{12}$'

# --- presence ----------------------------------------------------------------

if [ ! -f "$workflow" ]; then
	fail "there is no preview workflow at $workflow, so nothing publishes the preview channel"
	printf 'check-preview-contract: %d problem(s) found\n' "$failures" >&2
	exit 1
fi

if [ ! -d "$tree" ]; then
	fail "there is no tree at $tree to read the epoch file and the README from"
	printf 'check-preview-contract: %d problem(s) found\n' "$failures" >&2
	exit 1
fi

if ! command -v ruby >/dev/null 2>&1; then
	fail 'ruby is required to parse the workflow; a text-only check cannot see the job graph'
	exit 1
fi

# --- the workflow contract ---------------------------------------------------

if ! ruby - "$workflow" "$tree/$CONTRACT_EPOCH" "$tree/.github/workflows" <<'RUBY'; then
require "yaml"

workflow_path = ARGV.fetch(0)
epoch_file = ARGV.fetch(1)
workflows_dir = ARGV.fetch(2)
document = YAML.safe_load(File.read(workflow_path), aliases: true)
raw = File.read(workflow_path)

problems = []
check = lambda do |condition, message|
  problems << message unless condition
end

def list(name, separator = "\n")
  ENV.fetch(name).split(separator).reject(&:empty?)
end

def steps_of(job)
  ((job || {})["steps"] || [])
end

# A run script with its comments removed.
#
# Every assertion below is about what a step *does*. Read against the raw text,
# "the release says --latest=false" is satisfied by a comment explaining why it
# says it, and "the step never scrapes a host key" is failed by a comment
# explaining why it does not -- both of which were observed while writing this,
# in both directions, on the same file.
def commands(run)
  run.to_s.lines.reject { |line| line.lstrip.start_with?("#") }.join
end

def runs_of(job)
  steps_of(job).map { |step| commands(step["run"]) }
end

def run_text(job)
  runs_of(job).join("\n")
end

# The index of the first step that runs `needle`, or nil. Order is a contract
# here: a gate after the build it was supposed to guard is decoration.
def step_index(job, needle)
  runs_of(job).index { |run| run.include?(needle) }
end

def needs_of(job)
  value = (job || {})["needs"]
  value.nil? ? [] : Array(value)
end

# Dot-separated version fields compared as numbers, never as text. The pair this
# exists for is exactly the pair a lexical compare gets backwards: "1.7.7" sorts
# after "1.7.12" as a string, and answering that question wrongly is what a
# floor on the linter is supposed to prevent.
def version_at_least(actual, minimum)
  left = actual.split(".").map(&:to_i)
  right = minimum.split(".").map(&:to_i)
  [left.length, right.length].max.times do |i|
    a = left[i] || 0
    b = right[i] || 0
    return true if a > b
    return false if a < b
  end
  true
end

def uses_step(job, action)
  steps_of(job).find { |step| step["uses"].to_s.start_with?(action) }
end

# The expressions in one string, delimited the way GitHub delimits them: from
# `${{` to the first `}}` that is not inside a single-quoted literal (where
# `''` is a quote). A regular expression that stops at the first `}}` is fooled
# by `${{ contains('}}', 'x') || toJSON(secrets) }}` and never reaches the read
# after the literal. Each expression comes back with its literals emptied, so a
# word inside a string is not taken for a context it merely spells, and one
# left open runs to the end of the string rather than being dropped.
def expressions_in(text)
  found = []
  at = 0
  while (start = text.index("${{", at))
    i = start + 3
    body = +""
    while i < text.length
      if text[i] == "'"
        i += 1
        while i < text.length
          if text[i] != "'"
            i += 1
          elsif text[i + 1] == "'"
            i += 2
          else
            i += 1
            break
          end
        end
        body << "''"
      elsif text[i, 2] == "}}"
        i += 2
        break
      else
        body << text[i]
        i += 1
      end
    end
    found << body.strip
    at = i
  end
  found
end

# Every expression anywhere under a node, keys included. An `if:` is an
# expression whether or not it is wrapped in `${{ }}`.
def expressions_under(node, key = nil)
  case node
  when Hash then node.flat_map { |k, value| expressions_under(k) + expressions_under(value, k) }
  when Array then node.flat_map { |value| expressions_under(value) }
  when String
    found = expressions_in(node)
    key == "if" && found.empty? ? expressions_in("${{ #{node} }}") : found
  else []
  end
end

# The expressions under a node that ask for a secret in any form:
# `secrets.NAME`, `secrets[...]`, or the whole context handed to a function.
# Only expressions count; a step that merely runs a script with "secrets" in its
# name does not.
def secret_expressions(node)
  expressions_under(node).select { |expression| expression.match?(/(?<![-\w.])secrets\b/) }
end

def reads_secrets?(node)
  !secret_expressions(node).empty?
end

# ---------------------------------------------------------------- triggers ---

# GitHub's `on:` is YAML 1.1's boolean `true` unless it was quoted.
triggers = document["on"] || document[true] || {}
epoch_path = ENV.fetch("CONTRACT_EPOCH")
check.(triggers.dig("push", "branches") == ["main"],
       "the workflow does not publish on a push to main; it triggers on #{triggers.inspect}")
check.(triggers.keys == ["push"],
       "the workflow triggers on #{triggers.keys.inspect}; a workflow holding a deploy key may only run from a push to main, because every other trigger runs the version of it that lives on the ref being dispatched or proposed")

# A preview is cut per epic, never mid-epic, and the path filter is what keeps
# the workflow from starting on anything else: units of an epic merge to main
# one by one, so a filter that was dropped or widened runs it on every unit,
# and only the epoch gate below would stand between that and the tap. The key
# set is pinned as well, because a `tags:` entry under `push` is not
# path-filtered at all -- GitHub does not evaluate path filters for tag pushes
# -- and would widen the trigger without touching `paths`.
push_trigger = triggers["push"].is_a?(Hash) ? triggers["push"] : {}
check.(push_trigger["paths"] == [epoch_path],
       "the push trigger's paths are #{push_trigger["paths"].inspect}, expected exactly [#{epoch_path.inspect}]; a preview is published per epic by bumping that file, and any other filter publishes mid-epic")
check.(push_trigger.keys.sort == %w[branches paths],
       "the push trigger filters on #{push_trigger.keys.sort.inspect}, expected exactly branches and paths; any other filter widens what publishes")

# The file the filter names has to be there and say which epic the preview
# closes: one line, one word. An empty or multi-line file is a bump nobody can
# read back to an epic.
if File.file?(epoch_file)
  epoch = File.read(epoch_file)
  check.(epoch.match?(/\A[a-z0-9][a-z0-9._-]*\n?\z/),
         "#{epoch_path} is #{epoch.inspect}; it must be one line naming the epic the preview closes, such as \"phase4\"")
else
  problems << "there is no #{epoch_path}, so the preview trigger names a file that does not exist"
end

check.(document.dig("concurrency", "group") == "preview-publish",
       "the concurrency group is not `preview-publish`, so two publications can interleave")
check.(document.dig("concurrency", "cancel-in-progress") == false,
       "in-progress publications are cancellable; a cancelled run can leave a tag, some assets, and no tap")

check.(document.dig("permissions", "contents") == "read",
       "the workflow does not start read-only")

# --------------------------------------------------------------- job graph ---

jobs = document["jobs"] || {}
check.(jobs.keys.sort == %w[build preflight publish],
       "the jobs are #{jobs.keys.sort.inspect}, expected preflight, build and publish")

preflight = jobs["preflight"]
build = jobs["build"]
publish = jobs["publish"]

check.(needs_of(preflight).empty?, "preflight depends on something; it is supposed to be the root")
check.(needs_of(build) == %w[preflight],
       "build does not depend on preflight, so it would build without an identity")
check.(needs_of(publish).sort == %w[build preflight],
       "publish depends on #{needs_of(publish).inspect}, expected both preflight and build")
check.(publish&.dig("permissions", "contents") == "write",
       "publish cannot write contents, or was granted more than that")

# --------------------------------------------------------------- the key ---

# The tap key is a secret of one environment, and its branch policy -- `main`
# only -- is what keeps a workflow pushed on any other branch from reading it.
# That policy protects only a job that names the environment: a job that reads
# the key without naming it gets a repository secret, if one exists, and a job
# that names it without needing the key is one more job that could. So the jobs
# that ask for any secret, the jobs that name an environment, and `publish` are
# held to being the same one job.
tap_environment = ENV.fetch("CONTRACT_TAP_ENVIRONMENT")
tap_secret = ENV.fetch("CONTRACT_TAP_SECRET")
readers = jobs.select { |_, job| reads_secrets?(job) }.keys.sort
check.(readers == %w[publish],
       "the jobs reading secrets are #{readers.inspect}; only publish may be handed #{tap_secret}, because only publish pushes the tap")
jobs.each do |name, job|
  environment = (job || {})["environment"]
  if reads_secrets?(job)
    check.(environment == tap_environment,
           "#{name} reads #{tap_secret} under environment #{environment.inspect}, expected exactly #{tap_environment.inspect}; " \
           "outside that environment the key is not behind its main-only branch policy")
  else
    check.(environment.nil?,
           "#{name} names environment #{environment.inspect} but reads no secret; only the job handed #{tap_secret} enters #{tap_environment.inspect}")
  end
end
jobs.each do |name, job|
  check.(!(job.is_a?(Hash) && job.key?("secrets")),
         "#{name} passes secrets (#{job.is_a?(Hash) ? job["secrets"].inspect : nil}) to a reusable workflow; a called workflow is code this check does not read")
end
check.(!reads_secrets?(document.reject { |key, _| key == "jobs" }),
       "the workflow reads a secret outside its jobs, which hands it to every job whatever environment they name")

# Inside `publish` the key goes to a shell in this file and nowhere else: the
# only secret expression the job may hold is `secrets.TAP_PUSH_KEY` itself, and
# only in the `env` of a `run` step. A `uses:` step given a secret -- the key,
# or `toJSON(secrets)` in a `with:` -- hands it to code this repository does not
# review, and an expression anywhere else in the job is a read nothing below
# checks the handling of.
if publish.is_a?(Hash)
  check.(!reads_secrets?(publish.reject { |key, _| key == "steps" }),
         "publish reads a secret outside its steps; the key may only reach the env of a run step")
  steps_of(publish).each do |step|
    label = step["name"] || step["uses"] || step["run"].to_s.lines.first.to_s.strip
    if step["uses"]
      check.(!reads_secrets?(step),
             "the step `#{label}` hands a secret to the action #{step["uses"]}; an action is code this repository does not review")
      next
    end
    check.(!reads_secrets?(step.reject { |key, _| key == "env" }),
           "the step `#{label}` reads a secret outside its env, where its handling is not checked")
    env = step["env"].is_a?(Hash) ? step["env"] : {}
    env.each do |variable, value|
      secret_expressions(value).each do |expression|
        check.(expression == "secrets.#{tap_secret}",
               "the step `#{label}` sets #{variable} from `${{ #{expression} }}`; the only secret expression publish may hold is `secrets.#{tap_secret}`")
      end
    end
  end
end

# Every other workflow is held to reading no secret at all. The key is out of
# reach of a job that does not name its environment, but the environment's
# branch policy constrains the ref, not the event: a workflow dispatched on
# `main` names it just as well. So no other workflow may name an environment,
# read a secret in any form, or pass secrets to a reusable workflow -- checked
# structurally, job by job, since a workflow that reaches for every secret at
# once need not spell the key's name. Naming it is refused as well.
own = [File.expand_path(workflow_path), File.expand_path(File.join(workflows_dir, "preview.yml"))]
Dir.glob(File.join(workflows_dir, "*.{yml,yaml}")).sort.each do |other|
  next if own.include?(File.expand_path(other))

  label = File.basename(other)
  text = File.read(other)
  check.(!text.include?(tap_secret),
         "#{label} mentions #{tap_secret}; the tap key belongs to the preview workflow's publish job alone")
  begin
    other_document = YAML.safe_load(text, aliases: true)
  rescue Psych::Exception => e
    problems << "#{label} is not YAML this check can read (#{e.message.lines.first.to_s.strip}), so what it asks for is unknown"
    next
  end
  other_document = {} unless other_document.is_a?(Hash)
  other_jobs = other_document["jobs"].is_a?(Hash) ? other_document["jobs"] : {}
  other_jobs.each do |name, job|
    job = {} unless job.is_a?(Hash)
    check.(!job.key?("environment"),
           "#{label}: job #{name} names environment #{job["environment"].inspect}; only the preview workflow's publish job may enter an environment")
    check.(!job.key?("secrets"),
           "#{label}: job #{name} passes secrets (#{job["secrets"].inspect}) to a reusable workflow; only the preview workflow's publish job may be handed a secret")
    check.(!reads_secrets?(job),
           "#{label}: job #{name} reads a secret (#{secret_expressions(job).map { |expression| "${{ #{expression} }}" }.uniq.join(", ")}); only the preview workflow's publish job may be handed a secret")
  end
  check.(!reads_secrets?(other_document.reject { |key, _| key == "jobs" }),
         "#{label} reads a secret outside its jobs; only the preview workflow's publish job may be handed a secret")
end

# The epoch gate's answer is only an answer if the jobs that build and publish
# ask for it. Without the condition a push the gate turned away is built anyway,
# and `publish` -- the one job handed the tap key -- runs on it. The condition is
# pinned as one exact string: anything looser, `always()` included, is a way
# round the gate.
gate_condition = "needs.preflight.outputs.publish == 'true'"
{ "build" => build, "publish" => publish }.each do |name, job|
  check.(job&.dig("if") == gate_condition,
         "#{name} runs on #{job&.dig("if").inspect}, expected exactly #{gate_condition.inspect}; " \
         "without it, a push the epoch gate turned away is #{name == "publish" ? "published to the tap" : "built"} anyway")
end

# --------------------------------------------------------------- preflight ---

if preflight
  outputs = preflight["outputs"] || {}
  %w[tag version commit sha12 build_id].each do |name|
    value = outputs[name].to_s
    check.(value.include?("steps.") && value.include?("outputs.#{name}"),
           "preflight does not output #{name} from a step")
  end

  # The epoch gate: GitHub runs this workflow on a push of more than 1,000
  # commits, or one whose diff timed out, whatever the path filter says, and
  # this step is what keeps such a run from publishing. What it decides is
  # proved further down, by running it over real commits; here it is held to
  # being there, unconditional, unable to swallow its own failure, and fed the
  # push's previous commit through the environment -- an expression inside the
  # script would make the script executed below differ from the one that runs.
  gate = steps_of(preflight).find { |step| step["id"] == "epoch" }
  if gate.nil?
    problems << "preflight has no epoch gate (a step with id `epoch`), so a run GitHub starts despite the path filter -- a push of over 1,000 commits, or one whose diff timed out -- publishes whatever that push changed"
  else
    check.(gate["if"].nil?,
           "the epoch gate runs only #{gate["if"].inspect}, so it can be skipped and its answer read as empty")
    check.(gate["continue-on-error"] != true,
           "the epoch gate is continue-on-error, so a gate that failed reads as one that never ran")
    check.(gate.dig("env", "BEFORE") == "${{ github.event.before }}",
           "the epoch gate is not handed the push's previous commit as BEFORE=${{ github.event.before }}")
    check.(!gate["run"].to_s.include?("${{"),
           "the epoch gate's script interpolates an expression; its inputs must come from the environment so the script executed here is the one that runs")
    check.(steps_of(preflight).index(gate) < (steps_of(preflight).index { |step| step["id"] == "identity" } || 0),
           "the epoch gate runs after the build is named, so a push it turns away has already been treated as a publication")
  end
  check.(outputs["publish"] == "${{ steps.epoch.outputs.publish }}",
         "preflight does not output the epoch gate's answer as `publish`, so nothing downstream can be skipped by it")

  checkout = uses_step(preflight, "actions/checkout")
  check.(checkout&.dig("with", "ref") == "${{ github.sha }}",
         "preflight does not check out the exact commit the run is for")

  text = run_text(preflight)
  check.(text.include?("git rev-parse HEAD"),
         "preflight never confirms what was actually checked out")
  check.(text.include?(ENV.fetch("CONTRACT_TAG_GRAMMAR")),
         "preflight does not validate the tag against the exact preview grammar the tap parses")
  check.(text.include?(ENV.fetch("CONTRACT_VERSION_GRAMMAR")),
         "preflight does not validate the Homebrew version against its exact grammar")
  check.(text.include?(ENV.fetch("CONTRACT_ID_GRAMMAR")),
         "preflight does not validate the build id against its exact grammar")
  check.(text.include?("GITHUB_RUN_ID"),
         "the tag does not carry the numeric run id, so two runs in the same second collide")
  check.(text.include?("GITHUB_RUN_ATTEMPT"),
         "the tag does not carry the run attempt, so a re-run collides with the run it repeats")
  check.(text.include?("date -u +%Y-%m-%d-%H%M%S"),
         "the tag's timestamp is not UTC to the second")
  check.(text.include?("actionlint"),
         "no run lints the workflows; a syntactically valid file can still name a step nothing runs")

  # The linter's *version* is part of the contract, not an implementation
  # detail of the step. Every version it knows about is a table compiled into
  # it, so an old one is not a weaker gate but a wrong one: it fails a runner
  # label GitHub already accepts, which is a publication blocked by the tool
  # that was supposed to protect it. The pin is read out of the install line
  # rather than assumed, and an unpinned install is its own failure -- a linter
  # that can change under the workflow it guards is the reason the step pins at
  # all.
  minimum = ENV.fetch("CONTRACT_ACTIONLINT_MINIMUM")
  pins = text.scan(/actionlint@v?([0-9]+(?:\.[0-9]+)*)/).flatten.uniq
  if pins.empty?
    problems << "the workflow lint does not install actionlint at a pinned version; the gate that guards a publishing workflow must not be able to change under it"
  else
    pins.each do |pin|
      check.(version_at_least(pin, minimum),
             "the workflow lint pins actionlint v#{pin}, older than the required v#{minimum}; " \
             "a linter that predates this matrix's runner images rejects labels GitHub already runs, so the publication fails on a machine that works")
    end
  end

  check.(text.include?("./scripts/check-preview-contract.sh"),
         "the publication does not re-run its own contract check")
end

# --------------------------------------------------------------- toolchain ---
#
# Every workflow builds with the compiler the CI gate passed on: ci.yml's pin,
# read out of ci.yml rather than written here a second time, so a pin moved in
# one workflow and not another fails here instead of on a runner. A channel
# name is the failure this exists for: `stable` moved to 1.100.0 on 2026-11-12,
# and ci.yml's Lints -- the clippy a preview and a release build run too --
# went red on code no commit had changed (PR #101). ci.yml is read from the
# same tree as every other workflow, so a mutant's scratch copy is checked
# against its own ci.yml.
#
# What this holds, and what it does not. It catches honest drift: a workflow
# edited back to a channel, to another release, or to a rustup command written
# another way. It is not an evasion boundary -- whoever can edit a workflow can
# edit this check -- and it is no shell parser. Out of its reach, by name: a
# command assembled from variables or run through `eval`, a toolchain action
# under `uses:`, `cargo +<toolchain>`, `RUSTUP_TOOLCHAIN`, and
# `rust-toolchain.toml`. Within its reach it fails closed: every command that
# mentions rustup is one of a few shapes written in bare words, or it is
# refused -- not read past.

# `stable`, `beta` and `nightly`, alone or with a host (`stable-x86_64-...`);
# a dated toolchain (`nightly-2026-11-01`) names one compiler, not a channel.
FLOATING_TOOLCHAIN = /\A(?:stable|beta|nightly)(?:-[^0-9]\S*)?\z/

# The options of `rustup toolchain install` this check accepts, each followed
# by its value.
RUSTUP_VALUE_OPTIONS = %w[--profile -c --component -t --target].freeze

# A word written bare: no quote, `$`, backtick, backslash, redirection or
# other shell syntax, so it means to the shell what it says here.
BARE_WORD = %r{\A[A-Za-z0-9._,:/+=@-]+\z}

# A step's run script with its lines joined as the shell joins them, for the
# toolchain checks only. A line whose first non-blank character is `#` is a
# comment and goes whole; a backslash at its end continues nothing. Any other
# line that ends in a backslash (and an optional CR) runs on into the next,
# both removed, as the shell removes them: `rus\` over `tup` is `rustup`. A
# `#` later in a line is kept -- it may sit inside quotes -- so a comment that
# mentions rustup beside a command is a command that mentions rustup.
def toolchain_commands(run)
  joined = []
  pending = nil
  run.to_s.each_line do |line|
    next if pending.nil? && line.lstrip.start_with?("#")

    line = "#{pending}#{line}"
    if line.match?(/\\\r?\n\z/)
      pending = line.sub(/\\\r?\n\z/, "")
    else
      joined << line
      pending = nil
    end
  end
  joined << pending unless pending.nil?
  joined.join
end

# Every job's run scripts in a parsed workflow, as `toolchain_commands` reads
# them. A document or a job that is not a mapping has none.
def toolchain_text(document)
  jobs = document.is_a?(Hash) && document["jobs"].is_a?(Hash) ? document["jobs"].values : []
  jobs.flat_map { |job| steps_of(job.is_a?(Hash) ? job : {}) }
      .map { |step| step.is_a?(Hash) ? toolchain_commands(step["run"]) : "" }
      .join("\n")
end

# Every command in a script that mentions `rustup` anywhere, as
# [the command, its shape, the toolchain it names]. Commands are cut at `;`,
# `&&`, `||`, `|`, `&` and line ends. The shapes, each in bare words:
#   :install    rustup toolchain install <toolchain>, with any of the options
#               above before or after it
#   :default    rustup default <toolchain>
#   :component  rustup component add <component>..., with no option
# Anything else -- quoted, `override`, `run`, `update`, `rustup-init`, a path
# to rustup, a comment on the same line -- has the shape nil: unrecognised.
# `rustup show`, `rustup --version` and `rustup target add` are not shapes
# because no workflow runs them; one that starts to adds its shape here.
def rustup_commands(text)
  text.split(/&&|\|\||[;|&\n]/).map(&:strip).select { |command| command.include?("rustup") }.map do |command|
    [command, *rustup_shape(command)]
  end
end

def rustup_shape(command)
  words = command.split
  return nil unless words.first == "rustup" && words.all? { |word| word.match?(BARE_WORD) }

  verb, *rest = words.drop(1)
  if verb == "default" && rest.length == 1
    [:default, rest.first]
  elsif verb == "toolchain" && rest.first == "install"
    toolchains = []
    words = rest.drop(1)
    until words.empty?
      word = words.shift
      if RUSTUP_VALUE_OPTIONS.include?(word)
        return nil if words.empty? || words.first.start_with?("-")

        words.shift
      elsif word.start_with?("-")
        return nil
      else
        toolchains << word
      end
    end
    toolchains.length == 1 ? [:install, toolchains.first] : nil
  elsif verb == "component" && rest.first == "add" && rest.length > 1 && rest.drop(1).none? { |word| word.start_with?("-") }
    [:component, nil]
  end
end

# ci.yml's pin. Every way of not finding one is a problem recorded here: a
# missing file, YAML that does not parse, a document that is not a mapping, no
# `rustup toolchain install` command, install commands that name no single
# toolchain between them, or one that is not an exact N.N.N release. So
# `ci_pin` is nil only beside a problem.
ci_pin = nil
ci_path = File.join(workflows_dir, "ci.yml")
ci_script = nil
if File.file?(ci_path)
  begin
    ci_document = YAML.safe_load(File.read(ci_path), aliases: true)
    if ci_document.is_a?(Hash)
      ci_script = toolchain_text(ci_document)
    else
      problems << "ci.yml is not a mapping of jobs (it loads as #{ci_document.inspect}), so the toolchain it pins is unknown"
    end
  rescue Psych::Exception => e
    problems << "ci.yml is not YAML this check can read (#{e.message.lines.first.to_s.strip}), so the toolchain it pins is unknown"
  end
else
  problems << "there is no ci.yml beside the preview workflow, so the toolchain every workflow is built with has no pin to match"
end
unless ci_script.nil?
  installs = rustup_commands(ci_script).select { |_, shape, _| shape == :install }
  pins = installs.map { |_, _, toolchain| toolchain }.uniq
  if installs.empty?
    problems << "ci.yml runs no `rustup toolchain install` command, so there is no pin the other workflows can be held to"
  elsif pins.length != 1
    problems << "ci.yml's `rustup toolchain install` commands name #{pins.length} toolchains #{pins.inspect} " \
                "(#{installs.map(&:first).inspect}), expected exactly one; without a single pin there is no toolchain the other workflows can be held to"
  elsif !pins.first.match?(/\A[0-9]+\.[0-9]+\.[0-9]+\z/)
    problems << "ci.yml installs the toolchain #{pins.first.inspect}, not an exact N.N.N release; " \
                "a channel or a partial version moves under the gate, so it pins nothing the other workflows can match"
  else
    ci_pin = pins.first
  end
end

# Every workflow, ci.yml included, in any job: each command that mentions
# rustup has a shape, an install or a default names ci.yml's toolchain, not a
# channel, and a job that installs also makes the pin its default. A workflow
# with no such command has nothing to check. Without a pin the shape and
# channel checks still run; the missing pin is a problem of its own above.
# Preview's build job is held further below: it must run both commands.
Dir.glob(File.join(workflows_dir, "*.{yml,yaml}")).sort.each do |path|
  label = File.basename(path)
  begin
    parsed = YAML.safe_load(File.read(path), aliases: true)
  rescue Psych::Exception
    next # refused by name above: ci.yml with its pin, the rest with the secrets
  end
  rustup_commands(toolchain_text(parsed)).each do |command, shape, toolchain|
    if shape.nil?
      problems << "#{label}: unrecognised rustup usage `#{command}`; a command that mentions rustup must be " \
                  "`rustup toolchain install <pin>` (options: #{RUSTUP_VALUE_OPTIONS.join(", ")}), `rustup default <pin>` " \
                  "or `rustup component add <component>...`, in bare words, so it can be held to ci.yml's pin"
      next
    end
    next if shape == :component

    action = shape == :default ? "makes %s its default" : "installs %s"
    if toolchain.match?(FLOATING_TOOLCHAIN)
      problems << "#{label} #{format(action, "the floating channel #{toolchain}")} (`#{command}`); " \
                  "a channel moves under the workflow, so code no commit changed can break it the day it moves"
    elsif ci_pin && toolchain != ci_pin
      problems << "#{label} #{format(action, toolchain)}, not ci.yml's toolchain #{ci_pin} (`#{command}`); " \
                  "every workflow builds with the compiler the CI gate passed on"
    end
  end

  # A job that installs a toolchain also makes the pin its default. Installing
  # leaves a default the runner already selected in place, so without the
  # default the job's bare cargo runs the runner's compiler, not the one it
  # installed. A job with no rustup command has nothing to check.
  jobs = parsed.is_a?(Hash) && parsed["jobs"].is_a?(Hash) ? parsed["jobs"] : {}
  jobs.each do |job_name, job|
    job_commands = rustup_commands(toolchain_text({ "jobs" => { job_name => job } }))
    next unless job_commands.any? { |_, shape, _| shape == :install }
    next if job_commands.any? { |_, shape, toolchain| shape == :default && (ci_pin.nil? || toolchain == ci_pin) }

    problems << "#{label} job `#{job_name}` installs the pin but never makes it the default " \
                "(no `rustup default #{ci_pin || "<pin>"}` in the job); installing leaves the runner's default in place, " \
                "so the job's bare cargo runs the runner's compiler"
  end
end

# ------------------------------------------------------------ native build ---

if build
  expected_matrix = list("CONTRACT_MATRIX").map do |row|
    runner, target, asset = row.split("|")
    { "runner" => runner, "target" => target, "asset" => asset }
  end
  actual_matrix = (build.dig("strategy", "matrix") || {})["include"] || []
  check.(actual_matrix.sort_by { |row| row["asset"].to_s } == expected_matrix.sort_by { |row| row["asset"] },
         "the build matrix is #{actual_matrix.inspect}, expected exactly #{expected_matrix.inspect}")
  check.(build.dig("strategy", "fail-fast") == false,
         "one failing target cancels the others, so a failure hides the state of the rest")

  checkout = uses_step(build, "actions/checkout")
  check.(checkout&.dig("with", "ref") == "${{ needs.preflight.outputs.commit }}",
         "a build job does not check out the exact commit preflight named")

  text = run_text(build)
  check.(text.include?("git rev-parse HEAD"),
         "a build job never confirms it is on the commit being published")
  check.(text.include?("rustc -vV"),
         "a build job never confirms the runner really is the target it claims")

  # The compiler a preview is built and linted with is ci.yml's pin (read in
  # "toolchain" above), installed and made the default by the build job itself.
  # Read through the same shapes as the pin, so a toolchain is matched as a
  # whole word (`1.99.1` is not `1.99.10`) wherever the options put it.
  rustup_build = rustup_commands(toolchain_text({ "jobs" => { "build" => build } }))
  if ci_pin
    check.(rustup_build.any? { |_, shape, toolchain| shape == :install && toolchain == ci_pin },
           "a build job does not install ci.yml's toolchain #{ci_pin} (`rustup toolchain install #{ci_pin}`); " \
           "a preview must be built by the compiler its gate passed on")
    check.(rustup_build.any? { |_, shape, toolchain| shape == :default && toolchain == ci_pin },
           "a build job does not make ci.yml's toolchain #{ci_pin} its default (`rustup default #{ci_pin}`), " \
           "so cargo builds with whatever toolchain the runner already selects")
  end

  rustup_build.each do |command, shape, toolchain|
    next unless %i[install default].include?(shape) && toolchain.match?(FLOATING_TOOLCHAIN)

    what = shape == :default ? "makes the floating channel %s its default" : "installs the floating channel %s"
    problems << "a build job #{format(what, toolchain)} (`#{command}`); " \
                "a channel moves under the workflow, so code no commit changed can fail its lints the day it moves"
  end

  build_step = step_index(build, "cargo build --locked --release")
  if build_step.nil?
    problems << "no step builds the release binary"
  else
    list("CONTRACT_GATES").each do |gate|
      index = step_index(build, gate)
      if index.nil?
        problems << "the gate `#{gate}` does not run before a preview binary is built"
      else
        check.(index < build_step,
               "the gate `#{gate}` runs after the binary was already built")
      end
    end

    stamp = steps_of(build).find { |step| commands(step["run"]).include?("cargo build --locked --release") }
    env = stamp["env"] || {}
    check.(env[ENV.fetch("CONTRACT_CHANNEL_VARIABLE")] == ENV.fetch("CONTRACT_CHANNEL"),
           "the release build is not stamped #{ENV.fetch('CONTRACT_CHANNEL_VARIABLE')}=#{ENV.fetch('CONTRACT_CHANNEL')}, so the binary would claim a channel it is not")
    check.(env[ENV.fetch("CONTRACT_ID_VARIABLE")] == "${{ needs.preflight.outputs.build_id }}",
           "the release build is not stamped with the id preflight named it through #{ENV.fetch('CONTRACT_ID_VARIABLE')}")

    status_step = step_index(build, "status --json")
    smoke_step = step_index(build, "./scripts/smoke.sh target/release/xfx")
    package_step = step_index(build, "${{ matrix.asset }}")

    if status_step.nil?
      problems << "nothing runs the binary that was just built to see what it says it is"
    else
      status_run = runs_of(build)[status_step]
      check.(status_step > build_step, "the channel is asserted before the binary exists")
      check.(status_run.include?("build_channel") && status_run.include?(ENV.fetch("CONTRACT_CHANNEL")),
             "the built binary is never asserted to report the preview channel")
      check.(status_run.include?("build_revision"),
             "the built binary is never asserted to report a build revision")
      check.(status_run.include?("needs.preflight.outputs.sha12"),
             "the reported revision is not compared against the commit being published")
      check.(status_run.include?("needs.preflight.outputs.build_id") &&
               status_run.include?('status.get("version")') &&
               status_run.include?("(preview {build_id})"),
             "the built binary's version line is never asserted to end with the id the build was stamped with")
    end

    check.(!smoke_step.nil? && smoke_step > build_step,
           "the release binary is not smoke-tested after it is built")
    if !package_step.nil? && !smoke_step.nil?
      check.(package_step > smoke_step,
             "the asset is named and checksummed before the binary passed the smoke test")
    end
  end

  package = steps_of(build).find { |step| commands(step["run"]).include?("cp target/release/xfx") }
  if package.nil?
    problems << "no step copies the built binary to its published name"
  else
    run = commands(package["run"])
    check.(run.include?('"${{ matrix.asset }}"'),
           "the published asset is not named from the matrix, so a row could publish another row's name")
    check.(run.include?("chmod"), "the published asset is not made executable")
    check.(run.include?("sha256sum") || run.include?("shasum -a 256"),
           "the published asset is not checksummed on the runner that built it")
  end

  upload = uses_step(build, "actions/upload-artifact")
  check.(upload&.dig("with", "name") == "${{ matrix.asset }}",
         "the artifact is not named after the asset it carries")
  check.(upload&.dig("with", "if-no-files-found") == "error",
         "an empty artifact upload would be tolerated, and publish would then be short an asset")
end

# ------------------------------------------------------------- publication ---

if publish
  assets = list("CONTRACT_ASSETS")
  manifest = list("CONTRACT_MANIFEST")

  checkout = uses_step(publish, "actions/checkout")
  check.(checkout&.dig("with", "ref") == "${{ needs.preflight.outputs.commit }}",
         "publish does not check out the exact commit it is publishing")
  check.(checkout&.dig("with", "persist-credentials") == false,
         "publish leaves the checkout's token in the working copy, next to a step that clones another repository")
  check.(!uses_step(publish, "actions/download-artifact").nil?,
         "publish never downloads the artifacts the build jobs produced")

  assemble = steps_of(publish).find { |step| commands(step["run"]).include?("SHA256SUMS") }
  if assemble.nil?
    problems << "no step assembles the release directory"
  else
    run = commands(assemble["run"])
    assets.each do |asset|
      check.(run.include?(asset), "the release directory is assembled without #{asset}")
    end
    check.(run.include?("sha256sum --check --strict") || run.include?("shasum -a 256 -c"),
           "the checksums written into SHA256SUMS are never verified against the files")
    check.(run.include?(".sha256"),
           "the checksum computed on the native runner is never compared with the file about to be published")
    check.(manifest.all? { |name| run.include?(name) },
           "the release directory is not compared against the exact five-name manifest")
  end

  release = steps_of(publish).find { |step| commands(step["run"]).include?("gh release create") }
  if release.nil?
    problems << "nothing creates the prerelease"
  else
    run = commands(release["run"])
    check.(run.include?("--prerelease"), "the release is not marked as a prerelease")
    check.(run.include?("--latest=false"),
           "the release does not say `--latest=false`, so a preview would become the repository's latest release")
    check.(!run.include?("--draft"), "the release is a draft, so nothing can install it")
    check.(run.include?("--target"), "the release is not tied to a commit")
    check.(run.include?("needs.preflight.outputs.commit") || (release["env"] || {}).values.any? { |value| value.to_s.include?("needs.preflight.outputs.commit") },
           "the release target is not the exact source commit")
    manifest.each do |name|
      check.(run.include?(name), "the release is created without #{name}")
    end
  end

  notes = run_text(publish)
  check.(notes.include?(ENV.fetch("CONTRACT_QUALIFIED_INSTALL")),
         "the release notes do not print the qualified install command a first-time user needs")
  check.(notes.include?(ENV.fetch("CONTRACT_UNQUALIFIED_INSTALL")),
         "the release notes do not print the exact `brew install xfx-preview` command this channel promises")

  confirm = steps_of(publish).find { |step| commands(step["run"]).include?("gh release view") }
  if confirm.nil?
    problems << "nothing reads the release back, so the flags are believed rather than checked"
  else
    run = commands(confirm["run"])
    %w[isPrerelease isDraft isLatest].each do |field|
      check.(run.include?(field), "the published release is never checked for #{field}")
    end
    check.(run.include?("git/ref/tags/"),
           "the published tag is never confirmed to point at the source commit")
    manifest.each do |name|
      check.(run.include?(name), "the published asset set is not compared against #{name}")
    end
  end

  # Every `--json` list is checked against the fields the subcommand it belongs
  # to actually accepts. gh exits 1 on an unknown field, so a wrong list is a
  # step that always fails -- and it fails after the release exists, which is
  # the one place in this workflow where "try again" is not free.
  supported = {
    "view" => list("CONTRACT_GH_RELEASE_VIEW_FIELDS", " "),
    "list" => list("CONTRACT_GH_RELEASE_LIST_FIELDS", " "),
  }
  run_text(publish).scan(/--json\s+([A-Za-z0-9_,]+)/) do |(fields)|
    verb = Regexp.last_match.pre_match.scan(/gh release (view|list)\b/).flatten.last
    next if verb.nil?

    fields.split(",").reject(&:empty?).each do |field|
      check.(supported.fetch(verb).include?(field),
             "`gh release #{verb} --json` is asked for `#{field}`, which it does not support; " \
             "the fields it accepts are #{supported.fetch(verb).join(', ')}")
    end
  end

  # ------------------------------------------------------------------ tap ---

  secret = ENV.fetch("CONTRACT_TAP_SECRET")
  release_at = release.nil? ? nil : steps_of(publish).index(release)

  # A `uses:` step handed the key is refused with every other secret read in
  # `publish`, under "the key" above.

  tap_steps = steps_of(publish).select { |step| (step["env"] || {}).key?(secret) && step["run"] }
  if tap_steps.empty?
    problems << "no step updates the tap, so `brew install xfx-preview` would not see this build"
  end

  # Whatever a step touching the key does, it does these.
  tap_steps.each do |step|
    name = step["name"].to_s
    check.((step["env"] || {})[secret] == "${{ secrets.#{secret} }}",
           "`#{name}` does not read the repository-scoped deploy key from secrets.#{secret}")
    check.(step["continue-on-error"] != true,
           "`#{name}` is continue-on-error; a preview nobody can install would report success")

    run = commands(step["run"])
    guard = run[/if \[ -z "\$\{#{secret}:-\}" \]; then(.*?)\n\s*fi/m, 1]
    if guard.nil?
      problems << "`#{name}` has no explicit branch for a missing #{secret}"
    else
      check.(guard.include?("exit 1"),
             "in `#{name}` a missing #{secret} does not fail the run; the release would be published with no way to install it")
      check.(!guard.include?("exit 0"),
             "in `#{name}` a missing #{secret} is treated as success")
    end
    check.(run.include?("known_hosts"), "`#{name}` does not pin GitHub's host key")
    check.(!run.include?("ssh-keyscan"),
           "`#{name}` trusts a host key handed to it by the network it is defending against")
    check.(run.include?("unset #{secret}"),
           "`#{name}` leaves the key in its environment after loading it into the agent")
  end

  # The prerequisite: the cheaply checkable reasons the tap step would fail are
  # found before a release exists, because a published release cannot be
  # recalled. Its scope is deliberately bounded -- key present, SSH
  # authentication, the tap cloned at master, the template there -- and it must
  # not claim, by pushing anything, that the later update is already decided.
  prepare = tap_steps.find { |step| commands(step["run"]).include?("git ls-remote") }
  if prepare.nil?
    problems << "nothing checks the tap is reachable before the release is created; a missing key, a key the tap does not know, or a missing template would be discovered after publishing"
  else
    run = commands(prepare["run"])
    prepare_at = steps_of(publish).index(prepare)
    check.(release_at.nil? || prepare_at < release_at,
           "the tap prerequisite runs after `gh release create`, so the release exists before anyone knows it can be installed")
    check.(run.include?(ENV.fetch("CONTRACT_TAP_REMOTE")),
           "the prerequisite does not reach the tap over SSH")
    check.(run.include?("git clone"),
           "the prerequisite does not clone the tap, so the push step has nothing prepared to render in")
    check.(run.include?("origin master") && run.include?("reset --hard origin/master"),
           "the prerequisite does not fetch and reset the exact master branch it will push to")
    check.(run.include?("tap/#{ENV.fetch('CONTRACT_FORMULA_TEMPLATE')}"),
           "the prerequisite does not require the formula template that the render depends on")
    check.(run.match?(/-f tap\/#{Regexp.escape(ENV.fetch('CONTRACT_FORMULA_TEMPLATE'))}/),
           "the prerequisite never tests that the template file exists")

    # It checks; it does not change anything, and it does not push -- not even
    # a dry run. A tap mutated before the release would point at a download
    # that does not exist yet, and a dry run would be a claim about a decision
    # the server has not made: whether the update is accepted is settled when
    # the update is attempted, by the push step, which fails hard.
    pushes = run.scan(/git -C tap push[^\n]*/)
    check.(pushes.empty?,
           "the prerequisite pushes to the tap before the release exists: #{pushes.inspect}; a real push mutates it and a dry run cannot promise the later push is accepted")
    check.(!run.include?("git -C tap commit"),
           "the prerequisite commits to the tap before the release exists")
    check.(!run.include?(">tap/#{ENV.fetch('CONTRACT_FORMULA_RENDERED')}"),
           "the prerequisite renders the formula before the release exists")
  end

  push_step = tap_steps.find { |step| commands(step["run"]).include?("git -C tap push origin") }
  if push_step.nil?
    problems << "nothing pushes the rendered formula to the tap"
  else
    run = commands(push_step["run"])
    push_at = steps_of(publish).index(push_step)
    check.(release_at.nil? || push_at > release_at,
           "the tap is pushed before the release it names exists, so the formula would point at a download that is not there")
    check.(!run.include?("git clone"),
           "the push step clones the tap again instead of reusing the checkout the prerequisite proved")
    check.(run.include?(ENV.fetch("CONTRACT_FORMULA_TEMPLATE")),
           "the formula is not rendered from the tracked template")
    check.(run.include?(ENV.fetch("CONTRACT_FORMULA_RENDERED")),
           "the rendered formula is not written to #{ENV.fetch('CONTRACT_FORMULA_RENDERED')}")
    check.(run.include?("ruby -c"), "the rendered formula is never syntax-checked")
    check.(run.include?("class #{ENV.fetch('CONTRACT_FORMULA_CLASS')}"),
           "the rendered formula is never confirmed to be the #{ENV.fetch('CONTRACT_FORMULA_CLASS')} formula")
    check.(run.match?(/grep -q '@\[A-Z0-9_\]\*@'/),
           "an unrendered placeholder would be pushed to the tap")

    expected_placeholders = list("CONTRACT_PLACEHOLDERS").sort
    rendered_placeholders = run.scan(/@[A-Z0-9_]+@/).uniq.sort
    check.(rendered_placeholders == expected_placeholders,
           "the render substitutes #{rendered_placeholders.inspect}, but the formula template needs #{expected_placeholders.inspect}")

    check.(run.include?("preview_version_gt"),
           "the push step has no numeric freshness comparator")
    check.(run.scan(/refuse_downgrade/).length >= 3,
           "the freshness guard is not re-asked after every fetch and before the commit")
    check.(run.include?("for attempt in 1 2 3"),
           "the tap push does not retry a lost race")
    fetch_at = run.index("git -C tap fetch")
    commit_at = run.index("git -C tap commit")
    check.(!fetch_at.nil? && !commit_at.nil? && fetch_at < commit_at,
           "the tap is committed without being refetched first")
    check.(run.include?("exit 1"),
           "the push step cannot fail, so an unusable tap would be reported as a publication")
  end

  # ---------------------------------------------------------------- prune ---

  prune = steps_of(publish).find { |step| commands(step["run"]).include?("gh release delete") }
  if prune.nil?
    problems << "old previews are never pruned"
  else
    run = commands(prune["run"])
    check.(run.include?('startswith("preview-")') && run.include?("isPrerelease"),
           "the prune does not restrict itself to preview prereleases, so it could delete a stable release")
    check.(run.include?(".[#{ENV.fetch('CONTRACT_KEEP')}:]"),
           "the prune does not keep exactly #{ENV.fetch('CONTRACT_KEEP')} previews")
    check.(run.include?("sort_by(.createdAt)"),
           "the prune does not order previews by creation, so which fifteen survive is arbitrary")
    check.(run.include?("--cleanup-tag"),
           "a pruned preview leaves its tag behind")
    check.(run.include?("preview-*"),
           "the delete loop does not re-check that what it is about to delete is a preview")

    prune_index = steps_of(publish).index(prune)
    check.(push_step.nil? || steps_of(publish).index(push_step) < prune_index,
           "previews are pruned before the tap was updated")
  end
end

# ------------------------------------------------------- what must not be ---

# The lookbehind keeps `scripts/check-no-secrets.sh` from reading as a secret.
secret_refs = raw.scan(/(?<![-\w])secrets\.[A-Za-z_][A-Za-z0-9_]*/).uniq
check.(secret_refs == ["secrets.#{ENV.fetch('CONTRACT_TAP_SECRET')}"],
       "the workflow reads #{secret_refs.inspect}; the only credential it may use is the repository-scoped tap deploy key")

["cargo publish", "crates.io", "refs/tags/v"].each do |forbidden|
  check.(!raw.include?(forbidden),
         "the preview workflow mentions `#{forbidden}`; a preview is not a release and must not make one")
end

problems.each { |problem| warn "check-preview-contract: #{problem}" }
exit(problems.empty? ? 0 : 1)
RUBY
	fail 'the workflow does not satisfy the preview publication contract'
fi

# --- the gh field pin, against the gh that is installed ----------------------
#
# The workflow check above rejects a `--json` field its subcommand does not
# accept, using the lists pinned at the top of this file. A pin is worth only
# as much as its last comparison with reality, so when gh is here it is asked
# directly rather than trusted: its field list is what it prints when `--json`
# arrives with no value, which is why the invocation below looks like a
# mistake. When gh is absent, unauthenticated, or outside a GitHub checkout it
# says so and the pin stands unverified -- this never passes quietly for having
# asked nothing.

if command -v gh >/dev/null 2>&1; then
	for verb in view list; do
		case "$verb" in
		view) pinned="$CONTRACT_GH_RELEASE_VIEW_FIELDS" ;;
		list) pinned="$CONTRACT_GH_RELEASE_LIST_FIELDS" ;;
		*) pinned='' ;;
		esac

		usage="$(gh release "$verb" --json 2>&1 || true)"
		if ! grep -q 'comma-separated fields' <<<"$usage"; then
			printf 'check-preview-contract: gh did not report its --json fields for `release %s`; the pinned list is unverified here\n' "$verb"
			continue
		fi

		live="$(printf '%s\n' "$usage" | sed -n 's/^[[:space:]][[:space:]]*\([a-zA-Z][a-zA-Z0-9_]*\)$/\1/p')"
		for field in $pinned; do
			if ! grep -qx "$field" <<<"$live"; then
				fail "the pinned field list for \`gh release $verb --json\` includes '$field', which the installed gh does not accept"
			fi
		done
	done
fi

# --- the freshness comparator, executed rather than asserted -----------------

work="$(mktemp -d "${TMPDIR:-/tmp}/xfx-preview-contract.XXXXXX")"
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

ruby -ryaml - "$workflow" >"$work/publish.sh" <<'RUBY'
document = YAML.safe_load(File.read(ARGV.fetch(0)), aliases: true)
job = (document["jobs"] || {})["publish"] || {}
print (job["steps"] || []).map { |step| step["run"].to_s }.join("\n")
RUBY

# --- the exact-tag latest query, executed rather than asserted ---------------
#
# jq's `//` is "alternative", not "default": it fires on `false` exactly as it
# fires on `null`. A query that reads `isLatest` and then defaults it that way
# answers "missing" for the one case this readback exists to see -- a preview
# that is correctly not the latest release -- and fails a correct publication
# after the release has been created. So the shipped filter is run here over
# literal releases rather than being read for plausibility.

awk "/^latest_of_tag='\$/, /^'\$/" "$work/publish.sh" >"$work/latest-query.sh"
if [ ! -s "$work/latest-query.sh" ]; then
	fail 'the exact-tag latest query could not be extracted, so the readback is unproven'
elif ! command -v jq >/dev/null 2>&1; then
	printf 'check-preview-contract: jq is not installed; the latest query is unverified here\n'
else
	# shellcheck source=/dev/null
	. "$work/latest-query.sh"

	answers() {
		local want="$1" tag="$2" releases="$3" got
		got="$(printf '%s' "$releases" | jq -r --arg tag "$tag" "$latest_of_tag")"
		if [ "$got" != "$want" ]; then
			fail "the latest query answers '$got' for $releases, expected '$want'"
		fi
	}

	# The case the whole readback is about, and the case `//` gets wrong.
	answers false T '[{"tagName":"T","isLatest":false}]'
	answers true T '[{"tagName":"T","isLatest":true}]'
	# Absent is not the same answer as false, and must not be reported as one.
	answers missing T '[{"tagName":"OTHER","isLatest":true}]'
	answers missing T '[]'
	# The exact tag is selected, not the first release that happens to be there.
	answers false T '[{"tagName":"OTHER","isLatest":true},{"tagName":"T","isLatest":false}]'
fi

awk '/^preview_version_gt\(\) \{$/, /^\}$/' "$work/publish.sh" >"$work/version-gt.sh"
if [ ! -s "$work/version-gt.sh" ]; then
	fail 'the shipped preview_version_gt() could not be extracted, so the no-downgrade guard is unproven'
else
	# shellcheck source=/dev/null
	. "$work/version-gt.sh"

	newer() {
		if ! preview_version_gt "$1" "$2"; then
			fail "the freshness guard refuses a strictly newer version: $1 is newer than $2"
		fi
	}
	not_newer() {
		if preview_version_gt "$1" "$2"; then
			fail "the freshness guard would downgrade the tap: it accepts $1 over $2"
		fi
	}

	version='2026.08.22.054213.32601234567.1'
	# A later second, a later day, a later run, a later attempt.
	newer "$version" '2026.08.22.054212.32601234567.1'
	newer "$version" '2026.08.21.235959.99999999999.9'
	newer '2026.08.22.054213.32601234568.1' "$version"
	newer '2026.08.22.054213.32601234567.2' "$version"
	# The same build is not newer than itself: a re-render must not churn the tap.
	not_newer "$version" "$version"
	not_newer '2026.08.22.054212.32601234567.1' "$version"
	not_newer '2026.08.21.235959.99999999999.9' "$version"
	not_newer '2026.08.22.054213.32601234567.1' '2026.08.22.054213.32601234567.2'
	# `08` and `09` are not octal here, whatever the shell would like to think.
	newer '2026.08.22.094213.32601234567.1' '2026.08.22.084213.32601234567.1'
	newer '2026.09.22.054213.32601234567.1' '2026.08.22.054213.32601234567.1'
fi

# --- the epoch gate, executed rather than asserted ---------------------------
#
# The gate is a decision about two commits, so it is run over real ones: a
# scratch repository holding an epoch bump and a push that is not one, each
# fetched into a one-commit-deep checkout the way `actions/checkout` leaves it,
# with the gate fetching the previous commit itself exactly as it does on a
# runner. A gate that answers "publish" to everything, or "skip" to an actual
# bump, or treats a commit it cannot see as a reason to go ahead, fails here.
# The scratch git ignores the machine's own configuration, so a signing or
# rewrite rule in it cannot change the answer.

ruby -ryaml - "$workflow" >"$work/epoch-gate.sh" <<'RUBY'
document = YAML.safe_load(File.read(ARGV.fetch(0)), aliases: true)
job = (document["jobs"] || {})["preflight"] || {}
gate = (job["steps"] || []).find { |step| step["id"] == "epoch" } || {}
print gate["run"].to_s
RUBY

scratch_git() {
	GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 git \
		-c user.name=contract -c user.email=contract@example.invalid \
		-c init.defaultBranch=main -c commit.gpgsign=false "$@"
}

if [ ! -s "$work/epoch-gate.sh" ]; then
	fail 'the epoch gate could not be extracted, so what it decides is unproven'
elif ! command -v git >/dev/null 2>&1; then
	fail 'git is required to run the epoch gate over real commits'
else
	origin="$work/epoch-origin"
	scratch_git init -q "$origin"
	mkdir -p "$origin/$(dirname "$CONTRACT_EPOCH")"
	printf 'phase3\n' >"$origin/$CONTRACT_EPOCH"
	printf 'one\n' >"$origin/unit"
	scratch_git -C "$origin" add -A
	scratch_git -C "$origin" commit -q -m 'the previous epoch'
	previous="$(scratch_git -C "$origin" rev-parse HEAD)"
	printf 'phase4\n' >"$origin/$CONTRACT_EPOCH"
	scratch_git -C "$origin" commit -q -a -m 'bump the epoch'
	bump="$(scratch_git -C "$origin" rev-parse HEAD)"
	printf 'two\n' >"$origin/unit"
	scratch_git -C "$origin" commit -q -a -m 'a unit of the next epic'
	unit="$(scratch_git -C "$origin" rev-parse HEAD)"
	# Two histories a force-push could have replaced: neither is an ancestor of
	# `unit`, one already carries the bump and one does not. Each keeps a branch
	# so the remote still serves it.
	scratch_git -C "$origin" checkout -q -b rewritten-bumped "$previous"
	printf 'phase4\n' >"$origin/$CONTRACT_EPOCH"
	printf 'rewritten\n' >"$origin/unit"
	scratch_git -C "$origin" commit -q -a -m 'a rewritten history, bumped'
	rewritten_bumped="$(scratch_git -C "$origin" rev-parse HEAD)"
	scratch_git -C "$origin" checkout -q -b rewritten-plain "$previous"
	printf 'rewritten\n' >"$origin/unit"
	scratch_git -C "$origin" commit -q -a -m 'a rewritten history, not bumped'
	rewritten_plain="$(scratch_git -C "$origin" rev-parse HEAD)"
	scratch_git -C "$origin" checkout -q main

	# The gate drops every GIT_* before its first git, as a runner's step
	# must, so the pins scratch_git sets cannot reach its git through the
	# environment: under a HOME whose config names an fsmonitor, its
	# `git diff` ran it. A `git` first on its PATH sets them after the drop.
	mkdir -p "$work/pinned-bin"
	printf '#!/bin/sh\nGIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 exec %s "$@"\n' \
		"'$(command -v git)'" >"$work/pinned-bin/git"
	chmod 755 "$work/pinned-bin/git"

	# gate <publish|skip|error> <before> <after> [the GITHUB_SHA it is told]
	gate() {
		local want="$1" before="$2" after="$3" sha="${4:-$3}" checkout status got
		checkout="$(mktemp -d "$work/epoch-checkout.XXXXXX")"
		scratch_git init -q "$checkout"
		scratch_git -C "$checkout" remote add origin "file://$origin"
		scratch_git -C "$checkout" fetch -q --no-tags --depth=1 origin "$after"
		scratch_git -C "$checkout" checkout -q --detach FETCH_HEAD
		: >"$checkout.output"
		status=0
		(
			cd "$checkout"
			BEFORE="$before" GITHUB_SHA="$sha" GITHUB_OUTPUT="$checkout.output" \
				PATH="$work/pinned-bin:$PATH" \
				bash --noprofile --norc -eo pipefail "$work/epoch-gate.sh"
		) >"$checkout.log" 2>&1 || status=$?
		got="$(sed -n 's/^publish=//p' "$checkout.output" | tr '\n' ' ')"
		# The injection fixtures below would leave this file behind if any part
		# of their input were ever run.
		if [ -e "$checkout/pwned" ]; then
			fail "the epoch gate ran part of its input as a command: $(printf '%q' "$before")"
			return 0
		fi
		case "$want" in
		publish) [ "$status" -eq 0 ] && [ "$got" = 'true ' ] && return 0 ;;
		skip) [ "$status" -eq 0 ] && [ "$got" = 'false ' ] && return 0 ;;
		error) [ "$status" -ne 0 ] && [ "$got" != 'true ' ] && return 0 ;;
		esac
		fail "the epoch gate, from $(printf '%q' "${before:0:40}") to ${sha:0:12}, exited $status with publish=[${got% }]; expected $want"
	}

	# The bump itself, and a push that carries it among other commits: the
	# two-dot diff the filter reads names the file either way.
	gate publish "$previous" "$bump"
	gate publish "$previous" "$unit"
	# A unit that merges after the bump closes no epoch.
	gate skip "$bump" "$unit"
	# A push with no previous commit closes no epoch, and is not an error.
	gate skip 0000000000000000000000000000000000000000 "$unit"
	# A previous commit the remote does not have, and one that is not a commit
	# at all: no publication, and a run that says so in red.
	gate error ffffffffffffffffffffffffffffffffffffffff "$unit"
	gate error 'main' "$unit"
	# A force-push: the previous commit is not an ancestor, and the two-dot
	# diff between the two ends still answers. A rewritten history that already
	# had the bump closes no new epoch; one that did not, does.
	gate skip "$rewritten_bumped" "$unit"
	gate publish "$rewritten_plain" "$unit"
	# Input shaped to run something, each refused before it reaches git, with
	# nothing executed: a substitution, a command after a real sha, a second
	# line after one (bash's `=~` anchors to the whole string, not a line).
	# shellcheck disable=SC2016
	gate error '$(touch pwned)' "$unit"
	gate error "$previous;touch pwned" "$unit"
	gate error "$previous"$'\n''touch pwned' "$unit"
	gate error '0000000000000000000000000000000000000000`touch pwned`' "$unit"
	# A diff that fails on its own, after the fetch succeeded: the commit being
	# published is not in the checkout.
	gate error "$previous" "$unit" eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee
fi

# --- the documentation the contract promises ---------------------------------

if [ -f "$readme" ]; then
	if ! grep -Fq "$CONTRACT_QUALIFIED_INSTALL" "$readme"; then
		fail "$readme does not document the qualified install command ($CONTRACT_QUALIFIED_INSTALL)"
	fi
	if ! grep -Fq "$CONTRACT_UNQUALIFIED_INSTALL" "$readme"; then
		fail "$readme does not document the exact command this channel promises ($CONTRACT_UNQUALIFIED_INSTALL)"
	fi
fi

# --- actionlint, when it is here ---------------------------------------------
#
# The workflow lints itself in CI on a machine where actionlint is installed on
# purpose. Locally it is a bonus, not a requirement: a developer without it
# still gets every assertion above.

if command -v actionlint >/dev/null 2>&1; then
	if ! actionlint "$workflow" >"$work/actionlint.txt" 2>&1; then
		# Which actionlint said so, named in the failure rather than left to be
		# guessed: a rejection of a runner label this repository already builds
		# on is far more often a stale local binary than a bad workflow, and
		# that is the same mistake the pinned floor above exists for.
		fail "actionlint $(actionlint --version | sed -n 1p) rejects the preview workflow (the workflow pins v$CONTRACT_ACTIONLINT_MINIMUM or newer):"
		cat "$work/actionlint.txt" >&2
	fi
fi

if [ "$failures" -ne 0 ]; then
	printf 'check-preview-contract: %d problem(s) found\n' "$failures" >&2
	exit 1
fi

printf 'check-preview-contract: ok (%s)\n' "$workflow"
finished=1
