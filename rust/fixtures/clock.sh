# The clock the recording runs on, for bin/rust-record and rust/fixtures/replay (sourced): every
# process they start (the app, the seeds, db-reset.sh and db-dump.sh) sees the same moment,
# RUST_RECORD_CLOCK, at the start of the run, and time passes as usual from there. What the app
# reads from the calendar (today's caps, "present" in a résumé's dates, the year in the footer,
# fixed seed timestamps of "this month") is then the same whenever the committed recording is
# replayed. libfaketime does it (LD_PRELOAD; apt install libfaketime), with one offset for the
# whole run, so the processes agree with each other. Postgres and Thruster keep the real time:
# the app writes its own timestamps (Rails and the front door), and the database's own clock only
# stamps Solid Cache's eviction column.
#
#   . rust/fixtures/clock.sh
# shellcheck shell=bash

# The recording in rust/app-cases/http was made on this day; re-record (bin/rust-record) before
# changing it.
RUST_RECORD_CLOCK="${RUST_RECORD_CLOCK:-2026-12-27T06:00:00Z}"

if [ -z "${FAKETIME:-}" ]; then
  faketime_lib=
  for lib in /usr/lib/x86_64-linux-gnu/faketime/libfaketime.so.1 \
    /usr/lib/aarch64-linux-gnu/faketime/libfaketime.so.1 /usr/local/lib/faketime/libfaketime.so.1; do
    [ -f "$lib" ] && faketime_lib="$lib" && break
  done
  if [ -z "$faketime_lib" ]; then
    echo "rust/fixtures/clock.sh: no libfaketime (apt install libfaketime)" >&2
    exit 1
  fi
  pinned=$(date -u -d "$RUST_RECORD_CLOCK" +%s)
  export LD_PRELOAD="$faketime_lib${LD_PRELOAD:+:$LD_PRELOAD}"
  export FAKETIME="$((pinned - $(date -u +%s)))"
  # Timers and timeouts (Tokio, Puma, rust-anything) keep the real monotonic clock.
  export FAKETIME_DONT_FAKE_MONOTONIC=1
  case "$FAKETIME" in -*) ;; *) FAKETIME="+$FAKETIME" ;; esac
  unset faketime_lib lib pinned
fi
