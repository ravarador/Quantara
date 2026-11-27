/* T004__risk_limits.sql : the cooling-off on both sides of its boundary, for every limit column (Doc 7).
   For each column: one smallest step looser is refused in Paper and Live unless it waits 15 minutes,
   one step tighter applies at once, and Virtual never waits. Also: the 15-minute edge at 1-second
   resolution, a mixed change, and what a newer change does to a pending raise.
   Times are computed inside each INSERT from the server clock, as the API does. Run on a throw-away database. */
SET NOCOUNT ON;
SET XACT_ABORT OFF;
GO
CREATE SCHEMA t4 AUTHORIZATION dbo;
GO
CREATE TABLE t4.Result (Id INT IDENTITY PRIMARY KEY, Name NVARCHAR(200) NOT NULL, Expected INT NOT NULL, Actual INT NOT NULL, Msg NVARCHAR(2000) NULL);
CREATE TABLE t4.Col (Name SYSNAME PRIMARY KEY, IsFlag BIT NOT NULL);
INSERT t4.Col (Name, IsFlag) VALUES
 (N'RiskPerTradePct', 0), (N'MaxPositionPct', 0), (N'MaxStrategySharePct', 0), (N'MaxOpenPositions', 0), (N'MaxTradesPerDay', 0),
 (N'MaxOrdersPerMinute', 0), (N'MaxDailyLossPct', 0), (N'MaxDrawdownPct', 0), (N'MaxOvernightExposurePct', 0), (N'MaxOrderValueCad', 0),
 (N'MaxHoldingDays', 0), (N'MinPrice', 0), (N'MaxSpreadBps', 0), (N'MaxParticipationPct', 0), (N'EntryCutoffMinutes', 0),
 (N'AllowWeekendHolds', 1), (N'HoldThroughEarnings', 1);
GO
/* Copies the account's effective limits, moves one column by its smallest step, and inserts the result.
   @Dir: LOOSER, TIGHTER or SAME. @Col2/@Dir2 optionally move a second column in the same row. */
CREATE PROCEDURE t4.change @Account UNIQUEIDENTIFIER, @Col SYSNAME, @Dir VARCHAR(7), @EffectiveSec INT = 0,
    @Col2 SYSNAME = NULL, @Dir2 VARCHAR(7) = NULL AS
