#!/usr/bin/env bash
# Checks that each MCP client installed here works with Hardcover Desktop's
# MCP server. `just mcp-clients` builds the demo and calls it.
#
#   scripts/mcp-clients.sh [--timeout SECONDS] <hardcover-desktop binary> [client...]
#
# The binary must be a demo build (`--features demo`), and the demo app must
# be running (`just mcp-demo`): its `mcp` talks to that app, never to an
# account. The clients are claude, codex and opencode (all by default). Each
# gets a temporary MCP config naming `<binary> mcp`, is asked to call
# `reading_digest` and say the first Continue reading title, and passes when
# its answer has the title the server gives when asked directly. A client
# that isn't installed, or isn't signed in to its model, is skipped.
#
# A client's own configuration is never changed:
# - claude: `-p --strict-mcp-config --mcp-config <file>`, nothing saved.
# - codex: `exec --ignore-user-config --ephemeral` with `-c` overrides; its
#   sign-in still comes from CODEX_HOME. `codex exec` reads stdin to its end
#   when it isn't a terminal, so every client gets /dev/null.
# - opencode: `run --standalone` (a private server, which reads the config)
#   with OPENCODE_CONFIG, merged over the user's own, and `--archived`.
#
# MCP_CLIENTS_CODEX_MODEL picks codex's model: its default is sometimes "at
# capacity", and codex then waits minutes before it tries again.
#
# Exit status: 0 when no client failed (skips included), 1 when one did, 2
# when it can't run (no demo app, not a demo build).
set -euo pipefail
shopt -s inherit_errexit

PROMPT="Call the reading_digest tool of the hardcover MCP server, then reply with only \
the title of the first book under continue_reading."
CLIENTS=(claude codex opencode)

usage() {
    sed -n '4p' "$0" | sed 's/^#   //' >&2
    exit 2
}

