#!/usr/bin/env bash
# Run one arm of an eval: a task set from bench/harbor/sets/, one model (and
# optionally an effort and an advisor), several attempts per task, through
# Harbor, then print the report for the job. See bench/harbor/README.md.
#
# **Repeated, and guarded.** On these tasks one run differs from the next by
# up to 1.8x in tokens and flips pass to fail, so an arm is ATTEMPTS runs of
# every task, never one. And the setup failures seen so far are checked for
# before anything is spent: stale Harbor networks that exhaust Docker's
# address pools, more concurrent sessions than a provider's rate limit allows,
# and a job name reused so that two arms' trials land in one directory.
#
# Inputs are environment variables (`make eval` passes its own through):
#   MODEL     provider/model, required
#   SET       a set name in bench/harbor/sets/ or a path (default heavy4)
#   ATTEMPTS  runs per task (default 3)
#   JOBS      concurrent trials (default 2 for zai/*, 4 otherwise)
#   EFFORT, ADVISOR, NAME, BINARY, HARBOR_ARGS, RESUME=1, DRY_RUN=1
#   NETWORK_BUDGET  Docker bridge networks allowed in use at once (default 28)
set -euo pipefail

BLUE='\033[0;34m'; GREEN='\033[0;32m'; YELLOW='\033[1;33m'; RED='\033[0;31m'; NC='\033[0m'
info()    { printf "${BLUE}[eval]${NC} %s\n" "$1"; }
success() { printf "${GREEN}[eval]${NC} %s\n" "$1"; }
warn()    { printf "${YELLOW}[eval]${NC} %s\n" "$1" >&2; }
die()     { printf "${RED}[eval]${NC} %s\n" "$1" >&2; exit 1; }

readonly DATASET="terminal-bench/terminal-bench-2-1"
readonly TASK_PREFIX="terminal-bench/"
readonly AGENT="summer_agent:Summer"
# The provider a model named without one means, as the adapter assumes.
readonly DEFAULT_PROVIDER="anthropic"
# Z.ai limits concurrent sessions per key: six at once lost 10 of 12 trials.
readonly ZAI_JOBS=2
readonly DEFAULT_JOBS=4
# Where `/login` files keys: one keychain account per provider id.
readonly KEYCHAIN_SERVICE="summer-code"
# Docker's default address pools hold 31 bridge networks (172.17-31.0.0/16 and
# 16 /20s of 192.168.0.0/16); every trial takes one. Kept under that, because
# a job that runs out fails every trial still waiting at setup.
readonly NETWORK_BUDGET="${NETWORK_BUDGET:-28}"
# The suffix of the network Harbor's compose project makes for each trial.
readonly HARBOR_NETWORK_SUFFIX="__env_default"

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly JOBS_DIR="$repo/bench/harbor/jobs"
readonly SETS_DIR="$repo/bench/harbor/sets"
readonly DEFAULT_BINARY="$repo/target/static/x86_64-unknown-linux-musl/release/summer"

# =============================================================================
# Inputs
# =============================================================================

[[ -n "${MODEL:-}" ]] || die "MODEL is required, as provider/model (such as anthropic/claude-sonnet-5-5)"
SET="${SET:-heavy4}"
ATTEMPTS="${ATTEMPTS:-3}"
EFFORT="${EFFORT:-}"
ADVISOR="${ADVISOR:-}"
BINARY="${BINARY:-$DEFAULT_BINARY}"
HARBOR_ARGS="${HARBOR_ARGS:-}"
RESUME="${RESUME:-}"
DRY_RUN="${DRY_RUN:-}"

