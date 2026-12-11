#!/bin/sh
set -eu

case "$#" in
    0) exec effectcraft-cli info --empty --json ;;
    1) exec effectcraft-cli commands --empty --filter "$1" --schemas --json ;;
    *) printf 'Usage: %s [command-filter]\n' "$0" >&2; exit 2 ;;
esac
