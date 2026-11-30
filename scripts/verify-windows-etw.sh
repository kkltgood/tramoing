#!/usr/bin/env bash
set -euo pipefail

test_name=etw::tests::native_realtime_session_restarts_after_control_overwrites_properties
test_output=$(mktemp)
trap 'rm -f "$test_output"' EXIT

cargo test --locked -p tm-windows --lib "$@" "$test_name" -- --exact --ignored --format pretty --color never | tee "$test_output"
# libtest also exits successfully when an exact filter matches zero tests.
if ! grep -Fq "test $test_name ... ok" "$test_output"; then
  echo "Expected the native ETW test to pass: $test_name" >&2
  exit 1
fi