provider_of() {
    if [[ "$1" == */* ]]; then
        printf '%s\n' "${1%%/*}"
    else
        printf '%s\n' "$DEFAULT_PROVIDER"
    fi
}

provider="$(provider_of "$MODEL")"
if [[ "$provider" == "zai" ]]; then
    JOBS="${JOBS:-$ZAI_JOBS}"
else
    JOBS="${JOBS:-$DEFAULT_JOBS}"
fi
[[ "$ATTEMPTS" =~ ^[1-9][0-9]*$ ]] || die "ATTEMPTS must be a positive integer, not '$ATTEMPTS'"
[[ "$JOBS" =~ ^[1-9][0-9]*$ ]] || die "JOBS must be a positive integer, not '$JOBS'"
[[ "$NETWORK_BUDGET" =~ ^[0-9]+$ ]] || die "NETWORK_BUDGET must be an integer, not '$NETWORK_BUDGET'"

# The adapter forwards only the executor's key into the container, so an
# advisor on another provider would find no credential, and summer offers the
# advise tool only when its credential resolves: the arm would silently run
# without the advisor it is named for.
if [[ -n "$ADVISOR" && "$(provider_of "$ADVISOR")" != "$provider" ]]; then
    die "ADVISOR $ADVISOR is not on $provider, and the adapter forwards only $provider's key; the advisor would never be offered"
fi

if [[ -f "$SET" ]]; then
    set_file="$SET"
else
    set_file="$SETS_DIR/$SET.txt"
fi
[[ -f "$set_file" ]] || die "no task set '$SET' (looked for $set_file)"
set_name="$(basename "$set_file" .txt)"

tasks=()
while IFS= read -r line; do
    line="${line%%#*}"
    line="${line//[[:space:]]/}"
    [[ -n "$line" ]] && tasks+=("$line")
done < "$set_file"
(( ${#tasks[@]} > 0 )) || die "task set $set_file names no tasks"

default_name="$set_name-${MODEL//\//-}"
[[ -n "$EFFORT" ]] && default_name+="-effort-$EFFORT"
[[ -n "$ADVISOR" ]] && default_name+="-advisor-${ADVISOR//\//-}"
NAME="${NAME:-$default_name}"
[[ "$NAME" != */* && "$NAME" != .* ]] || die "NAME must be a plain directory name, not '$NAME'"

# =============================================================================
# Checks
# =============================================================================

if [[ -e "$JOBS_DIR/$NAME" && "$RESUME" != 1 ]]; then
    die "job $NAME already exists in $JOBS_DIR; pick another NAME, or RESUME=1 to finish it"
fi

if [[ ! -f "$BINARY" ]]; then
    [[ "$DRY_RUN" == 1 ]] || die "no summer binary at $BINARY; run make static"
    warn "no summer binary at $BINARY yet"
fi

# The host variable Harbor reads each provider's key from, empty for a
# provider this script does not fetch a key for.
key_env_of() {
    case "$1" in
        anthropic) printf '%s\n' ANTHROPIC_API_KEY ;;
        zai)       printf '%s\n' ZAI_API_KEY ;;
        *)         printf '\n' ;;
    esac
}

# Exports the provider's key from the keychain when the environment lacks it.
# The key moves only through a variable and the environment, never argv.
resolve_key() {
    local provider="$1" key_env key
    key_env="$(key_env_of "$provider")"
    if [[ -z "$key_env" ]]; then
        warn "no key lookup for provider $provider; harbor reads its credential as usual"
        return 0
    fi
    if [[ -n "${!key_env:-}" ]]; then
        info "$key_env: from the environment"
        return 0
    fi
    if [[ "$DRY_RUN" == 1 ]]; then
        info "$key_env: unset; would read keychain $KEYCHAIN_SERVICE/$provider"
        return 0
    fi
    key="$(uvx --from keyring keyring get "$KEYCHAIN_SERVICE" "$provider")" \
        || die "$key_env is unset and keychain $KEYCHAIN_SERVICE/$provider has no key"
    [[ -n "$key" ]] || die "keychain $KEYCHAIN_SERVICE/$provider holds an empty key"
    export "$key_env=$key"
    info "$key_env: from keychain $KEYCHAIN_SERVICE/$provider"
}

resolve_key "$provider"

