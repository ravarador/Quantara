#!/usr/bin/env bash
# Recreates the throw-away test database inside the SQL Server container, applies every migration and runs T001-T008,
# plus the backup scripts in ../ops. T006 needs SQL Server Agent running in the container:
#   docker exec -u 0 mssql-bp /opt/mssql/bin/mssql-conf set sqlagent.enabled true && docker restart mssql-bp
# Usage: MSSQL_SA_PASSWORD=... bash tests/run_db_tests.sh [container]   (default container: mssql-bp)
# On Windows, run_db_tests.ps1 runs the database-level suites (T001 to T004, T007 and T008) against TradingTest, and never
# T005 or T006, which change Agent jobs, the backup certificate and sa (Doc 13, 13.4).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"; DB_DIR="$(dirname "$HERE")"
CTR="${1:-mssql-bp}"; DB=TradingTest
SQL=(/opt/mssql-tools18/bin/sqlcmd -S localhost -U sa -P "${MSSQL_SA_PASSWORD:?set MSSQL_SA_PASSWORD}" -C -b -I)
docker exec "$CTR" mkdir -p /tmp/bpdb /var/opt/mssql/backup
for f in "$HERE"/00_recreate_test_db.sql "$DB_DIR"/V[0-9][0-9][0-9]__*.sql "$HERE"/T00*.sql; do docker cp "$f" "$CTR:/tmp/bpdb/$(basename "$f")"; done
docker exec "$CTR" "${SQL[@]}" -v DbName="$DB" -i /tmp/bpdb/00_recreate_test_db.sql
# Every migration, in order, as tradingctl migrate applies them: the suites run on the schema the service runs on.
for f in "$DB_DIR"/V[0-9][0-9][0-9]__*.sql; do echo "applying $(basename "$f")"; docker exec "$CTR" "${SQL[@]}" -d "$DB" -i "/tmp/bpdb/$(basename "$f")"; done
echo "== T001 constraints";   docker exec "$CTR" "${SQL[@]}" -d "$DB" -W -s '|' -i /tmp/bpdb/T001__constraints.sql
echo "== T002 plans, storage"; docker exec "$CTR" "${SQL[@]}" -d "$DB" -W -i /tmp/bpdb/T002__plans_storage.sql
echo "== T004 risk limits";    docker exec "$CTR" "${SQL[@]}" -d "$DB" -W -s '|' -i /tmp/bpdb/T004__risk_limits.sql
echo "== T008 Phase 4 tables (V003)"; docker exec "$CTR" "${SQL[@]}" -d "$DB" -W -s '|' -i /tmp/bpdb/T008__phase4_tables.sql
echo "== T003 backup, restore"; docker exec "$CTR" "${SQL[@]}" -W -v DbName="$DB" BackupDir=/var/opt/mssql/backup/ DataDir=/var/opt/mssql/data/ -i /tmp/bpdb/T003__backup_restore.sql

