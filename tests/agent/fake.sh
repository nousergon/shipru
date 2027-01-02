#!/bin/sh
# Speaks just enough of the Agent Client Protocol. $ACT is what it does when prompted, and $SAY its answer.
reply() { printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$1"; }
update() { printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":%s}}\n' "$1"; }

exec 3>&1

while read -r line; do
  id=$(printf '%s' "$line" | sed -n -e 's/.*"id":\("[^"]*"\).*/\1/p' -e 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case $line in
  *'"method":"initialize"'*)
    reply '"result":{"protocolVersion":1,"agentInfo":{"name":"fake","version":"1.0"}}' ;;
  *'"method":"session/new"'*)
    [ -z "$REFUSE" ] || { reply '"error":{"code":-32000,"message":"Sign in first"}'; continue; }
    reply '"result":{"sessionId":"s","configOptions":'"${CONFIG_OPTIONS:-[]}"'}' ;;
  *'"method":"session/set_mode"'*)
    case $line in
      *'"modeId":"edit"'*) mode=edit ;;
      *'"modeId":"read-only"'*) mode=read-only ;;
      *) reply '"error":{"code":-32602,"message":"Unknown mode"}'; continue ;;
    esac
    reply '"result":{}' ;;
  *'"method":"session/prompt"'*)
    [ -z "$UNPAID" ] || { reply "\"error\":$UNPAID"; continue; }
    printf '%s' "$line" > "$HOME/prompt"
    # Most tests exercise something else. Give those drafts a complete handover.
    report='Consumers: no changed interface because only test data changed'
    case $line in *'Acceptance 1:'*) report="Acceptance 1: fixture check passed\n$report" ;; esac
    case $line in
      *'For a draft, include'*) eval "$ACT" >&2; [ -n "$CUSTOM" ] || SAY="$report\n$SAY" ;;
      *'The draft lacks these handover lines:'*) if [ -n "$CUSTOM" ]; then eval "$ACT" >&2; else SAY=$report; fi ;;
      *) eval "$ACT" >&2 ;;
    esac
    update '{"sessionUpdate":"usage_update","used":10,"size":100,"cost":{"amount":0.25,"currency":"USD"}}'
    update "{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"$SAY\"}}"
    reply '"result":{"stopReason":"end_turn","usage":{"inputTokens":10,"cachedReadTokens":80,"outputTokens":10,"totalTokens":100}}' ;;
  esac
done
