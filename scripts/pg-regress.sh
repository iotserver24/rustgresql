#!/bin/bash
# Run PostgreSQL 18's own regression SQL against rustgres, reporting how many
# test groups execute without a statement error.
#
# This is a compatibility SCOREBOARD, not a pass/fail gate: the official
# expected output depends on PostgreSQL internals we do not implement, so a
# group counts as "clean" when no statement in it raises an error.
#
# usage: bash scripts/pg-regress.sh [pattern]
set -u
SQLDIR=/home/user/postgresql-18.0/src/test/regress/sql
PORT=5433
CONN="host=127.0.0.1 port=$PORT dbname=regress"
PATTERN="${1:-}"

pkill -x rustgres >/dev/null 2>&1
sleep 0.5
psql -X -q "$CONN" -c "SELECT 1" >/dev/null 2>&1
cd /home/user/rustgres
setsid nohup ./target/release/rustgres $PORT > /tmp/regress-server.log 2>&1 < /dev/null &
for i in $(seq 1 20); do
  psql -X -q "$CONN" -c "SELECT 1" >/dev/null 2>&1 && break
  sleep 0.5
done

CLEAN=0; ERRORS=0; TOTAL=0
: > /home/user/regress-fails.txt
for f in "$SQLDIR"/*.sql; do
  name=$(basename "$f" .sql)
  if [ -n "$PATTERN" ] && [[ "$name" != *"$PATTERN"* ]]; then continue; fi
  TOTAL=$((TOTAL+1))
  # Each group starts from an empty schema so a failure cannot cascade.
  psql -X -q "$CONN" -c "SELECT 'DROP TABLE IF EXISTS \"'||tablename||'\" CASCADE;' FROM pg_tables WHERE schemaname='public';" 2>/dev/null \
    | grep '^DROP' | while read -r d; do psql -X -q "$CONN" -c "$d" >/dev/null 2>&1; done
  out=$(timeout 25 psql -X -q "$CONN" -v ON_ERROR_STOP=0 -f "$f" 2>&1)
  rc=$?
  nerr=$(printf '%s\n' "$out" | grep -c '^ERROR\|^psql:.*ERROR')
  if [ $rc -eq 124 ]; then
    ERRORS=$((ERRORS+1))
    echo "TIMEOUT $name" >> /home/user/regress-fails.txt
  elif [ "$nerr" -eq 0 ]; then
    CLEAN=$((CLEAN+1))
  else
    ERRORS=$((ERRORS+1))
    first=$(printf '%s\n' "$out" | grep -m1 'ERROR')
    echo "ERR($nerr) $name :: ${first:0:120}" >> /home/user/regress-fails.txt
  fi
done
echo "REGRESS_CLEAN=$CLEAN ERRORS=$ERRORS TOTAL=$TOTAL"
echo REGRESS_DONE
