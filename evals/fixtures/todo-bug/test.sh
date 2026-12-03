#!/bin/sh
set -eu

got_basic="$(sh slug.sh "Hello World")"
if [ "$got_basic" != "hello-world" ]; then
  echo "expected hello-world, got $got_basic" >&2
  exit 1
fi

got_trim="$(sh slug.sh "  Hello, World!  ")"
if [ "$got_trim" != "hello-world" ]; then
  echo "expected hello-world, got '$got_trim'" >&2
  exit 1
fi
