#!/bin/sh
# Stand-in for `claude auth` in tests. The login is the file `login` in
# $CLAUDE_CONFIG_DIR. Flag files in $CLAUDE_CONFIG_DIR control error paths:
#   fail             - `auth login` fails with stderr after opening browser
#   fail-logout      - `auth logout` fails with stderr and exit 1
#   sticky-login     - `auth logout` exits 0 without removing `login`
#   no-browser       - `auth login` prints manual URL without calling $BROWSER
#   hang             - `auth login` sleeps without printing a URL or calling $BROWSER
#   hang-after-open  - `auth login` calls $BROWSER, then sleeps
login="$CLAUDE_CONFIG_DIR/login"
case "$*" in
  "auth status --json")
    if [ ! -f "$login" ]; then
      printf '{"loggedIn":false,"loginExpiresAt":null}\n'
      exit 1
    fi
    printf '{"loggedIn":true,"email":"someone@example.com","subscriptionType":"max","loginExpiresAt":"2027-01-01T00:00:00Z","secret":"x"}\n' ;;
  "auth login --claudeai")
    if [ -f "$CLAUDE_CONFIG_DIR/hang" ]; then
      printf '%s\n' "$$" > "$CLAUDE_CONFIG_DIR/child.pid"
      exec sleep 60
    fi
    printf 'visit https://example.com/manual\n'
    if [ ! -f "$CLAUDE_CONFIG_DIR/no-browser" ]; then
      "$BROWSER" 'https://example.com/sign-in?a=b&c=d' || exit 3
    fi
    if [ -f "$CLAUDE_CONFIG_DIR/hang-after-open" ]; then
      printf '%s\n' "$$" > "$CLAUDE_CONFIG_DIR/child.pid"
      exec sleep 60
    fi
    if [ -f "$CLAUDE_CONFIG_DIR/fail" ]; then
      printf 'the page was closed\n' >&2
      exit 1
    fi
    # The user takes a moment in the browser.
    sleep 0.3
    : > "$login" ;;
  "auth logout")
    if [ -f "$CLAUDE_CONFIG_DIR/fail-logout" ]; then
      printf 'keychain is locked\n' >&2
      exit 1
    fi
    if [ ! -f "$CLAUDE_CONFIG_DIR/sticky-login" ]; then
      rm -f "$login"
    fi ;;
  *) exit 9 ;;
esac
