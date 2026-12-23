#!/bin/bash
# Differential compatibility harness: run the SAME case against PostgreSQL
# and rustgres, compare statement outcomes and final table state.
#
# Runs inside the sandbox (no node there): psql only.
# usage: bash scripts/difftest.sh [cases-file]
# env:   PG_CONN (default: sudo -u postgres psql -d difftest)
#        RG_CONN (default: psql "host=127.0.0.1 port=5433 dbname=test")
set -u
CASES="${1:-/home/user/rustgres/scripts/difftest-cases.sql}"
PG="sudo -n -u postgres psql -X -q -A -t -v ON_ERROR_STOP=0 -d difftest"
RG="psql -X -q -A -t -v ON_ERROR_STOP=0 -h 127.0.0.1 -p 5433 -d test"
WORK=$(mktemp -d)

pg() { $PG "$1" 2>&1; }
rg() { $RG -c "$1" 2>&1; }

# Normalise volatile values so a passing case stays passing.
canon() {
  sed -E \
    -e 's/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/<uuid>/gI' \
    -e 's/[0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]+)?([+-][0-9]{2})?/<ts>/g' \
    -e 's/^psql:.*:[0-9]+: (ERROR|WARNING|NOTICE):[^\t]*/\1/' \
    -e 's/^(ERROR|DETAIL|HINT):.*$/\1/' \
    -e 's/[[:space:]]+/ /g'
}

reset_db() {
  local kind=$1
  if [ "$kind" = pg ]; then
    pg "SELECT 'DROP TABLE IF EXISTS \"' || table_name || '\" CASCADE;' FROM information_schema.tables WHERE table_schema='public';" \
      | grep '^DROP' | while read -r d; do pg "$d" >/dev/null; done
    pg "SELECT 'DROP VIEW IF EXISTS \"' || table_name || '\" CASCADE;' FROM information_schema.views WHERE table_schema='public';" \
      | grep '^DROP' | while read -r d; do pg "$d" >/dev/null; done
  else
    # rustgres: catalog-synthesized views are not in information_schema yet,
    # so track our own drops via pg_class (which we synthesize).
    rg "SELECT 'DROP TABLE IF EXISTS \"' || relname || '\";' FROM pg_class WHERE relkind='r';" \
      | grep '^DROP' | while read -r d; do rg "$d" >/dev/null; done
    rg "SELECT 'DROP VIEW IF EXISTS \"' || relname || '\";' FROM pg_class WHERE relkind='v';" \
      | grep '^DROP' | while read -r d; do rg "$d" >/dev/null; done
  fi
}

dump_state() {
  local kind=$1 out=$2
  if [ "$kind" = pg ]; then
    local tables
    tables=$(pg "SELECT table_name FROM information_schema.tables WHERE table_schema='public' ORDER BY table_name;" | grep -v '^$')
    : > "$out"
    for t in $tables; do
      echo "TABLE $t :: $(pg "SELECT * FROM \"$t\";" | canon | tr '\n' ' ')" >> "$out"
    done
  else
    local tables
    tables=$(rg "SELECT relname FROM pg_class WHERE relkind='r' ORDER BY relname;" | grep -v '^$')
    : > "$out"
    for t in $tables; do
      echo "TABLE $t :: $(rg "SELECT * FROM \"$t\";" | canon | tr '\n' ' ')" >> "$out"
    done
  fi
}

# Split cases on lines that are only '---'
csplit -z -f "$WORK/case-" -b '%02d.sql' "$CASES" '/^---$/' '{*}' >/dev/null 2>&1

PASS=0; TOTAL=0; FAILED_CASES=""
for f in "$WORK"/case-*.sql; do
  TOTAL=$((TOTAL+1))
  reset_db pg; reset_db rg

  pg "$(<"$f")" | canon > "$WORK/out.pg" 2>&1
  rg "$(<"$f")" | canon > "$WORK/out.rg" 2>&1
  dump_state pg "$WORK/state.pg"
  dump_state rg "$WORK/state.rg"

  if diff -q "$WORK/out.pg" "$WORK/out.rg" >/dev/null \
     && diff -q "$WORK/state.pg" "$WORK/state.rg" >/dev/null; then
    PASS=$((PASS+1))
  else
    FAILED_CASES="$FAILED_CASES $f"
    echo "=== CASE $(basename "$f") DIFFERS ==="
    head -3 "$f" | sed 's/^/  SQL: /'
    echo "  --- output diff (PG vs RG) ---"
    diff "$WORK/out.pg" "$WORK/out.rg" | head -12 | sed 's/^/  /'
    echo "  --- state diff (PG vs RG) ---"
    diff "$WORK/state.pg" "$WORK/state.rg" | head -12 | sed 's/^/  /'
  fi
done

echo ""
echo "DIFF_RESULT=${PASS}/${TOTAL} match"
echo "DIFF_DONE"
rm -rf "$WORK"
