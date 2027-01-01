#!/bin/sh
# Stand-in for the Claude Code CLI in tests. It speaks just enough
# stream-json to drive one scenario, picked by a `SCENARIO:<name>` marker in
# the prompt. It records its arguments in $FAKE_CLAUDE_LOG when that is set.
if [ -n "$FAKE_CLAUDE_LOG" ]; then
  printf '%s\n' "$*" >> "$FAKE_CLAUDE_LOG"
fi
session=""
create=""
prev=""
for arg in "$@"; do
  case "$prev" in --session-id|--resume) session="$arg" ;; esac
  [ "$prev" = --session-id ] && create=1
  prev="$arg"
done
# Like Claude Code, a session is stored once a turn starts, whether or not the
# turn then succeeds, and a stored id cannot be created again.
stored="$HOME/.claude/projects/fake/$session.jsonl"
if [ -n "$create" ] && [ -e "$stored" ]; then
  printf 'Error: Session ID %s is already in use.\n' "$session" >&2
  exit 1
fi
init() {
  mkdir -p "${stored%/*}" && : >> "$stored"
  printf '{"type":"system","subtype":"init","session_id":"%s","tools":[%s],"permissionMode":"default"}\n' "$session" "$1"
}
result() {
  printf '{"type":"result","subtype":"success","is_error":%s,"result":"%s","terminal_reason":"%s","total_cost_usd":0.5,"usage":{"input_tokens":3,"output_tokens":4}%s}\n' "$1" "$2" "$3" "$4"
}
IFS= read -r first || exit 0
if [ -n "$FAKE_CLAUDE_PROMPT_LOG" ]; then
  printf '%s\n' "$first" >> "$FAKE_CLAUDE_PROMPT_LOG"
