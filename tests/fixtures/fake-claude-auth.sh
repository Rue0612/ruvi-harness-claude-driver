#!/bin/sh
# Stand-in for `claude auth` in tests. The login is the file `login` in
# $CLAUDE_CONFIG_DIR. With `fail` there, signing in fails.
login="$CLAUDE_CONFIG_DIR/login"
case "$*" in
  "auth status --json")
    if [ ! -f "$login" ]; then
      printf '{"loggedIn":false,"loginExpiresAt":null}\n'
      exit 1
    fi
    printf '{"loggedIn":true,"email":"someone@example.com","subscriptionType":"max","loginExpiresAt":"2027-01-01T00:00:00Z","secret":"x"}\n' ;;
  "auth login --claudeai")
    printf 'visit https://example.com/manual\n'
    "$BROWSER" 'https://example.com/sign-in?a=b&c=d' || exit 3
    if [ -f "$CLAUDE_CONFIG_DIR/fail" ]; then
      printf 'the page was closed\n' >&2
      exit 1
    fi
    # The user takes a moment in the browser.
    sleep 0.3
    : > "$login" ;;
  "auth logout") rm -f "$login" ;;
  *) exit 9 ;;
esac
