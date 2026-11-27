/* T002: optimizer use of the indexed view on this edition, and 5-second bar storage per trading day. */
SET NOCOUNT ON;
SELECT CAST(SERVERPROPERTY('Edition') AS VARCHAR(60)) AS Edition, CAST(SERVERPROPERTY('EngineEdition') AS INT) AS EngineEdition,
       CAST(SERVERPROPERTY('ProductVersion') AS VARCHAR(20)) AS Version, CAST(SERVERPROPERTY('ProductUpdateLevel') AS VARCHAR(10)) AS CU,
       (SELECT compatibility_level FROM sys.databases WHERE name = DB_NAME()) AS CompatLevel;
GO
SET SHOWPLAN_TEXT ON;
GO
SELECT Balance FROM trd.vCashBalance WHERE AccountId = '00000000-0000-0000-0002-000000000001' AND Env = 'VIRTUAL' AND Currency = 'USD';
GO
SELECT Balance FROM trd.vCashBalance WITH (NOEXPAND) WHERE AccountId = '00000000-0000-0000-0002-000000000001' AND Env = 'VIRTUAL' AND Currency = 'USD';
GO
SET SHOWPLAN_TEXT OFF;
GO
/* One regular session of 5-second bars for 40 stocks: 6.5 h x 720 bars/h = 4,680 bars each. */
DECLARE @i INT = 3;
WHILE @i <= 40
BEGIN
    INSERT ref.Instrument (InstrumentId, Symbol, PrimaryExchange, Currency)
    VALUES (CONVERT(UNIQUEIDENTIFIER, CONCAT('00000000-0000-0000-0001-', RIGHT(CONCAT('000000000000', @i), 12))), CONCAT('SYM', @i), 'NYSE', 'USD');
    SET @i += 1;
END;
DELETE FROM md.Bar5s;
;WITH n AS (SELECT TOP (4680) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) - 1 AS k FROM sys.all_objects a CROSS JOIN sys.all_objects b)
INSERT md.Bar5s (InstrumentId, BarStartUtc, [Open], High, Low, [Close], Volume, Wap, TradeCount, BidAtClose, AskAtClose, PriceLabel)
SELECT i.InstrumentId, DATEADD(SECOND, 5 * n.k, CAST('2026-11-25T14:30:00' AS DATETIME2(0))),
       p.o, p.o + 0.12, p.o - 0.09, p.o + 0.03, 1200 + (n.k % 97) * 13, p.o + 0.01, 20 + n.k % 31, p.o + 0.02, p.o + 0.04, 'LIVE'
FROM ref.Instrument AS i CROSS JOIN n
CROSS APPLY (SELECT CAST(50 + (ABS(CHECKSUM(i.InstrumentId)) % 400) + (n.k % 300) * 0.01 AS DECIMAL(18,6)) AS o) AS p;
SELECT COUNT(*) AS BarRows, COUNT(DISTINCT InstrumentId) AS Stocks FROM md.Bar5s;
EXEC sp_spaceused 'md.Bar5s';
SELECT i.name AS IndexName, SUM(ps.used_page_count) * 8 / 1024.0 AS UsedMB, SUM(ps.row_count) AS RowsInIndex
FROM sys.dm_db_partition_stats ps JOIN sys.indexes i ON i.object_id = ps.object_id AND i.index_id = ps.index_id
WHERE ps.object_id = OBJECT_ID('md.Bar5s') GROUP BY i.name;
GO