BEGIN
    SET NOCOUNT ON;
    DECLARE @s1 INT = CASE @Dir WHEN 'LOOSER' THEN 1 WHEN 'TIGHTER' THEN -1 ELSE 0 END,
            @s2 INT = CASE @Dir2 WHEN 'LOOSER' THEN 1 WHEN 'TIGHTER' THEN -1 ELSE 0 END;
    INSERT trd.RiskLimitSet (AccountId, Env, RiskPerTradePct, MaxPositionPct, MaxStrategySharePct, MaxOpenPositions, MaxTradesPerDay,
        MaxOrdersPerMinute, MaxDailyLossPct, MaxDrawdownPct, MaxOvernightExposurePct, MaxOrderValueCad, MaxHoldingDays, MinPrice,
        MaxSpreadBps, MaxParticipationPct, AllowWeekendHolds, HoldThroughEarnings, EntryCutoffMinutes, EffectiveFromUtc, CreatedBy, Reason)
    SELECT AccountId, Env,
        RiskPerTradePct     + 0.01 * (IIF(@Col = N'RiskPerTradePct', @s1, 0) + IIF(@Col2 = N'RiskPerTradePct', @s2, 0)),
        MaxPositionPct      + 0.01 * (IIF(@Col = N'MaxPositionPct', @s1, 0) + IIF(@Col2 = N'MaxPositionPct', @s2, 0)),
        MaxStrategySharePct + 0.01 * (IIF(@Col = N'MaxStrategySharePct', @s1, 0) + IIF(@Col2 = N'MaxStrategySharePct', @s2, 0)),
        MaxOpenPositions    + IIF(@Col = N'MaxOpenPositions', @s1, 0) + IIF(@Col2 = N'MaxOpenPositions', @s2, 0),
        MaxTradesPerDay     + IIF(@Col = N'MaxTradesPerDay', @s1, 0) + IIF(@Col2 = N'MaxTradesPerDay', @s2, 0),
        MaxOrdersPerMinute  + IIF(@Col = N'MaxOrdersPerMinute', @s1, 0) + IIF(@Col2 = N'MaxOrdersPerMinute', @s2, 0),
        MaxDailyLossPct     + 0.01 * (IIF(@Col = N'MaxDailyLossPct', @s1, 0) + IIF(@Col2 = N'MaxDailyLossPct', @s2, 0)),
        MaxDrawdownPct      + 0.01 * (IIF(@Col = N'MaxDrawdownPct', @s1, 0) + IIF(@Col2 = N'MaxDrawdownPct', @s2, 0)),
        MaxOvernightExposurePct + 0.01 * (IIF(@Col = N'MaxOvernightExposurePct', @s1, 0) + IIF(@Col2 = N'MaxOvernightExposurePct', @s2, 0)),
        MaxOrderValueCad    + 0.0001 * (IIF(@Col = N'MaxOrderValueCad', @s1, 0) + IIF(@Col2 = N'MaxOrderValueCad', @s2, 0)),
        MaxHoldingDays      + IIF(@Col = N'MaxHoldingDays', @s1, 0) + IIF(@Col2 = N'MaxHoldingDays', @s2, 0),
        MinPrice            - 0.000001 * (IIF(@Col = N'MinPrice', @s1, 0) + IIF(@Col2 = N'MinPrice', @s2, 0)),          -- lower is looser
        MaxSpreadBps        + IIF(@Col = N'MaxSpreadBps', @s1, 0) + IIF(@Col2 = N'MaxSpreadBps', @s2, 0),
        MaxParticipationPct + 0.01 * (IIF(@Col = N'MaxParticipationPct', @s1, 0) + IIF(@Col2 = N'MaxParticipationPct', @s2, 0)),
        CASE WHEN @Col = N'AllowWeekendHolds' AND @s1 <> 0 THEN IIF(@s1 = 1, 1, 0) ELSE AllowWeekendHolds END,
        CASE WHEN @Col = N'HoldThroughEarnings' AND @s1 <> 0 THEN IIF(@s1 = 1, 1, 0) ELSE HoldThroughEarnings END,
        EntryCutoffMinutes  - IIF(@Col = N'EntryCutoffMinutes', @s1, 0) - IIF(@Col2 = N'EntryCutoffMinutes', @s2, 0), -- lower is looser
        DATEADD(SECOND, @EffectiveSec, SYSUTCDATETIME()), N't4', CONCAT(@Col, N' ', @Dir)
    FROM trd.vEffectiveRiskLimits WHERE AccountId = @Account;
    IF @@ROWCOUNT <> 1 THROW 50099, 'no effective limits to copy', 1;
END;
GO
CREATE PROCEDURE t4.expect @name NVARCHAR(200), @expected INT, @Account UNIQUEIDENTIFIER, @Col SYSNAME, @Dir VARCHAR(7),
    @EffectiveSec INT = 0, @Col2 SYSNAME = NULL, @Dir2 VARCHAR(7) = NULL AS
BEGIN
    SET NOCOUNT ON;
    DECLARE @actual INT = 0, @msg NVARCHAR(2000) = NULL;
    BEGIN TRY
        EXEC t4.change @Account, @Col, @Dir, @EffectiveSec, @Col2, @Dir2;
    END TRY
    BEGIN CATCH
        SELECT @actual = ERROR_NUMBER(), @msg = LEFT(ERROR_MESSAGE(), 2000);
    END CATCH;
    INSERT t4.Result (Name, Expected, Actual, Msg) VALUES (@name, @expected, @actual, @msg);
END;
GO
CREATE PROCEDURE t4.assert_that @name NVARCHAR(200), @condition NVARCHAR(MAX) AS
BEGIN
    SET NOCOUNT ON;
    DECLARE @ok BIT = 0, @sql NVARCHAR(MAX) = N'SELECT @ok = CASE WHEN ' + @condition + N' THEN 1 ELSE 0 END;';
    BEGIN TRY
        EXEC sys.sp_executesql @sql, N'@ok BIT OUTPUT', @ok = @ok OUTPUT;
        INSERT t4.Result (Name, Expected, Actual, Msg) VALUES (@name, 0, CASE WHEN @ok = 1 THEN 0 ELSE -1 END, CASE WHEN @ok = 1 THEN NULL ELSE @condition END);
    END TRY
    BEGIN CATCH
        INSERT t4.Result (Name, Expected, Actual, Msg) VALUES (@name, 0, ERROR_NUMBER(), ERROR_MESSAGE());
    END CATCH;
END;
GO
/* The view's own rule at any moment: the newest row whose time has come. */
CREATE FUNCTION t4.LimitsAsOf (@Account UNIQUEIDENTIFIER, @t DATETIME2(3)) RETURNS TABLE AS RETURN
    SELECT TOP (1) r.* FROM trd.RiskLimitSet AS r WHERE r.AccountId = @Account AND r.EffectiveFromUtc <= @t ORDER BY r.Seq DESC;
