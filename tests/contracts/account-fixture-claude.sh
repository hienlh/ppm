#!/bin/sh
set -eu
[ "$HOME" = /scratch/home ] || exit 2
[ "$*" = "auth status" ] || exec /tools/claude "$@"
case "${ANTHROPIC_API_KEY:-}" in
fixture-alice) printf '%s\n' '{"loggedIn":true,"email":"alice@example.invalid","authMethod":"api_key"}' ;;
fixture-bob) printf '%s\n' '{"loggedIn":true,"email":"bob@example.invalid","authMethod":"api_key"}' ;;
*) printf '%s\n' '{"loggedIn":false}' ;;
esac
