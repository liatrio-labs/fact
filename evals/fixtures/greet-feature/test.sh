#!/bin/sh
set -eu

out="$(sh greet.sh Alice)"
if [ "$out" != "Hello, Alice!" ]; then
  echo "expected 'Hello, Alice!', got '$out'" >&2
  exit 1
fi
