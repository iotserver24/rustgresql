#!/bin/bash
cd /home/user
pkill -x rustgres; sleep 0.5
cd rustgres && nohup ./target/release/rustgres 5433 > /tmp/rg.log 2>&1 &
sleep 1
cd /home/user
st=$(date +%s%N)
psql -q "host=127.0.0.1 port=5433 dbname=test" -f tiny.sql > /dev/null 2>&1
en=$(date +%s%N)
echo TINY500_MS=$(( (en-st)/1000000 ))
st=$(date +%s%N)
psql -q "host=127.0.0.1 port=5434 user=postgres password=bench dbname=fair" -f tiny.sql > /dev/null 2>&1
en=$(date +%s%N)
echo PG18_TINY500_MS=$(( (en-st)/1000000 ))
echo BENCH_DONE
