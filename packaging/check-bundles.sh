#!/usr/bin/env bash
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
python3 -B moo/mcp-feature/generate.py "$tmp/mcp-feature.moo" "$tmp/test.moo"
for name in mcp-feature.moo mcp-feature-forwarder.moo; do
    cmp "$tmp/$name" "moo/mcp-feature/$name"
    cmp "moo/mcp-feature/$name" "crates/agent/moo/mcp-feature/$name"
done
cmp moo/familiar-agent/agent_tools.moo crates/agent/moo/familiar-agent/agent_tools.moo
cmp docs/agent-protocol.md crates/agent/moo/agent-protocol.md