GO
/* ------------------------------------------------------------ fixtures: the Doc 7 Paper defaults, with both flags off */
INSERT trd.Account (AccountId, Env, Name, BrokerAccountCode, StartingCapital) VALUES
 ('00000000-0000-0000-0042-000000000001', 'VIRTUAL', N'T4 Virtual', NULL, 100000),
 ('00000000-0000-0000-0042-000000000002', 'PAPER',   N'T4 Paper',   'DU4200002', NULL),
 ('00000000-0000-0000-0042-000000000003', 'LIVE',    N'T4 Live',    'U4200003', NULL),
 ('00000000-0000-0000-0042-000000000004', 'PAPER',   N'T4 Paper 2', 'DU4200004', NULL);
INSERT trd.RiskLimitSet (AccountId, Env, RiskPerTradePct, MaxPositionPct, MaxStrategySharePct, MaxOpenPositions, MaxTradesPerDay,
    MaxOrdersPerMinute, MaxDailyLossPct, MaxDrawdownPct, MaxOvernightExposurePct, MaxOrderValueCad, MaxHoldingDays, MinPrice,
    MaxSpreadBps, MaxParticipationPct, AllowWeekendHolds, HoldThroughEarnings, EntryCutoffMinutes, EffectiveFromUtc, CreatedBy)
SELECT a.AccountId, a.Env, 0.50, 20, 50, 5, 10, 20, 2, 10, 50, 20000, 5, 5, 30, 2, 0, 0, 15, SYSUTCDATETIME(), N't4'
FROM trd.Account AS a WHERE a.Name LIKE N'T4 %';
GO
/* ------------------------------------------------------------ 1. every column, both sides */
/* 1a. One step looser at once: refused in Paper and Live, applied in Virtual. Flags start off, so looser means turning one on. */
DECLARE @P UNIQUEIDENTIFIER = '00000000-0000-0000-0042-000000000002', @L UNIQUEIDENTIFIER = '00000000-0000-0000-0042-000000000003',
        @V UNIQUEIDENTIFIER = '00000000-0000-0000-0042-000000000001', @c SYSNAME, @n NVARCHAR(200);
DECLARE cols CURSOR LOCAL FAST_FORWARD FOR SELECT Name FROM t4.Col ORDER BY Name;
OPEN cols; FETCH NEXT FROM cols INTO @c;
WHILE @@FETCH_STATUS = 0
BEGIN
    SET @n = CONCAT(N'Paper: ', @c, N' one step looser at once is refused');  EXEC t4.expect @n, 51010, @P, @c, 'LOOSER';
    SET @n = CONCAT(N'Live: ', @c, N' one step looser at once is refused');   EXEC t4.expect @n, 51010, @L, @c, 'LOOSER';
    SET @n = CONCAT(N'Virtual: ', @c, N' one step looser applies at once');   EXEC t4.expect @n, 0, @V, @c, 'LOOSER';
    FETCH NEXT FROM cols INTO @c;
END;
CLOSE cols; DEALLOCATE cols;
EXEC t4.expect N'Paper: saving the same values again applies at once', 0, @P, N'RiskPerTradePct', 'SAME';
GO
/* 1b. One step tighter at once: applied in Paper, and every tightened value is the effective set afterwards. */
DECLARE @P UNIQUEIDENTIFIER = '00000000-0000-0000-0042-000000000002', @c SYSNAME, @n NVARCHAR(200);
DECLARE cols CURSOR LOCAL FAST_FORWARD FOR SELECT Name FROM t4.Col WHERE IsFlag = 0 ORDER BY Name;
OPEN cols; FETCH NEXT FROM cols INTO @c;
WHILE @@FETCH_STATUS = 0
BEGIN
    SET @n = CONCAT(N'Paper: ', @c, N' one step tighter applies at once'); EXEC t4.expect @n, 0, @P, @c, 'TIGHTER';
    FETCH NEXT FROM cols INTO @c;
END;
CLOSE cols; DEALLOCATE cols;
EXEC t4.assert_that N'Paper: all 15 tightened values are now effective',
 N'EXISTS (SELECT 1 FROM trd.vEffectiveRiskLimits WHERE AccountId = ''00000000-0000-0000-0042-000000000002''
    AND RiskPerTradePct = 0.49 AND MaxPositionPct = 19.99 AND MaxStrategySharePct = 49.99 AND MaxOpenPositions = 4 AND MaxTradesPerDay = 9
    AND MaxOrdersPerMinute = 19 AND MaxDailyLossPct = 1.99 AND MaxDrawdownPct = 9.99 AND MaxOvernightExposurePct = 49.99
    AND MaxOrderValueCad = 19999.9999 AND MaxHoldingDays = 4 AND MinPrice = 5.000001 AND MaxSpreadBps = 29 AND MaxParticipationPct = 1.99
    AND EntryCutoffMinutes = 16)';
