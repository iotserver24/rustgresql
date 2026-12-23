#!/bin/bash
cd /home/user
pkill -x rustgres; sleep 0.5
cd rustgres && nohup ./target/release/rustgres 5433 > /tmp/rg.log 2>&1 &
sleep 1
cd /home/user
psql -q "host=127.0.0.1 port=5433 dbname=test" -c "DROP TABLE IF EXISTS it;" > /dev/null 2>&1
psql -q "host=127.0.0.1 port=5433 dbname=test" -c "CREATE TABLE it (id int, name text);" > /dev/null 2>&1
python3 - <<'PYEOF' > /tmp/seed.sql
print("INSERT INTO it VALUES " + ", ".join(f"({i}, 'n{i}')" for i in range(1000)) + ";")
PYEOF
psql -q "host=127.0.0.1 port=5433 dbname=test" -f /tmp/seed.sql > /dev/null 2>&1
psql -q "host=127.0.0.1 port=5433 dbname=test" -c "CREATE INDEX it_idx ON it (id);"
# timing: 300 point lookups
st=$(date +%s%N)
python3 - <<'PYEOF' > /tmp/look.sql
for i in range(300):
    print(f"SELECT name FROM it WHERE id = {i * 3 % 1000};")
PYEOF
psql -q "host=127.0.0.1 port=5433 dbname=test" -f /tmp/look.sql > /tmp/look.out 2>&1
en=$(date +%s%N)
echo RG_LOOKUP300_MS=$(( (en-st)/1000000 ))
echo LOOK_DONE
