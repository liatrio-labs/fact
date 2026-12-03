#!/bin/sh
set -eu

name="${1:-world}"
printf 'Hello, %s!\n' "$name"
