/* 00__create_database.sql : one-time creation of the Trading database. Never drops anything.
   sqlcmd -S localhost -E -b -i 00__create_database.sql      (run as a sysadmin, e.g. from an elevated prompt)
   Then apply migrations with `tradingctl migrate`, which runs V001... in order. */
IF DB_ID(N'Trading') IS NULL
BEGIN
    CREATE DATABASE Trading COLLATE Latin1_General_100_CI_AS_SC;
    ALTER DATABASE Trading SET RECOVERY FULL;                                   -- needed for 15-minute log backups
    ALTER DATABASE Trading SET READ_COMMITTED_SNAPSHOT ON WITH ROLLBACK IMMEDIATE; -- readers never block the engine
    ALTER DATABASE Trading SET ALLOW_SNAPSHOT_ISOLATION ON;                      -- consistent multi-table reports
    ALTER DATABASE Trading SET PAGE_VERIFY CHECKSUM;
END;
SELECT name, collation_name, recovery_model_desc, is_read_committed_snapshot_on, snapshot_isolation_state_desc, compatibility_level
FROM sys.databases WHERE name = N'Trading';