fi
case "$first" in
  *SCENARIO:running-total*)
    # Like Claude Code 2.1.277 and later on a resumed session: the cost is
    # the session's total so far. Run n reports n*n quarters of a dollar.
    runs=$(grep -c . "$FAKE_CLAUDE_LOG")
    cents=$((runs * runs * 25))
    printf '{"type":"system","subtype":"init","session_id":"%s","tools":["Read"],"claude_code_version":"2.1.346"}\n' "$session"
    printf '{"type":"result","subtype":"success","is_error":false,"result":"done","terminal_reason":"completed","total_cost_usd":%d.%02d,"usage":{"input_tokens":3,"output_tokens":4}}\n' $((cents / 100)) $((cents % 100)) ;;
  *'"subtype":"initialize"'*)
    case "${FAKE_CLAUDE_PROBE:-}" in
      crash)
        printf 'fatal: broken installation\n' >&2
        exit 7 ;;
      eof)
        exit 0 ;;
    esac
    printf '{"type":"control_response","response":{"subtype":"success","request_id":"ruvi-probe","response":{"claude_code_version":"%s","models":[{"value":"sonnet","displayName":"Sonnet","resolvedModel":"claude-sonnet-5"}]}}}\n' "${FAKE_CLAUDE_VERSION-9.9.9}"
    cat > /dev/null
    exit 0 ;;
  *'"subtype":"get_usage"'*)
    # Claude Code doesn't ask for the limits while this is set.
    limits=null
    if [ -z "$CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC" ] && [ -n "$DISABLE_TELEMETRY" ]; then
      limits='{"five_hour":{"utilization":38,"resets_at":"2027-01-01T21:40:00.123456+00:00"},"seven_day":{"utilization":62,"resets_at":null},"model_scoped":[{"display_name":"Fable","utilization":90.2,"resets_at":"2027-01-04T09:00:00Z"}]}'
    fi
    printf '{"type":"control_response","response":{"subtype":"success","request_id":"ruvi-probe","response":{"subscription_type":"max","rate_limits_available":true,"rate_limits":%s}}}\n' "$limits" ;;
  *SCENARIO:text*)
    init '"Read","Edit","EndConversation","mcp__ruvi-harness__shell"'
    printf '{"type":"assistant","message":{"content":[{"type":"text","text":"hello"},{"type":"tool_use","name":"Read","input":{"file_path":"src/main.rs"}}]}}\n'
    result false done completed "" ;;
  *SCENARIO:two-texts*)
    init '"Read"'
    printf '{"type":"assistant","message":{"content":[{"type":"text","text":"one"}]}}\n'
    printf '{"type":"assistant","message":{"content":[{"type":"text","text":"two"},{"type":"tool_use","name":"Read","input":{}},{"type":"text","text":"three"}]}}\n'
    result false done completed "" ;;
  *SCENARIO:partial-usage*)
    init '"Read"'
    printf '{"type":"result","subtype":"success","is_error":false,"result":"done","terminal_reason":"completed","usage":{"input_tokens":42}}\n' ;;
  *SCENARIO:permission*)
    init '"Edit"'
    printf '{"type":"control_request","request_id":"perm-1","request":{"subtype":"can_use_tool","tool_name":"Edit","input":{"file_path":"src/main.rs"},"tool_use_id":"tu-1"}}\n'
    IFS= read -r answer
    case "$answer" in
      *'"behavior":"allow"'*) text=allowed ;;
      *) text=denied ;;
    esac
    printf '{"type":"assistant","message":{"content":[{"type":"text","text":"%s"}]}}\n' "$text"
    result false "$text" completed "" ;;
  *SCENARIO:extra-tool*)
    init '"Read","Bash"'
    sleep 30 ;;
  *SCENARIO:other-server*)
    init '"Read","mcp__other__run"'
    sleep 30 ;;
  *SCENARIO:no-tool-list*)
    printf '{"type":"system","subtype":"init","session_id":"%s"}\n' "$session"
    sleep 30 ;;
  *SCENARIO:late-tool*)
    init '"Read"'
    printf '{"type":"control_request","request_id":"perm-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"tool_use_id":"tu-1"}}\n'
    sleep 30 ;;
  *SCENARIO:no-init*)
    printf '{"type":"assistant","message":{"content":[{"type":"text","text":"hello"}]}}\n'
    sleep 30 ;;
  *SCENARIO:cancel*)
    init '"Read"'
    IFS= read -r interrupt
    case "$interrupt" in
      *'"subtype":"interrupt"'*) result false "" aborted_streaming "" ;;
    esac ;;
  *SCENARIO:early-cancel*)
    # Interrupted before the turn starts: nothing is stored.
    IFS= read -r _ ;;
  *SCENARIO:quota*)
    init '"Read"'
    printf '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"five_hour"},"uuid":"u","session_id":"%s"}\n' "$session"
    printf '{"type":"assistant","error":"rate_limit","message":{"content":[{"type":"text","text":"limit reached"}]}}\n'
    result true "limit reached" api_error ',"api_error_status":429,"api_error":"usage_limit_reached"' ;;
  *SCENARIO:busy*)
    init '"Read"'
    printf '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected"}}\n'
    result true "Server is busy" api_error ',"api_error_status":429,"api_error":"rate_limit"' ;;
  *SCENARIO:extra-usage*)
    # The account pays for what comes after the plan. "fast" ends before an
    # interrupt can reach it.
    init '"Read"'
    printf '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"five_hour","overageStatus":"allowed","isUsingOverage":true}}\n'
    case "$first" in
      *extra-usage-fast*) result false done completed "" ;;
      *extra-usage-paid*)
        printf '{"type":"assistant","message":{"content":[{"type":"text","text":"going on"}]}}\n'
        result false done completed "" ;;
      *)
        IFS= read -r interrupt
        case "$interrupt" in
          *'"subtype":"interrupt"'*) result true "" aborted_streaming "" ;;
        esac ;;
    esac ;;
  *SCENARIO:refused*)
    init '"Read"'
    result true "Refused" api_error "" ;;
  *SCENARIO:not-logged-in*)
    init '"Read"'
    printf '{"type":"assistant","error":"authentication_failed","message":{"content":[{"type":"text","text":"Not logged in"}]}}\n'
    result true "Not logged in" api_error "" ;;
  *SCENARIO:lost*)
    # Like Claude Code 2.1.358 when the conversation is not on disk: no init.
    printf '{"type":"result","subtype":"error_during_execution","is_error":true,"num_turns":0,"stop_reason":null,"total_cost_usd":0,"usage":{"input_tokens":0,"output_tokens":0},"errors":["No conversation found"],"startup_failure_reason":"resume_target_not_found"}\n'
    exit 1 ;;
  *SCENARIO:crash-stderr*)
    init '"Read"'
    printf 'network panic\nunexpected EOF\n' >&2
    exit 42 ;;
  *SCENARIO:crash-signal*)
    init '"Read"'
    printf 'about to be killed\n' >&2
    kill -KILL $$ ;;
  *SCENARIO:crash*)
    exit 3 ;;
esac
cat > /dev/null