# Harbor networks left behind by killed runs: named for a trial's compose
# project, with nothing attached. A network in use belongs to a live trial.
stale_networks() {
    local name containers
    docker network ls --filter "name=$HARBOR_NETWORK_SUFFIX" --format '{{.Name}}' |
        while IFS= read -r name; do
            [[ "$name" == *"$HARBOR_NETWORK_SUFFIX" ]] || continue
            # Gone already when a trial tore it down between the two calls.
            containers="$(docker network inspect --format '{{len .Containers}}' "$name" 2>/dev/null)" \
                || continue
            if [[ "$containers" == 0 ]]; then
                printf '%s\n' "$name"
            fi
        done
}

check_networks() {
    local stale=() name removed=0 in_use
    if ! docker info >/dev/null 2>&1; then
        [[ "$DRY_RUN" == 1 ]] || die "docker is not reachable"
        warn "docker is not reachable; skipping the network checks"
        return 0
    fi
    mapfile -t stale < <(stale_networks)
    if [[ "$DRY_RUN" == 1 ]]; then
        info "would remove ${#stale[@]} stale *$HARBOR_NETWORK_SUFFIX networks with no containers"
        removed=${#stale[@]}
    else
        for name in "${stale[@]}"; do
            if docker network rm "$name" >/dev/null 2>&1; then
                removed=$((removed + 1))
            else
                warn "could not remove network $name"
            fi
        done
        info "removed $removed stale *$HARBOR_NETWORK_SUFFIX networks"
    fi
    in_use="$(docker network ls --filter driver=bridge --quiet | wc -l)"
    [[ "$DRY_RUN" == 1 ]] && in_use=$((in_use - removed))
    info "bridge networks: $in_use in use, $JOBS trials to start, budget $NETWORK_BUDGET"
    if (( in_use + JOBS > NETWORK_BUDGET )); then
        local message="$in_use bridge networks in use plus $JOBS trials exceeds NETWORK_BUDGET=$NETWORK_BUDGET; lower JOBS or remove networks (docker network ls)"
        [[ "$DRY_RUN" == 1 ]] || die "$message"
        warn "would refuse: $message"
    fi
}

check_networks

# =============================================================================
# Run
# =============================================================================

if [[ "$RESUME" == 1 && -e "$JOBS_DIR/$NAME" ]]; then
    # Resuming reads the arm from the job's own config.json, so a resumed job
    # cannot pick up a different model or set than the one it started with.
    harbor_cmd=(harbor job resume -p "$JOBS_DIR/$NAME")
else
    harbor_cmd=(harbor run -d "$DATASET" -a "$AGENT" -m "$MODEL"
        -n "$JOBS" -k "$ATTEMPTS" -o "$JOBS_DIR" --job-name "$NAME"
        --ak "binary=$BINARY")
    [[ -n "$EFFORT" ]] && harbor_cmd+=(--ak "effort=$EFFORT")
    [[ -n "$ADVISOR" ]] && harbor_cmd+=(--ak "advisor=$ADVISOR")
    for task in "${tasks[@]}"; do
        harbor_cmd+=(-i "$TASK_PREFIX$task")
    done
fi
read -ra extra_args <<< "$HARBOR_ARGS"
harbor_cmd+=("${extra_args[@]}")

key_env="$(key_env_of "$provider")"
shown="PYTHONPATH=$repo/bench/harbor"
[[ -n "$key_env" ]] && shown+=" $key_env=<redacted>"
info "arm: $NAME ($set_name, ${#tasks[@]} tasks x $ATTEMPTS attempts, $JOBS at once)"
printf -v quoted '%q ' "${harbor_cmd[@]}"
info "command: $shown ${quoted% }"

if [[ "$DRY_RUN" == 1 ]]; then
    success "dry run: nothing started"
    exit 0
fi

status=0
PYTHONPATH="$repo/bench/harbor" "${harbor_cmd[@]}" || status=$?
# The report runs even when harbor failed part way: whatever finished is worth
# reading, and the report counts the trials still unfinished.
python3 "$repo/bench/harbor/report.py" --jobs-dir "$JOBS_DIR" "$NAME"
exit "$status"