# ---- Doc 10: backup encryption, key files, restore drill, Agent jobs (needs SQL Server Agent running in the container)
OPS="$DB_DIR/ops"; docker exec "$CTR" mkdir -p /var/opt/mssql/backup/keys /var/opt/mssql/backup/keys_other /var/opt/mssql/backup/t005 /var/opt/mssql/backup/jobs
for f in "$OPS"/*.sql; do docker cp "$f" "$CTR:/tmp/bpdb/$(basename "$f")"; done
# Test-only passwords, generated for this run and never written to a file.
KP="Kp9_$(openssl rand -hex 16)X"; MP="Mp9_$(openssl rand -hex 16)X"
KEYS=(-v KeyDir=/var/opt/mssql/backup/keys/ KeyPassword="$KP")
expect_line() { # expect_line <pattern> <label> <sqlcmd args...>
  local pat="$1" label="$2"; shift 2; local out; out="$(docker exec "$CTR" "${SQL[@]}" -W "$@" 2>&1 || true)"
  if grep -q "$pat" <<<"$out"; then echo "PASS $label"; else echo "FAIL $label"; echo "$out"; exit 1; fi; }
echo "== ops: procedures and backup key"
docker exec "$CTR" "${SQL[@]}" -i /tmp/bpdb/backup_procs.sql
CLEAN_KEYS=(docker exec "$CTR" rm -f /var/opt/mssql/backup/keys/TradingBackupCert.cer /var/opt/mssql/backup/keys/TradingBackupCert.pvk)
"${CLEAN_KEYS[@]}"
docker exec "$CTR" "${SQL[@]}" -W "${KEYS[@]}" -i /tmp/bpdb/backup_key_setup.sql
expect_line "^Msg 51120" "key setup refuses to overwrite existing key files" "${KEYS[@]}" -i /tmp/bpdb/backup_key_setup.sql
expect_line "^PASS the key files match" "key check with the right password" "${KEYS[@]}" -i /tmp/bpdb/backup_key_check.sql
expect_line "^FAIL 15465" "key check with a wrong password" -v KeyDir=/var/opt/mssql/backup/keys/ KeyPassword="Wrong_$KP" -i /tmp/bpdb/backup_key_check.sql
docker exec "$CTR" rm -f /var/opt/mssql/backup/keys_other/TradingBackupCert.cer /var/opt/mssql/backup/keys_other/TradingBackupCert.pvk
docker exec "$CTR" "${SQL[@]}" -Q "IF CERT_ID(N'OtherCert') IS NOT NULL DROP CERTIFICATE OtherCert; CREATE CERTIFICATE OtherCert WITH SUBJECT = N'other', EXPIRY_DATE = '20361231'; BACKUP CERTIFICATE OtherCert TO FILE = N'/var/opt/mssql/backup/keys_other/TradingBackupCert.cer' WITH PRIVATE KEY (FILE = N'/var/opt/mssql/backup/keys_other/TradingBackupCert.pvk', ENCRYPTION BY PASSWORD = N'$KP'); DROP CERTIFICATE OtherCert;"
expect_line "^FAIL the files hold a different certificate" "key check with another certificate's files" -v KeyDir=/var/opt/mssql/backup/keys_other/ KeyPassword="$KP" -i /tmp/bpdb/backup_key_check.sql
echo "== T005 backup encryption, restore drill"
docker exec "$CTR" "${SQL[@]}" -W -s '|' -d master -v DbName="$DB" BackupDir=/var/opt/mssql/backup/t005/ "${KEYS[@]}" -i /tmp/bpdb/T005__backup_encryption.sql | grep -v "^Processed\|percent processed\|successfully processed\|is valid"
"${CLEAN_KEYS[@]}"; docker exec "$CTR" "${SQL[@]}" -W "${KEYS[@]}" -i /tmp/bpdb/backup_key_setup.sql > /dev/null   # export again after T005 re-created the certificate
echo "== T006 Agent jobs, restore drill on a missing file, monitor login"
cleanup_t006() { docker exec "$CTR" "${SQL[@]}" -Q "SET NOCOUNT ON; DECLARE @j SYSNAME; DECLARE c CURSOR LOCAL FAST_FORWARD FOR SELECT name FROM msdb.dbo.sysjobs WHERE name LIKE N'Trading - %'; OPEN c; FETCH NEXT FROM c INTO @j; WHILE @@FETCH_STATUS = 0 BEGIN EXEC msdb.dbo.sp_delete_job @job_name = @j, @delete_unused_schedule = 1; FETCH NEXT FROM c INTO @j; END; CLOSE c; DEALLOCATE c; IF SUSER_ID(N'tst_monitor') IS NOT NULL BEGIN EXEC (N'USE msdb; IF USER_ID(N''tst_monitor'') IS NOT NULL DROP USER tst_monitor;'); EXEC (N'USE master; IF USER_ID(N''tst_monitor'') IS NOT NULL DROP USER tst_monitor;'); DROP LOGIN tst_monitor; END; IF SUSER_ID(N'tst_admin') IS NOT NULL DROP LOGIN tst_admin;" > /dev/null; }
trap cleanup_t006 EXIT
cleanup_t006
docker exec "$CTR" "${SQL[@]}" -Q "CREATE LOGIN tst_monitor WITH PASSWORD = N'$MP', CHECK_POLICY = OFF;"
docker exec "$CTR" "${SQL[@]}" -v ServiceLogin=tst_monitor -i /tmp/bpdb/backup_monitor.sql
docker exec "$CTR" "${SQL[@]}" -W -v DbName="$DB" BackupDir=/var/opt/mssql/backup/jobs/ -i /tmp/bpdb/backup_jobs.sql
OUT_A="$(docker exec "$CTR" "${SQL[@]}" -W -s '|' -d master -v DbName="$DB" -i /tmp/bpdb/T006a__backup_jobs.sql)" || { echo "$OUT_A"; exit 1; }
echo "$OUT_A" | grep -v "started successfully"
DELETED="$(grep -o 'DELETE_ME|.*' <<<"$OUT_A" | cut -d'|' -f2)"; [ -n "$DELETED" ] || { echo "FAIL no log backup to delete"; exit 1; }
echo "deleting $DELETED"; docker exec "$CTR" rm "$DELETED"
docker exec "$CTR" "${SQL[@]}" -W -s '|' -d master -v DbName="$DB" Deleted="$DELETED" -i /tmp/bpdb/T006b__backup_jobs.sql | grep -v "started successfully"
echo "== T006c the jobs still run with sa disabled, as on the PC"
AP="Ap9_$(openssl rand -hex 16)X"   # test-only password for a second sysadmin login, never written to a file
ADMIN=(/opt/mssql-tools18/bin/sqlcmd -S localhost -U tst_admin -P "$AP" -C -b -I)
docker exec "$CTR" "${SQL[@]}" -Q "CREATE LOGIN tst_admin WITH PASSWORD = N'$AP', CHECK_POLICY = OFF; ALTER SERVER ROLE sysadmin ADD MEMBER tst_admin;"
reenable_sa() { docker exec "$CTR" "${ADMIN[@]}" -Q "ALTER LOGIN sa ENABLE;" > /dev/null || echo "WARNING could not enable sa again"; }
trap 'reenable_sa; cleanup_t006' EXIT
docker exec "$CTR" "${ADMIN[@]}" -Q "ALTER LOGIN sa DISABLE;"
docker exec "$CTR" "${ADMIN[@]}" -W -s '|' -d master -v DbName="$DB" -i /tmp/bpdb/T006c__jobs_sa_disabled.sql | grep -v "started successfully"
reenable_sa

echo "== T007 the service login gets app_engine and nothing more (a SQL login stands in for NT SERVICE\\tradingd)"
SP="Sp9_$(openssl rand -hex 16)X"   # test-only password for the stand-in logins, never written to a file
cleanup_t007() { docker exec "$CTR" "${SQL[@]}" -Q "SET NOCOUNT ON; USE [$DB]; IF USER_ID(N'tst_svc') IS NOT NULL DROP USER tst_svc; IF USER_ID(N'tst_svc2') IS NOT NULL DROP USER tst_svc2; USE master; IF SUSER_ID(N'tst_svc') IS NOT NULL DROP LOGIN tst_svc; IF SUSER_ID(N'tst_svc2') IS NOT NULL DROP LOGIN tst_svc2;" > /dev/null; }
trap 'reenable_sa; cleanup_t006; cleanup_t007' EXIT
cleanup_t007
docker exec "$CTR" "${SQL[@]}" -Q "CREATE LOGIN tst_svc WITH PASSWORD = N'$SP', CHECK_POLICY = OFF;"
for run in 1 2; do docker exec "$CTR" "${SQL[@]}" -W -v ServiceLogin=tst_svc DbName="$DB" -i /tmp/bpdb/service_login.sql > /dev/null; done
docker exec "$CTR" "${SQL[@]}" -W -s '|' -d master -v DbName="$DB" ServiceLogin=tst_svc -i /tmp/bpdb/T007__service_login.sql
docker exec "$CTR" "${SQL[@]}" -Q "USE [$DB]; ALTER ROLE db_owner ADD MEMBER tst_svc;"
expect_line "^Msg 51131" "service login script refuses a user in db_owner" -v ServiceLogin=tst_svc DbName="$DB" -i /tmp/bpdb/service_login.sql
docker exec "$CTR" "${SQL[@]}" -Q "USE [$DB]; ALTER ROLE db_owner DROP MEMBER tst_svc; ALTER SERVER ROLE dbcreator ADD MEMBER tst_svc;"
expect_line "^Msg 51130" "service login script refuses a login in a server role" -v ServiceLogin=tst_svc DbName="$DB" -i /tmp/bpdb/service_login.sql
docker exec "$CTR" "${SQL[@]}" -Q "ALTER SERVER ROLE dbcreator DROP MEMBER tst_svc; CREATE LOGIN tst_svc2 WITH PASSWORD = N'$SP', CHECK_POLICY = OFF; USE [$DB]; CREATE USER tst_svc2 WITHOUT LOGIN;"
expect_line "^Msg 51132" "service login script refuses a user that belongs to another login" -v ServiceLogin=tst_svc2 DbName="$DB" -i /tmp/bpdb/service_login.sql
expect_line "^0$" "and leaves that user out of app_engine" -d "$DB" -h -1 -Q "SET NOCOUNT ON; SELECT IS_ROLEMEMBER(N'app_engine', N'tst_svc2');"