GO
/* 1c. Flags tighter: turning one off applies at once. A second Live account starts with both on (its first row has nothing
   to compare with, so it needs no wait); Virtual has both on after 1a. */
INSERT trd.Account (AccountId, Env, Name, BrokerAccountCode) VALUES ('00000000-0000-0000-0042-000000000005', 'LIVE', N'T4 Live 2', 'U4200005');
INSERT trd.RiskLimitSet (AccountId, Env, RiskPerTradePct, MaxPositionPct, MaxStrategySharePct, MaxOpenPositions, MaxTradesPerDay,
    MaxOrdersPerMinute, MaxDailyLossPct, MaxDrawdownPct, MaxOvernightExposurePct, MaxOrderValueCad, MaxHoldingDays, MinPrice,
    MaxSpreadBps, MaxParticipationPct, AllowWeekendHolds, HoldThroughEarnings, EntryCutoffMinutes, EffectiveFromUtc, CreatedBy)
VALUES ('00000000-0000-0000-0042-000000000005', 'LIVE', 0.50, 20, 50, 5, 10, 20, 2, 10, 50, 20000, 5, 5, 30, 2, 1, 1, 15, SYSUTCDATETIME(), N't4');
GO
DECLARE @L2 UNIQUEIDENTIFIER = '00000000-0000-0000-0042-000000000005', @V UNIQUEIDENTIFIER = '00000000-0000-0000-0042-000000000001';
EXEC t4.expect N'Live: AllowWeekendHolds turned off applies at once', 0, @L2, N'AllowWeekendHolds', 'TIGHTER';
EXEC t4.expect N'Live: HoldThroughEarnings turned off applies at once', 0, @L2, N'HoldThroughEarnings', 'TIGHTER';
EXEC t4.assert_that N'Live: both flags are off now', N'(SELECT CAST(AllowWeekendHolds AS INT) + CAST(HoldThroughEarnings AS INT) FROM trd.vEffectiveRiskLimits WHERE AccountId = ''00000000-0000-0000-0042-000000000005'') = 0';
EXEC t4.expect N'Live: AllowWeekendHolds turned back on at once is refused', 51010, @L2, N'AllowWeekendHolds', 'LOOSER';
EXEC t4.expect N'Virtual: AllowWeekendHolds turned off applies at once', 0, @V, N'AllowWeekendHolds', 'TIGHTER';
EXEC t4.expect N'Virtual: HoldThroughEarnings turned off applies at once', 0, @V, N'HoldThroughEarnings', 'TIGHTER';
GO
/* ------------------------------------------------------------ 2. the 15-minute edge, a mixed change */
DECLARE @L UNIQUEIDENTIFIER = '00000000-0000-0000-0042-000000000003';
EXEC t4.expect N'Live: a raise effective in 14 min 59 s is refused', 51010, @L, N'RiskPerTradePct', 'LOOSER', 899;
EXEC t4.expect N'Live: a raise effective in 15 min 1 s is accepted', 0, @L, N'RiskPerTradePct', 'LOOSER', 901;
EXEC t4.expect N'Live: one tighter and one looser in the same change is refused', 51010, @L, N'MaxOpenPositions', 'TIGHTER', 0, N'MaxSpreadBps', 'LOOSER';
EXEC t4.expect N'Live: the same mixed change with the wait is accepted', 0, @L, N'MaxOpenPositions', 'TIGHTER', 905, N'MaxSpreadBps', 'LOOSER';
GO
/* ------------------------------------------------------------ 3. pending raises and a newer change */
DECLARE @A UNIQUEIDENTIFIER = '00000000-0000-0000-0042-000000000004';
DECLARE @later DATETIME2(3) = DATEADD(MINUTE, 16, SYSUTCDATETIME());
EXEC t4.expect N'Paper 2: weekend holds turned on with the wait is accepted', 0, @A, N'AllowWeekendHolds', 'LOOSER', 905;
EXEC t4.expect N'Paper 2: risk per trade raised with the wait is accepted', 0, @A, N'RiskPerTradePct', 'LOOSER', 905;
EXEC t4.assert_that N'Paper 2: neither pending change is effective now',
 N'(SELECT CONCAT(RiskPerTradePct, ''/'', AllowWeekendHolds) FROM trd.vEffectiveRiskLimits WHERE AccountId = ''00000000-0000-0000-0042-000000000004'') = ''0.50/0''';
