/* Drops and recreates the THROW-AWAY test database $(DbName). Refuses to touch the real one. */
IF N'$(DbName)' = N'Trading' THROW 50000, 'Refusing to drop the real Trading database. Use a test name such as TradingTest.', 1;
IF DB_ID(N'$(DbName)') IS NOT NULL
BEGIN
    ALTER DATABASE [$(DbName)] SET SINGLE_USER WITH ROLLBACK IMMEDIATE;
    DROP DATABASE [$(DbName)];
END;
CREATE DATABASE [$(DbName)] COLLATE Latin1_General_100_CI_AS_SC;
ALTER DATABASE [$(DbName)] SET RECOVERY FULL;
ALTER DATABASE [$(DbName)] SET READ_COMMITTED_SNAPSHOT ON WITH ROLLBACK IMMEDIATE;
ALTER DATABASE [$(DbName)] SET ALLOW_SNAPSHOT_ISOLATION ON;
ALTER DATABASE [$(DbName)] SET PAGE_VERIFY CHECKSUM;
