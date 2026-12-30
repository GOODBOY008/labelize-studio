#!/bin/sh
if [ "$1" = run ] && grep -q render_job_v2 "$3"; then exit 42; fi
exec "$(dirname "$0")/engine" "$@"