DECLARE @c1 NVARCHAR(MAX) = CONCAT(N'(SELECT CONCAT(RiskPerTradePct, ''/'', AllowWeekendHolds) FROM t4.LimitsAsOf(''00000000-0000-0000-0042-000000000004'', ''',
    CONVERT(VARCHAR(30), @later, 126), N''')) = ''0.51/0''');
EXEC t4.assert_that N'Paper 2: in 16 minutes only the newest pending change applies, because each change copies the effective set', @c1;
EXEC t4.expect N'Paper 2: a tightening while a raise waits applies at once', 0, @A, N'MaxOpenPositions', 'TIGHTER';
DECLARE @c2 NVARCHAR(MAX) = CONCAT(N'(SELECT CONCAT(RiskPerTradePct, ''/'', MaxOpenPositions, ''/'', AllowWeekendHolds) FROM t4.LimitsAsOf(''00000000-0000-0000-0042-000000000004'', ''',
    CONVERT(VARCHAR(30), @later, 126), N''')) = ''0.50/4/0''');
EXEC t4.assert_that N'Paper 2: the tightening replaces the pending raise, even after its time', @c2;
GO
/* ------------------------------------------------------------ 4. holding days: 1 is the smallest value */
DECLARE @t INT = 0, @m NVARCHAR(2000) = NULL;
BEGIN TRY
    INSERT trd.RiskLimitSet (AccountId, Env, RiskPerTradePct, MaxPositionPct, MaxStrategySharePct, MaxOpenPositions, MaxTradesPerDay,
        MaxOrdersPerMinute, MaxDailyLossPct, MaxDrawdownPct, MaxOvernightExposurePct, MaxOrderValueCad, MaxHoldingDays, MinPrice,
        MaxSpreadBps, MaxParticipationPct, AllowWeekendHolds, HoldThroughEarnings, EntryCutoffMinutes, EffectiveFromUtc, CreatedBy)
    VALUES ('00000000-0000-0000-0042-000000000001', 'VIRTUAL', 0.50, 20, 50, 5, 10, 20, 2, 10, 50, 20000, 0, 5, 30, 2, 0, 0, 15, SYSUTCDATETIME(), N't4');
END TRY BEGIN CATCH SELECT @t = ERROR_NUMBER(), @m = ERROR_MESSAGE(); END CATCH;
INSERT t4.Result (Name, Expected, Actual, Msg) VALUES (N'Max holding days of 0 is out of range', 547, @t, @m);
SELECT @t = 0, @m = NULL;
BEGIN TRY
    INSERT trd.RiskLimitSet (AccountId, Env, RiskPerTradePct, MaxPositionPct, MaxStrategySharePct, MaxOpenPositions, MaxTradesPerDay,
        MaxOrdersPerMinute, MaxDailyLossPct, MaxDrawdownPct, MaxOvernightExposurePct, MaxOrderValueCad, MaxHoldingDays, MinPrice,
        MaxSpreadBps, MaxParticipationPct, AllowWeekendHolds, HoldThroughEarnings, EntryCutoffMinutes, EffectiveFromUtc, CreatedBy)
    VALUES ('00000000-0000-0000-0042-000000000001', 'VIRTUAL', 0.50, 20, 50, 5, 10, 20, 2, 10, 50, 20000, 1, 5, 30, 2, 0, 0, 15, SYSUTCDATETIME(), N't4');
END TRY BEGIN CATCH SELECT @t = ERROR_NUMBER(), @m = ERROR_MESSAGE(); END CATCH;
INSERT t4.Result (Name, Expected, Actual, Msg) VALUES (N'Max holding days of 1 (never overnight) is allowed', 0, @t, @m);
GO
/* ------------------------------------------------------------ report */
SELECT Id, CASE WHEN Expected = Actual THEN 'PASS' ELSE 'FAIL' END AS Result, Expected, Actual, Name,
       CASE WHEN Expected = Actual THEN NULL ELSE Msg END AS Detail
FROM t4.Result ORDER BY Id;
SELECT SUM(CASE WHEN Expected = Actual THEN 1 ELSE 0 END) AS Passed, SUM(CASE WHEN Expected <> Actual THEN 1 ELSE 0 END) AS Failed, COUNT(*) AS Total FROM t4.Result;
IF EXISTS (SELECT 1 FROM t4.Result WHERE Expected <> Actual) THROW 50001, 'Some risk-limit tests failed.', 1;
GO
