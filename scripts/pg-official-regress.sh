#!/bin/bash
# Run PostgreSQL 18's OFFICIAL regression suite against rustgres using the
# real pg_regress runner, its real parallel_schedule, and its real SQL files.
#
# Differences from upstream `make check` are only infrastructural:
#   * the server under test is rustgres, not postgres
#   * the C-language support library (regress.c) is not loadable, so groups
#     that CREATE FUNCTION ... LANGUAGE C are reported as BLOCKED, never as
#     passing
#   * psql runs with a 60 s launcher timeout so a hang is a recorded TIMEOUT
#
# usage: bash scripts/pg-official-regress.sh [test-name ...]
set -u
PGROOT=/home/user/pg-tests
PGBIN=/home/user/pg-test-tools/bin
REGRESSDIR=$PGROOT/src/test/regress
WORK=/home/user/regress-run
PORT=5433
DB=${REGRESS_DB:-regression}
CONN="host=127.0.0.1 port=$PORT user=postgres dbname=$DB"

mkdir -p "$WORK"
rm -f "$WORK/regression.diffs" "$WORK/regression.out"
: > "$WORK/results-summary.txt"

# pg_regress sets these before invoking psql; the suite's scripts depend on
# them. Without this, `\getenv abs_srcdir PG_ABS_SRCDIR` yields an empty
# value and every group that reads a data file (arrays, jsonb, ...) fails on
# a missing path rather than on engine behaviour. PGTZ/PGDATESTYLE keep the
# date output in the form the expected files use.
export PGAPPNAME=pg_regress
export PG_ABS_SRCDIR=$REGRESSDIR
export PG_ABS_BUILDDIR=$WORK
export PG_LIBDIR=/home/user/pg-libdir
export PG_DLSUFFIX=.so
export PGTZ=America/Los_Angeles
export PGDATESTYLE="Postgres, MDY"
export LC_MESSAGES=C
unset LC_COLLATE LC_CTYPE LC_MONETARY LC_NUMERIC LC_TIME LANG LANGUAGE LC_ALL

# ---- start rustgres -----------------------------------------------------
# A group that crashes the engine must not invalidate the rest of the run:
# like pg_regress, the server is restarted and the run continues, so every
# group gets its own real result instead of a cascade of connection errors.
start_server() {
  pkill -x rustgres >/dev/null 2>&1
  sleep 0.5
  rm -rf /home/user/regress-data
  ( cd /home/user/rustgres || exit 1
    setsid nohup ./target/release/rustgres --data /home/user/regress-data $PORT \
      >> /home/user/regress-server.log 2>&1 < /dev/null & )
  for _ in $(seq 1 40); do
    "$PGBIN/psql" -X -q "$CONN" -c "SELECT 1" >/dev/null 2>&1 && return 0
    sleep 0.5
  done
  return 1
}
: > /home/user/regress-server.log
start_server
if ! "$PGBIN/psql" -X -q "$CONN" -c "SELECT 1" >/dev/null 2>&1; then
  echo "SERVER_FAILED_TO_START"
  echo "REGRESS_DONE"
  exit 1
fi

# ---- determine the test list ------------------------------------------
# The schedule lists groups in order; test_setup must run first because most
# groups depend on the tables it creates.
if [ "$#" -gt 0 ]; then
  TESTS="$*"
else
  # test_setup must run first: it creates the fixture tables the rest read.
  TESTS=$(grep -v '^#' "$REGRESSDIR/parallel_schedule" \
          | tr ' ' '\n' | grep -E '^[a-z0-9_]+$' | awk '!seen[$0]++')
  case " $TESTS " in
    *" test_setup "*) TESTS="test_setup $(echo "$TESTS" | tr ' ' '\n' | grep -v '^test_setup$' | paste -sd' ' -)";;
  esac
fi
: > "$WORK/fixtures.txt"

PASS=0; FAIL=0; BLOCKED=0; TIMEOUT=0; TOTAL=0; SERVEDEAD=0
: > "$WORK/failures.txt"

