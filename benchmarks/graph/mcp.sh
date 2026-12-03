#!/usr/bin/env bash
# Calls one tool of the FullRepo MCP endpoint and logs {tool,args,responseBytes,ms}.
#   mcp.sh <tool> '<json args>'
# Env: FULLREPO_BENCH_BASE_URL, FULLREPO_BENCH_PAT (default: sourced from $FULLREPO_BENCH_ENV or
#      /Users/ismile/IdeaProjects/FullRepo-bench/server.env), MCP_LOG (default ./mcp-calls.jsonl).
# Prints the tool result text (structuredContent JSON when present) to stdout; exit 1 on tool/HTTP error.
set -euo pipefail
tool="${1:?usage: mcp.sh <tool> '<json args>'}"; args="${2:-{\}}"
ENV_FILE="${FULLREPO_BENCH_ENV:-/Users/ismile/IdeaProjects/FullRepo-bench/server.env}"
if [[ -z "${FULLREPO_BENCH_BASE_URL:-}" || -z "${FULLREPO_BENCH_PAT:-}" ]]; then set -a; . "$ENV_FILE"; set +a; fi
LOG="${MCP_LOG:-$PWD/mcp-calls.jsonl}"
body=$(jq -cn --arg t "$tool" --argjson a "$args" '{jsonrpc:"2.0",id:1,method:"tools/call",params:{name:$t,arguments:$a}}')
tmp=$(mktemp); trap 'rm -f "$tmp"' EXIT
t0=$(python3 -c 'import time;print(time.time())')
code=$(curl -sS -o "$tmp" -w '%{http_code}' -X POST "$FULLREPO_BENCH_BASE_URL/mcp" \
  -H "Authorization: Bearer $FULLREPO_BENCH_PAT" -H 'Content-Type: application/json' -H 'Accept: application/json' -d "$body")
t1=$(python3 -c 'import time;print(time.time())')
bytes=$(wc -c < "$tmp" | tr -d ' ')
ms=$(python3 -c "print(round(($t1-$t0)*1000))")
jq -cn --arg t "$tool" --argjson a "$args" --argjson b "$bytes" --argjson m "$ms" --arg c "$code" \
  '{tool:$t,args:$a,responseBytes:$b,ms:$m,http:$c}' >> "$LOG"
if [[ "$code" != 200 ]]; then cat "$tmp" >&2; exit 1; fi
jq -r 'if .error then ("ERROR: "+(.error|tostring)) else
  (.result | if .structuredContent then (.structuredContent|tojson) else ([.content[]?.text]|join("\n")) end) end' "$tmp"
[[ "$(jq -r '(.error != null) or (.result.isError == true)' "$tmp")" == "false" ]]
