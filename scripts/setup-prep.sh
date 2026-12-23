#!/bin/bash
cd /home/user/rustgres && ulimit -v 4000000 && cargo build 2>&1 | tail -1
pkill -x rustgres; sleep 0.5
cd /home/user/rustgres && nohup ./target/debug/rustgres 5433 > /tmp/rustgres.log 2>&1 &
sleep 1
psql -q "host=127.0.0.1 port=5433 dbname=test" -c "CREATE TABLE IF NOT EXISTS ptest (id int, name text);" > /dev/null 2>&1
cat > /home/user/prep.sql << "EOF"
PREPARE ins (int, text) AS INSERT INTO ptest VALUES ($1, $2);
EXECUTE ins (1, 'alice');
EXECUTE ins (2, 'bob');
PREPARE get (int) AS SELECT name FROM ptest WHERE id = $1;
EXECUTE get (1);
EXECUTE get (2);
EXECUTE get (99);
DEALLOCATE ALL;
EOF
timeout 60 psql -q "host=127.0.0.1 port=5433 dbname=test" -f /home/user/prep.sql > /home/user/prep.out 2>&1; echo "PREPARE_EXIT:$?" >> /home/user/prep.out
echo SETUP_DONE
