#!/bin/bash
cd /home/user/rustgres
ulimit -v 4000000
touch src/*.rs
cargo build --release 2>&1 | grep -E "^error|Finished" | head -2
pkill -x rustgres; sleep 0.5
nohup ./target/release/rustgres 5433 > /tmp/rg.log 2>&1 &
sleep 1
cd /home/user
psql -q "host=127.0.0.1 port=5433 dbname=test" -c "DROP TABLE IF EXISTS it;" > /dev/null 2>&1
psql -q "host=127.0.0.1 port=5433 dbname=test" -c "CREATE TABLE it (id int, name text);" > /dev/null 2>&1
python3 - <<'PYEOF' > /tmp/seed.sql
print("INSERT INTO it VALUES " + ", ".join(f"({i}, 'n{i}')" for i in range(20000)) + ";")
PYEOF
psql -q "host=127.0.0.1 port=5433 dbname=test" -f /tmp/seed.sql > /dev/null 2>&1
psql -q "host=127.0.0.1 port=5433 dbname=test" -c "CREATE INDEX it_idx ON it (id);"
python3 - <<'PYEOF' > /tmp/look.sql
for i in range(300):
    print(f"SELECT name FROM it WHERE id = {i * 60 % 20000};")
PYEOF
st=$(date +%s%N)
psql -q "host=127.0.0.1 port=5433 dbname=test" -f /tmp/look.sql > /tmp/look.out 2>&1
en=$(date +%s%N)
echo RG_LOOKUP300_20K_MS=$(( (en-st)/1000000 ))
echo LOOK2_DONE