timeout_secs=180
while [[ $# -gt 0 && $1 == --* ]]; do
    case $1 in
        --timeout)
            [[ $# -ge 2 && $2 =~ ^[0-9]+$ ]] || usage
            timeout_secs=$2
            shift 2
            ;;
        *) usage ;;
    esac
done
[[ $# -ge 1 ]] || usage
bin=$(realpath -- "$1")
shift
[[ -x $bin ]] || {
    echo "Not an executable: $bin" >&2
    exit 2
}
if [[ $# -gt 0 ]]; then
    wanted=("$@")
else
    wanted=("${CLIENTS[@]}")
fi
for client in "${wanted[@]}"; do
    [[ " ${CLIENTS[*]} " == *" $client "* ]] || {
        echo "Unknown client: $client (known: ${CLIENTS[*]})" >&2
        exit 2
    }
done
command -v jq >/dev/null || {
    echo "jq is needed" >&2
    exit 2
}

tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
# The clients run in a directory of their own, away from the server's FIFO,
# which a client looking through its directory would block on.
work=$tmp/work
mkdir "$work"

# What the server answers when asked directly: the title to look for.
expected_title() {
    local in=$tmp/server.in out=$tmp/server.out pid reply
    mkfifo "$in"
    # Bounded, so a server that never ends can't hold the script.
    timeout -k 5 60 "$bin" mcp <"$in" >"$out" 2>"$tmp/server.err" &
    pid=$!
    exec 3>"$in"
    printf '%s\n' \
        '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"mcp-clients","version":"1"}}}' \
        '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"reading_digest","arguments":{}}}' >&3
    reply=
    for _ in $(seq 1 60); do
        reply=$(jq -c 'select(.id == 2)' "$out" 2>/dev/null || true)
        [[ -n $reply ]] && break
        sleep 0.5
    done
    exec 3>&-
    wait "$pid" || true
    if [[ -z $reply ]]; then
        echo "The server didn't answer reading_digest: $(head -c 300 "$tmp/server.err")" >&2
        return 1
    fi
    if [[ $(jq -r '.result.isError' <<<"$reply") != false ]]; then
        echo "reading_digest failed: $(jq -r '.result.content[0].text // .error.message' <<<"$reply")" >&2
        echo "Start the demo app first (just mcp-demo), with this binary's build." >&2
        return 1
    fi
    jq -r '.result.structuredContent.continue_reading[0].title // empty' <<<"$reply"
}

title=$(expected_title) || exit 2
[[ -n $title ]] || {
    echo "The demo has nothing on Currently Reading to look for." >&2
    exit 2
}
echo "Expecting: $title (timeout ${timeout_secs}s a client)"

jq -n --arg bin "$bin" '{mcpServers: {hardcover: {command: $bin, args: ["mcp"]}}}' >"$tmp/claude.json"
jq -n --arg bin "$bin" '{mcp: {hardcover: {type: "local", command: [$bin, "mcp"], enabled: true}}}' \
    >"$tmp/opencode.json"

run_client() {
    local client=$1
    case $client in
        claude)
            (cd "$work" && timeout -k 10 "$timeout_secs" claude -p --strict-mcp-config \
                --mcp-config "$tmp/claude.json" --no-session-persistence \
                --allowedTools mcp__hardcover__reading_digest -- "$PROMPT")
            ;;
        codex)
            local model=()
            if [[ -n ${MCP_CLIENTS_CODEX_MODEL:-} ]]; then
                model=(-m "$MCP_CLIENTS_CODEX_MODEL")
            fi
            # A TOML string: JSON's quoting is valid TOML for a path.
            local command
            command=$(jq -rn --arg bin "$bin" '$bin | tojson')
            timeout -k 10 "$timeout_secs" codex exec --skip-git-repo-check --ephemeral --ignore-user-config \
                -C "$work" "${model[@]}" \
                -c "mcp_servers.hardcover.command=$command" -c 'mcp_servers.hardcover.args=["mcp"]' \
                -c 'model_reasoning_effort="low"' -c 'approval_policy="never"' "$PROMPT"
            ;;
        opencode)
            (cd "$work" && OPENCODE_CONFIG=$tmp/opencode.json timeout -k 10 "$timeout_secs" \
                opencode run --standalone --auto --archived "$PROMPT")
            ;;
    esac
}

failed=0
rows=()
for client in "${wanted[@]}"; do
    if ! command -v "$client" >/dev/null; then
        rows+=("$client|-|skip|not installed")
        continue
    fi
    version=$(timeout -k 5 20 "$client" --version </dev/null 2>/dev/null | head -1 || true)
    echo "Running $client…" >&2
    started=$SECONDS
    status=0
    run_client "$client" </dev/null >"$tmp/$client.out" 2>&1 || status=$?
    took=$((SECONDS - started))s
    # Colours and other escapes out, for matching and the excerpt.
    sed -E 's/\x1b\[[0-9;]*[A-Za-z]//g' "$tmp/$client.out" >"$tmp/$client.txt"
    if grep -qF -- "$title" "$tmp/$client.txt"; then
        rows+=("$client|$version|pass|$took")
    elif [[ $status -eq 124 || $status -eq 137 ]]; then
        failed=1
        hint=
        # Its default model, when busy, can also go silent without saying so.
        if [[ $client == codex ]] && grep -qi 'at capacity' "$tmp/$client.txt"; then
            hint=", the model at capacity: try MCP_CLIENTS_CODEX_MODEL"
        elif [[ $client == codex && -z ${MCP_CLIENTS_CODEX_MODEL:-} ]]; then
            hint=" (the default model may be busy: try MCP_CLIENTS_CODEX_MODEL)"
        fi
        rows+=("$client|$version|fail|timed out after ${timeout_secs}s$hint")
    elif grep -qiE 'not logged in|log in to|login required|authentication|api key|unauthori[sz]ed' "$tmp/$client.txt"; then
        rows+=("$client|$version|skip|not signed in to a model: $(grep -iE -m1 'not logged in|log in to|login required|authentication|api key|unauthori[sz]ed' "$tmp/$client.txt" | cut -c1-80)")
    else
        failed=1
        rows+=("$client|$version|fail|exit $status, $took: $(tail -3 "$tmp/$client.txt" | tr '\n' ' ' | cut -c1-120)")
    fi
done

echo
printf '%-10s %-28s %-5s %s\n' client version result detail
for row in "${rows[@]}"; do
    IFS='|' read -r client version result detail <<<"$row"
    printf '%-10s %-28s %-5s %s\n' "$client" "$version" "$result" "$detail"
done
exit "$failed"
