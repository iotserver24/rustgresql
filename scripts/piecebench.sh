#!/bin/bash
cd /home/user
pkill -x rustgres; sleep 0.5
cd rustgres && nohup ./target/release/rustgres 5433 > /tmp/rg.log 2>&1 &
sleep 1
cd /home/user
psql -q 'host=127.0.0.1 port=5433 dbname=test' -c 'DROP TABLE IF EXISTS p;' > /dev/null 2>&1
timed() { st=$(date +%s%N); psql -q "host=127.0.0.1 port=5433 dbname=test" -f $1 > /dev/null 2>&1; en=$(date +%s%N); echo "RG_$1=$(( (en-st)/1000000 ))"; }
timed /tmp/piece_ddl.sql
timed /tmp/piece_ins.sql
timed /tmp/piece_count.sql
timed /tmp/piece_sel.sql
timed /tmp/piece_upd.sql
psql -q 'host=127.0.0.1 port=5434 user=postgres password=bench dbname=fair' -c 'DROP TABLE IF EXISTS p;' > /dev/null 2>&1
timed_pg() { st=$(date +%s%N); psql -q "host=127.0.0.1 port=5434 user=postgres password=bench dbname=fair" -f $1 > /dev/null 2>&1; en=$(date +%s%N); echo "PG18_$1=$(( (en-st)/1000000 ))"; }
timed_pg /tmp/piece_ddl.sql
timed_pg /tmp/piece_ins.sql
timed_pg /tmp/piece_count.sql
timed_pg /tmp/piece_sel.sql
timed_pg /tmp/piece_upd.sql
echo PIECES_DONE