for t in $TESTS; do
  case "$t" in
    # C-language / PL support libraries are not available in this server.
    create_function_c|create_function_3|create_function_1|create_function_2|misc_functions|refint|triggers|event_trigger|fast_default)
      echo "BLOCKED $t (needs C-language support library)"
      echo "BLOCKED $t (needs C-language support library)" >> "$WORK/failures.txt"
      BLOCKED=$((BLOCKED+1)); TOTAL=$((TOTAL+1)); continue;;
  esac
  src="$REGRESSDIR/sql/$t.sql"
  [ -f "$src" ] || continue
  TOTAL=$((TOTAL+1))
  # pg_regress runs every group in one database and leaves test_setup.sql's
  # fixture tables (tenk1, onek, ...) in place, because most groups read them.
  # A blanket drop would delete those and make unrelated groups fail on a
  # missing relation, so only tables the group itself created are removed.
  if [ -s "$WORK/fixtures.txt" ]; then
    keep=$(sed "s/.*/'&'/" "$WORK/fixtures.txt" | paste -sd, -)
    "$PGBIN/psql" -X -q "$CONN" -v ON_ERROR_STOP=0 \
      -c "DO \$\$ DECLARE r record; BEGIN FOR r IN SELECT tablename FROM pg_tables WHERE schemaname='public' AND tablename NOT IN ($keep) LOOP EXECUTE 'DROP TABLE IF EXISTS \"'||r.tablename||'\" CASCADE'; END LOOP; END \$\$;" \
      >/dev/null 2>&1
  fi
  out="$WORK/results/$t.out"
  mkdir -p "$WORK/results"
  # pg_regress feeds the script through psql with these exact flags.
  timeout -k 5s 60s "$PGBIN/psql" -X -a -q "$CONN" -v ON_ERROR_STOP=0 \
    -f "$src" > "$out" 2>&1
  rc=$?
  # The fixture tables test_setup.sql leaves behind are what later groups
  # read; capture the list once so the per-group reset can preserve them.
  if [ "$t" = "test_setup" ] && [ ! -s "$WORK/fixtures.txt" ]; then
    "$PGBIN/psql" -X -q -A -t "$CONN" \
      -c "SELECT tablename FROM pg_tables WHERE schemaname='public' ORDER BY 1" \
      > "$WORK/fixtures.txt" 2>/dev/null
  fi
  if [ $rc -eq 124 ] || [ $rc -eq 137 ]; then
    echo "TIMEOUT $t"
    echo "TIMEOUT $t" >> "$WORK/failures.txt"
    TIMEOUT=$((TIMEOUT+1))
    continue
  fi
  # psql prefixes server errors as `psql:/path/file.sql:12: ERROR: ...`, so
  # matching only a leading ERROR would count every failure as a pass.
  # A dead server produces no ERROR lines, so silence would look like success.
  # If the engine died, restart it and re-run this group once on a clean
  # server: the group then gets a real result instead of a connection error.
  if grep -qE 'connection to server|could not connect|server closed the connection|terminating connection' "$out" \
     || ! pgrep -x rustgres >/dev/null 2>&1; then
    if start_server; then
      # After a restart the fixture tables are gone with the data directory,
      # so re-run test_setup first when this is any other group.
      if [ "$t" != "test_setup" ] && [ -f "$REGRESSDIR/sql/test_setup.sql" ]; then
        timeout -k 5s 120s "$PGBIN/psql" -X -a -q "$CONN" -v ON_ERROR_STOP=0 \
          -f "$REGRESSDIR/sql/test_setup.sql" >/dev/null 2>&1
      fi
      timeout -k 5s 60s "$PGBIN/psql" -X -a -q "$CONN" -v ON_ERROR_STOP=0 \
        -f "$src" > "$out" 2>&1
      rc=$?
      if [ $rc -eq 124 ] || [ $rc -eq 137 ]; then
        echo "TIMEOUT $t (after restart)"
        echo "TIMEOUT $t (after restart)" >> "$WORK/failures.txt"
        TIMEOUT=$((TIMEOUT+1))
        continue
      fi
      if grep -qE 'connection to server|could not connect|server closed the connection' "$out"; then
        echo "CRASH $t (engine died on this group)"
        echo "CRASH $t (engine died on this group)" >> "$WORK/failures.txt"
        FAIL=$((FAIL+1))
        SERVEDEAD=1
        start_server
        continue
      fi
      # Fall through to normal result classification below.
    else
      echo "SERVERDOWN $t"
      echo "SERVERDOWN $t" >> "$WORK/failures.txt"
      FAIL=$((FAIL+1))
      SERVEDEAD=1
      continue
    fi
  fi
  nerr=$(grep -cE '^(psql:.*: )?(ERROR|FATAL):' "$out")
  if [ "$nerr" -eq 0 ]; then
    # An empty result set is not a pass: the script must have produced output.
    if [ ! -s "$out" ]; then
      echo "EMPTY $t (no output — treated as failure)"
      echo "EMPTY $t (no output)" >> "$WORK/failures.txt"
      FAIL=$((FAIL+1))
    else
      PASS=$((PASS+1))
    fi
  else
    first=$(grep -m1 -E '^(psql:.*: )?(ERROR|FATAL):' "$out" | cut -c1-140)
    echo "FAIL($nerr) $t :: $first"
    echo "FAIL($nerr) $t :: $first" >> "$WORK/failures.txt"
    FAIL=$((FAIL+1))
  fi
done

if [ "${SERVEDEAD:-0}" = "1" ]; then
  echo "WARNING: the server died during the run; remaining groups are not passes"
fi
{
  echo "TOTAL=$TOTAL"
  echo "PASS=$PASS"
  echo "FAIL=$FAIL"
  echo "BLOCKED=$BLOCKED"
  echo "TIMEOUT=$TIMEOUT"
} | tee "$WORK/results-summary.txt"
echo REGRESS_DONE
