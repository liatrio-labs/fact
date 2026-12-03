#!/bin/sh
set -eu

# Bug: leading/trailing dashes are not stripped from the slug.
printf '%s\n' "$1" | tr '[:upper:]' '[:lower:]' | sed 's/[^a-z0-9]/-/g; s/--*/-/g'
