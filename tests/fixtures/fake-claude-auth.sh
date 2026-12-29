#!/bin/sh
# Stand-in for `claude auth` in tests. The login is the file `login` in
# $CLAUDE_CONFIG_DIR. Other files there pick an error path:
#   fail             `auth login` fails after opening the browser
#   fail-logout      `auth logout` fails
#   sticky-login     `auth logout` succeeds but keeps the login
#   paste            `auth login` takes the code `good#state` on its input
#   hang             `auth login` waits without opening the browser
#   hang-after-open  `auth login` opens the browser, then waits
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
    if [ -f "$CLAUDE_CONFIG_DIR/paste" ]; then
      printf '%s\n' "$$" > "$CLAUDE_CONFIG_DIR/child.pid"
      printf "If the browser didn't open, visit:\nhttps://example.com/manual\n"
      printf 'Paste code here if prompted > '
      "$BROWSER" 'https://example.com/sign-in?a=b&c=d' || exit 3
      read -r code || exit 4
      if [ "$code" != 'good#state' ]; then
        printf 'Login failed for %s\n' "$code" >&2
        exit 1
      fi
      : > "$login"
      exit 0
    fi
    printf 'visit https://example.com/manual\n'
    "$BROWSER" 'https://example.com/sign-in?a=b&c=d' || exit 3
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
