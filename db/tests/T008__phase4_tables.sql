/* T008__phase4_tables.sql : behaviour tests for V003__phase4_tables.sql (Stage 5, B60; Doc 13, 13.4).
   Run after T001 on the same throw-away database, with every migration applied: it uses T001's accounts, bots,
   stocks and its tst.add_intent, and the users engine_test and report_test.
     sqlcmd -S <server> -d TradingTest -b -I -i T008__phase4_tables.sql
   Each test records the error number it expected and the one it got. 0 means success.
   547 = CHECK or FOREIGN KEY violation, 2627 = primary key, 515 = NULL in a NOT NULL column, 229 = permission denied,
   51000 = append-only, 51050 = a promotion with an open reconciliation difference. */
SET NOCOUNT ON;
SET XACT_ABORT OFF;
GO
CREATE SCHEMA t8 AUTHORIZATION dbo;
GO
CREATE TABLE t8.Result (Id INT IDENTITY PRIMARY KEY, Name NVARCHAR(200) NOT NULL, Expected INT NOT NULL, Actual INT NOT NULL, Msg NVARCHAR(2000) NULL);
CREATE TABLE t8.Before (What VARCHAR(20) NOT NULL PRIMARY KEY, N INT NOT NULL);
INSERT t8.Before (What, N) SELECT 'Promotion', COUNT(*) FROM trd.Promotion;
/* The constraint or object each expected failure must name, so a test cannot pass by tripping the wrong rule. */
CREATE TABLE t8.ExpectedHit (Name NVARCHAR(200) NOT NULL PRIMARY KEY, Hit NVARCHAR(128) NOT NULL);
INSERT t8.ExpectedHit (Name, Hit) VALUES
 (N'Virtual to Paper is refused while a Virtual difference is open, though the API sent 0', N'TR_Promotion_OpenDiffs'),
 (N'The same refusal for a db_owner', N'TR_Promotion_OpenDiffs'),
 (N'A count the API sends above 0 is still refused by the old rule', N'CK_Promotion_NoOpenDiffs'),
 (N'Two promotions in one statement are both refused when one source has an open difference', N'TR_Promotion_OpenDiffs'),
 (N'Paper to Live is refused while a Paper difference is open', N'TR_Promotion_OpenDiffs'),
 (N'A promotion row still cannot be changed', N'append-only'),
 (N'No manual holding in a Virtual account', N'CK_ManualHolding_Env'),
 (N'A manual holding''''s environment must be its account''''s', N'FK_ManualHolding_Account'),
 (N'A manual holding cannot be negative', N'CK_ManualHolding_Qty'),
 (N'A manual holding needs a known stock', N'FK_ManualHolding_Instrument'),
 (N'Engine cannot UPDATE a manual holding', N'ManualHolding'),
 (N'Engine cannot DELETE a manual holding', N'ManualHolding'),
 (N'Nobody changes a manual holding row', N'append-only'),
 (N'Nobody deletes a manual holding row', N'append-only'),
 (N'The report role cannot add one', N'ManualHolding'),
 (N'An order has one shadow row', N'PK_SimShadow'),
 (N'No shadow row for a Virtual order', N'CK_SimShadow_Env'),
 (N'A shadow row''''s environment must be its order''''s', N'FK_SimShadow_Intent'),
 (N'A predicted fill needs its time', N'CK_SimShadow_Predicted'),
 (N'A predicted fill needs its price', N'CK_SimShadow_Predicted'),
 (N'A predicted fill needs its basis', N'CK_SimShadow_Predicted'),
 (N'No predicted fill means no predicted price', N'CK_SimShadow_Predicted'),
 (N'A real fill needs its time', N'CK_SimShadow_Actual'),
 (N'A real fill needs its price', N'CK_SimShadow_Actual'),
 (N'A real fill needs a price above 0', N'CK_SimShadow_Actual'),
 (N'No real fill means no fill time', N'CK_SimShadow_Actual'),
 (N'A quantity cannot be negative', N'CK_SimShadow_Actual'),
 (N'The basis must be one the simulator has', N'CK_SimShadow_Basis'),
 (N'A shadow row needs the simulator version', N'SimModelVersion'),
 (N'Engine cannot UPDATE a shadow row', N'SimShadow'),
 (N'Engine cannot DELETE a shadow row', N'SimShadow'),
 (N'Nobody changes a shadow row', N'append-only'),
 (N'Nobody deletes a shadow row', N'append-only'),
 (N'The kind must be a known one', N'CK_TestRun_Kind'),
 (N'Test numbers start at 1', N'CK_TestRun_TestNo'),
 (N'The environment must be a known one', N'CK_TestRun_Env'),
 (N'Notes must be valid JSON', N'CK_TestRun_Json'),
 (N'Engine cannot UPDATE a test result', N'TestRun'),
 (N'Engine cannot DELETE a test result', N'TestRun'),
 (N'Nobody changes a test result', N'append-only'),
 (N'Nobody deletes a test result', N'append-only'),
 (N'The report role cannot read test results, like the rest of ops', N'TestRun');
GO
/* Run @sql (optionally as a database user) and record the error number it raised. */
CREATE PROCEDURE t8.expect @name NVARCHAR(200), @expected INT, @sql NVARCHAR(MAX), @as SYSNAME = NULL AS
BEGIN
    SET NOCOUNT ON;
    DECLARE @actual INT = 0, @msg NVARCHAR(2000) = NULL;
    BEGIN TRY
        IF @as IS NULL EXEC sys.sp_executesql @sql;
        ELSE BEGIN EXECUTE AS USER = @as; EXEC sys.sp_executesql @sql; REVERT; END;
    END TRY
    BEGIN CATCH
        SELECT @actual = ERROR_NUMBER(), @msg = LEFT(ERROR_MESSAGE(), 2000);
        IF @@TRANCOUNT > 0 ROLLBACK;
        IF @as IS NOT NULL AND USER_NAME() = @as REVERT;
    END CATCH;
    INSERT t8.Result (Name, Expected, Actual, Msg) VALUES (@name, @expected, @actual, @msg);
END;
GO
/* Evaluate a scalar condition; 0 = true, -1 = false. */
CREATE PROCEDURE t8.assert_that @name NVARCHAR(200), @condition NVARCHAR(MAX) AS
BEGIN
    SET NOCOUNT ON;
    DECLARE @ok BIT = 0, @sql NVARCHAR(MAX) = N'SELECT @ok = CASE WHEN ' + @condition + N' THEN 1 ELSE 0 END;';
    BEGIN TRY
        EXEC sys.sp_executesql @sql, N'@ok BIT OUTPUT', @ok = @ok OUTPUT;
        INSERT t8.Result (Name, Expected, Actual, Msg) VALUES (@name, 0, CASE WHEN @ok = 1 THEN 0 ELSE -1 END, CASE WHEN @ok = 1 THEN NULL ELSE @condition END);
    END TRY
    BEGIN CATCH
        INSERT t8.Result (Name, Expected, Actual, Msg) VALUES (@name, 0, ERROR_NUMBER(), ERROR_MESSAGE());
    END CATCH;
END;
GO
/* ------------------------------------------------------------ 1. a promotion counts the open differences itself */
EXEC t8.assert_that N'The suite starts with no open difference',
 N'NOT EXISTS (SELECT 1 FROM trd.ReconciliationDiff WHERE ResolvedUtc IS NULL)';
EXEC t8.expect N'Virtual to Paper is accepted while no difference is open', 0,
 N'INSERT trd.Promotion (FromBotId, FromEnv, ToBotId, ToEnv, GateResultsJson, OpenReconDiffs, DecidedBy) VALUES (''00000000-0000-0000-0003-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000002'', ''PAPER'', N''{}'', 0, N''ravni'');', N'engine_test';
EXEC t8.expect N'A reconciliation run is saved for the Virtual and the Paper account', 0,
 N'INSERT trd.ReconciliationRun (RunId, AccountId, Env, TriggerType, StartedUtc) VALUES (''00000000-0000-0000-0088-000000000001'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''PERIODIC'', SYSUTCDATETIME()), (''00000000-0000-0000-0088-000000000002'', ''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''PERIODIC'', SYSUTCDATETIME());', N'engine_test';
EXEC t8.expect N'A difference is opened in the Virtual account', 0,
 N'INSERT trd.ReconciliationDiff (DiffId, RunId, Kind, InstrumentId, Expected, Actual) VALUES (''00000000-0000-0000-0089-000000000001'', ''00000000-0000-0000-0088-000000000001'', ''POSITION'', ''00000000-0000-0000-0001-000000000001'', N''10'', N''25'');', N'engine_test';
EXEC t8.expect N'Virtual to Paper is refused while a Virtual difference is open, though the API sent 0', 51050,
 N'INSERT trd.Promotion (FromBotId, FromEnv, ToBotId, ToEnv, GateResultsJson, OpenReconDiffs, DecidedBy) VALUES (''00000000-0000-0000-0003-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000002'', ''PAPER'', N''{}'', 0, N''ravni'');', N'engine_test';
EXEC t8.expect N'The same refusal for a db_owner', 51050,
 N'INSERT trd.Promotion (FromBotId, FromEnv, ToBotId, ToEnv, GateResultsJson, OpenReconDiffs, DecidedBy) VALUES (''00000000-0000-0000-0003-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000002'', ''PAPER'', N''{}'', 0, N''ravni'');';
EXEC t8.expect N'Paper to Live is not blocked by another account''''s difference', 0,
 N'INSERT trd.Promotion (FromBotId, FromEnv, ToBotId, ToEnv, GateResultsJson, OpenReconDiffs, DecidedBy) VALUES (''00000000-0000-0000-0003-000000000002'', ''PAPER'', ''00000000-0000-0000-0003-000000000003'', ''LIVE'', N''{}'', 0, N''ravni'');', N'engine_test';
EXEC t8.expect N'A count the API sends above 0 is still refused by the old rule', 547,
 N'INSERT trd.Promotion (FromBotId, FromEnv, ToBotId, ToEnv, GateResultsJson, OpenReconDiffs, DecidedBy) VALUES (''00000000-0000-0000-0003-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000002'', ''PAPER'', N''{}'', 1, N''ravni'');', N'engine_test';
EXEC t8.expect N'Two promotions in one statement are both refused when one source has an open difference', 51050,
 N'INSERT trd.Promotion (FromBotId, FromEnv, ToBotId, ToEnv, GateResultsJson, OpenReconDiffs, DecidedBy) VALUES (''00000000-0000-0000-0003-000000000002'', ''PAPER'', ''00000000-0000-0000-0003-000000000003'', ''LIVE'', N''{}'', 0, N''ravni''), (''00000000-0000-0000-0003-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000002'', ''PAPER'', N''{}'', 0, N''ravni'');', N'engine_test';
EXEC t8.expect N'The Virtual difference is resolved', 0,
 N'UPDATE trd.ReconciliationDiff SET Resolution = N''explained'', ResolvedUtc = SYSUTCDATETIME() WHERE DiffId = ''00000000-0000-0000-0089-000000000001'';', N'engine_test';
EXEC t8.expect N'Virtual to Paper is accepted again once it is resolved', 0,
 N'INSERT trd.Promotion (FromBotId, FromEnv, ToBotId, ToEnv, GateResultsJson, OpenReconDiffs, DecidedBy) VALUES (''00000000-0000-0000-0003-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000002'', ''PAPER'', N''{}'', 0, N''ravni'');', N'engine_test';
EXEC t8.expect N'A difference is opened in the Paper account', 0,
 N'INSERT trd.ReconciliationDiff (DiffId, RunId, Kind, InstrumentId, Expected, Actual) VALUES (''00000000-0000-0000-0089-000000000002'', ''00000000-0000-0000-0088-000000000002'', ''POSITION'', ''00000000-0000-0000-0001-000000000001'', N''10'', N''25'');', N'engine_test';
EXEC t8.expect N'Paper to Live is refused while a Paper difference is open', 51050,
 N'INSERT trd.Promotion (FromBotId, FromEnv, ToBotId, ToEnv, GateResultsJson, OpenReconDiffs, DecidedBy) VALUES (''00000000-0000-0000-0003-000000000002'', ''PAPER'', ''00000000-0000-0000-0003-000000000003'', ''LIVE'', N''{}'', 0, N''ravni'');', N'engine_test';
EXEC t8.expect N'Virtual to Paper is not blocked by the Paper account''''s difference', 0,
 N'INSERT trd.Promotion (FromBotId, FromEnv, ToBotId, ToEnv, GateResultsJson, OpenReconDiffs, DecidedBy) VALUES (''00000000-0000-0000-0003-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000002'', ''PAPER'', N''{}'', 0, N''ravni'');', N'engine_test';
EXEC t8.expect N'The Paper difference is resolved', 0,
 N'UPDATE trd.ReconciliationDiff SET Resolution = N''explained'', ResolvedUtc = SYSUTCDATETIME() WHERE DiffId = ''00000000-0000-0000-0089-000000000002'';', N'engine_test';
EXEC t8.expect N'Paper to Live is accepted again once it is resolved', 0,
 N'INSERT trd.Promotion (FromBotId, FromEnv, ToBotId, ToEnv, GateResultsJson, OpenReconDiffs, DecidedBy) VALUES (''00000000-0000-0000-0003-000000000002'', ''PAPER'', ''00000000-0000-0000-0003-000000000003'', ''LIVE'', N''{}'', 0, N''ravni'');', N'engine_test';
EXEC t8.assert_that N'Only the accepted promotions were kept: 5 from this suite',
 N'(SELECT COUNT(*) FROM trd.Promotion) = (SELECT N FROM t8.Before WHERE What = ''Promotion'') + 5';
EXEC t8.expect N'A promotion row still cannot be changed', 51000,
 N'UPDATE trd.Promotion SET Note = N''x'';';
GO
/* ------------------------------------------------------------ 2. trd.ManualHolding */
EXEC t8.expect N'Shares marked as yours in the Paper account are saved', 0,
 N'INSERT trd.ManualHolding (AccountId, Env, InstrumentId, Qty, MarkedBy) VALUES (''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0001-000000000001'', 100, N''ravni'');', N'engine_test';
EXEC t8.expect N'A change adds a row', 0,
 N'INSERT trd.ManualHolding (AccountId, Env, InstrumentId, Qty, MarkedBy) VALUES (''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0001-000000000001'', 40, N''ravni'');', N'engine_test';
EXEC t8.expect N'Another stock, and the Live account, are saved', 0,
 N'INSERT trd.ManualHolding (AccountId, Env, InstrumentId, Qty, MarkedBy) VALUES (''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0001-000000000002'', 5, N''ravni''); INSERT trd.ManualHolding (AccountId, Env, InstrumentId, Qty, MarkedBy) VALUES (''00000000-0000-0000-0002-000000000003'', ''LIVE'', ''00000000-0000-0000-0001-000000000001'', 7.5, N''ravni'');', N'engine_test';
EXEC t8.assert_that N'The latest row for an account and stock counts',
 N'(SELECT Qty FROM trd.vManualHolding WHERE AccountId = ''00000000-0000-0000-0002-000000000002'' AND InstrumentId = ''00000000-0000-0000-0001-000000000001'') = 40 AND (SELECT Qty FROM trd.vManualHolding WHERE AccountId = ''00000000-0000-0000-0002-000000000002'' AND InstrumentId = ''00000000-0000-0000-0001-000000000002'') = 5 AND (SELECT Qty FROM trd.vManualHolding WHERE AccountId = ''00000000-0000-0000-0002-000000000003'' AND InstrumentId = ''00000000-0000-0000-0001-000000000001'') = 7.5';
EXEC t8.assert_that N'The view has one row for each account and stock',
 N'(SELECT COUNT(*) FROM trd.vManualHolding) = 3 AND (SELECT COUNT(*) FROM trd.ManualHolding) = 4';
EXEC t8.expect N'Zero shares says you hold none any more', 0,
 N'INSERT trd.ManualHolding (AccountId, Env, InstrumentId, Qty, MarkedBy) VALUES (''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0001-000000000001'', 0, N''ravni'');', N'engine_test';
EXEC t8.assert_that N'And the view then shows 0 for that stock',
 N'(SELECT Qty FROM trd.vManualHolding WHERE AccountId = ''00000000-0000-0000-0002-000000000002'' AND InstrumentId = ''00000000-0000-0000-0001-000000000001'') = 0';
EXEC t8.expect N'No manual holding in a Virtual account', 547,
 N'INSERT trd.ManualHolding (AccountId, Env, InstrumentId, Qty, MarkedBy) VALUES (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0001-000000000001'', 10, N''ravni'');', N'engine_test';
EXEC t8.expect N'A manual holding''''s environment must be its account''''s', 547,
 N'INSERT trd.ManualHolding (AccountId, Env, InstrumentId, Qty, MarkedBy) VALUES (''00000000-0000-0000-0002-000000000002'', ''LIVE'', ''00000000-0000-0000-0001-000000000001'', 10, N''ravni'');', N'engine_test';
EXEC t8.expect N'A manual holding cannot be negative', 547,
 N'INSERT trd.ManualHolding (AccountId, Env, InstrumentId, Qty, MarkedBy) VALUES (''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0001-000000000001'', -1, N''ravni'');', N'engine_test';
EXEC t8.expect N'A manual holding needs a known stock', 547,
 N'INSERT trd.ManualHolding (AccountId, Env, InstrumentId, Qty, MarkedBy) VALUES (''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0001-0000000000FF'', 1, N''ravni'');', N'engine_test';
EXEC t8.expect N'Engine cannot UPDATE a manual holding', 229,
 N'UPDATE trd.ManualHolding SET Qty = 1;', N'engine_test';
EXEC t8.expect N'Engine cannot DELETE a manual holding', 229,
 N'DELETE trd.ManualHolding;', N'engine_test';
EXEC t8.expect N'Nobody changes a manual holding row', 51000,
 N'UPDATE trd.ManualHolding SET Qty = 1;';
EXEC t8.expect N'Nobody deletes a manual holding row', 51000,
 N'DELETE trd.ManualHolding;';
EXEC t8.expect N'The report role can read the manual holdings', 0,
 N'DECLARE @n INT = (SELECT COUNT(*) FROM trd.vManualHolding);', N'report_test';
EXEC t8.expect N'The report role cannot add one', 229,
 N'INSERT trd.ManualHolding (AccountId, Env, InstrumentId, Qty, MarkedBy) VALUES (''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0001-000000000001'', 1, N''ravni'');', N'report_test';
EXEC t8.assert_that N'The refused rows left nothing behind',
 N'(SELECT COUNT(*) FROM trd.ManualHolding) = 5';
GO
/* ------------------------------------------------------------ 3. trd.SimShadow */
EXEC t8.expect N'Two approvals and two Paper entries are saved for the shadow rows', 0,
 N'INSERT trd.RiskDecision (RiskDecisionId, AccountId, Env, BotId, InstrumentId, IsEntry, Outcome, RequestedQty, ApprovedQty, FailedRule, ChecksJson, RiskLimitSetId, EngineVersion) VALUES (''00000000-0000-0000-0086-000000000001'', ''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0003-000000000002'', ''00000000-0000-0000-0001-000000000001'', 1, ''APPROVE'', 100, 100, NULL, N''[]'', ''00000000-0000-0000-0005-000000000002'', ''risk-1.0.0''), (''00000000-0000-0000-0086-000000000002'', ''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0003-000000000002'', ''00000000-0000-0000-0001-000000000002'', 1, ''APPROVE'', 100, 100, NULL, N''[]'', ''00000000-0000-0000-0005-000000000002'', ''risk-1.0.0''); EXEC tst.add_intent ''00000000-0000-0000-0087-000000000001'', ''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0003-000000000002'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0086-000000000001'', @Qty = 100; EXEC tst.add_intent ''00000000-0000-0000-0087-000000000002'', ''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0003-000000000002'', ''00000000-0000-0000-0001-000000000002'', ''00000000-0000-0000-0086-000000000002'', @Qty = 100;';
EXEC t8.expect N'A prediction next to the real fill is saved', 0,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0087-000000000001'', ''PAPER'', ''sim-1.0.0'', ''2026-12-01T14:30:01'', 100, 10.01, ''Marketable'', ''2026-12-01T14:30:02'', 100, 10.02);', N'engine_test';
EXEC t8.expect N'An order has one shadow row', 2627,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0087-000000000001'', ''PAPER'', ''sim-1.0.0'', ''2026-12-01T14:30:01'', 100, 10.01, ''Marketable'', ''2026-12-01T14:30:02'', 100, 10.02);', N'engine_test';
EXEC t8.expect N'No shadow row for a Virtual order', 547,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0007-000000000001'', ''VIRTUAL'', ''sim-1.0.0'', ''2026-12-01T14:30:01'', 100, 10.01, ''Marketable'', ''2026-12-01T14:30:02'', 100, 10.02);', N'engine_test';
EXEC t8.expect N'A shadow row''''s environment must be its order''''s', 547,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0087-000000000002'', ''LIVE'', ''sim-1.0.0'', ''2026-12-01T14:30:01'', 100, 10.01, ''Marketable'', ''2026-12-01T14:30:02'', 100, 10.02);', N'engine_test';
EXEC t8.expect N'A predicted fill needs its time', 547,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0087-000000000002'', ''PAPER'', ''sim-1.0.0'', NULL, 100, 10.01, ''Marketable'', ''2026-12-01T14:30:02'', 100, 10.02);', N'engine_test';
EXEC t8.expect N'A predicted fill needs its price', 547,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0087-000000000002'', ''PAPER'', ''sim-1.0.0'', ''2026-12-01T14:30:01'', 100, NULL, ''Marketable'', ''2026-12-01T14:30:02'', 100, 10.02);', N'engine_test';
EXEC t8.expect N'A predicted fill needs its basis', 547,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0087-000000000002'', ''PAPER'', ''sim-1.0.0'', ''2026-12-01T14:30:01'', 100, 10.01, NULL, ''2026-12-01T14:30:02'', 100, 10.02);', N'engine_test';
EXEC t8.expect N'No predicted fill means no predicted price', 547,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0087-000000000002'', ''PAPER'', ''sim-1.0.0'', NULL, 0, 10.01, NULL, ''2026-12-01T14:30:02'', 100, 10.02);', N'engine_test';
EXEC t8.expect N'A real fill needs its time', 547,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0087-000000000002'', ''PAPER'', ''sim-1.0.0'', ''2026-12-01T14:30:01'', 100, 10.01, ''Marketable'', NULL, 100, 10.02);', N'engine_test';
EXEC t8.expect N'A real fill needs its price', 547,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0087-000000000002'', ''PAPER'', ''sim-1.0.0'', ''2026-12-01T14:30:01'', 100, 10.01, ''Marketable'', ''2026-12-01T14:30:02'', 100, NULL);', N'engine_test';
EXEC t8.expect N'A real fill needs a price above 0', 547,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0087-000000000002'', ''PAPER'', ''sim-1.0.0'', ''2026-12-01T14:30:01'', 100, 10.01, ''Marketable'', ''2026-12-01T14:30:02'', 100, 0);', N'engine_test';
EXEC t8.expect N'No real fill means no fill time', 547,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0087-000000000002'', ''PAPER'', ''sim-1.0.0'', ''2026-12-01T14:30:01'', 100, 10.01, ''Marketable'', ''2026-12-01T14:30:02'', 0, NULL);', N'engine_test';
EXEC t8.expect N'A quantity cannot be negative', 547,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0087-000000000002'', ''PAPER'', ''sim-1.0.0'', ''2026-12-01T14:30:01'', 100, 10.01, ''Marketable'', ''2026-12-01T14:30:02'', -1, 10.02);', N'engine_test';
EXEC t8.expect N'The basis must be one the simulator has', 547,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0087-000000000002'', ''PAPER'', ''sim-1.0.0'', ''2026-12-01T14:30:01'', 100, 10.01, ''Guess'', ''2026-12-01T14:30:02'', 100, 10.02);', N'engine_test';
EXEC t8.expect N'A shadow row needs the simulator version', 515,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0087-000000000002'', ''PAPER'', NULL, ''2026-12-01T14:30:01'', 100, 10.01, ''Marketable'', ''2026-12-01T14:30:02'', 100, 10.02);', N'engine_test';
EXEC t8.expect N'Predicted nothing while IBKR filled is saved', 0,
 N'INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice, PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice) VALUES (''00000000-0000-0000-0087-000000000002'', ''PAPER'', ''sim-1.0.0'', NULL, 0, NULL, NULL, ''2026-12-01T14:30:02'', 100, 10.02);', N'engine_test';
EXEC t8.expect N'Engine cannot UPDATE a shadow row', 229,
 N'UPDATE trd.SimShadow SET ActualQty = 1;', N'engine_test';
EXEC t8.expect N'Engine cannot DELETE a shadow row', 229,
 N'DELETE trd.SimShadow;', N'engine_test';
EXEC t8.expect N'Nobody changes a shadow row', 51000,
 N'UPDATE trd.SimShadow SET ActualQty = 1;';
EXEC t8.expect N'Nobody deletes a shadow row', 51000,
 N'DELETE trd.SimShadow;';
EXEC t8.assert_that N'Two shadow rows were kept',
 N'(SELECT COUNT(*) FROM trd.SimShadow) = 2';
GO
/* ------------------------------------------------------------ 4. ops.TestRun */
EXEC t8.expect N'A failed Paper plan test is recorded', 0,
 N'INSERT ops.TestRun (Kind, TestNo, Env, Passed, RunUtc, NotesJson, RecordedBy) VALUES (''PAPER_PLAN'', 3, ''PAPER'', 0, SYSUTCDATETIME(), N''{"why":"stop not confirmed"}'', N''ravni'');', N'engine_test';
EXEC t8.expect N'A kill drill and a PC check are recorded', 0,
 N'INSERT ops.TestRun (Kind, TestNo, Env, Passed, RunUtc, NotesJson, RecordedBy) VALUES (''KILL_DRILL'', 1, ''PAPER'', 1, SYSUTCDATETIME(), N''{}'', N''SYSTEM''); INSERT ops.TestRun (Kind, TestNo, Env, Passed, RunUtc, NotesJson, RecordedBy) VALUES (''PC_CHECK'', 16, ''LIVE'', 1, SYSUTCDATETIME(), N''{}'', N''ravni'');', N'engine_test';
EXEC t8.expect N'Notes default to an empty object', 0,
 N'INSERT ops.TestRun (Kind, TestNo, Env, Passed, RunUtc, RecordedBy) VALUES (''PC_CHECK'', 1, ''VIRTUAL'', 1, SYSUTCDATETIME(), N''ravni'');', N'engine_test';
EXEC t8.expect N'A rerun adds a row', 0,
 N'INSERT ops.TestRun (Kind, TestNo, Env, Passed, RunUtc, NotesJson, RecordedBy) VALUES (''PAPER_PLAN'', 3, ''PAPER'', 1, SYSUTCDATETIME(), N''{}'', N''ravni'');', N'engine_test';
EXEC t8.assert_that N'The latest run of each test counts',
 N'(SELECT Passed FROM ops.vLatestTestRun WHERE Kind = ''PAPER_PLAN'' AND TestNo = 3 AND Env = ''PAPER'') = 1 AND (SELECT COUNT(*) FROM ops.vLatestTestRun) = 4 AND (SELECT COUNT(*) FROM ops.TestRun) = 5';
EXEC t8.expect N'A later failure counts too', 0,
 N'INSERT ops.TestRun (Kind, TestNo, Env, Passed, RunUtc, NotesJson, RecordedBy) VALUES (''PAPER_PLAN'', 3, ''PAPER'', 0, SYSUTCDATETIME(), N''{}'', N''ravni'');', N'engine_test';
EXEC t8.assert_that N'And the latest run is then the failed one',
 N'(SELECT Passed FROM ops.vLatestTestRun WHERE Kind = ''PAPER_PLAN'' AND TestNo = 3 AND Env = ''PAPER'') = 0';
EXEC t8.expect N'The same test number passes in another environment', 0,
 N'INSERT ops.TestRun (Kind, TestNo, Env, Passed, RunUtc, NotesJson, RecordedBy) VALUES (''PAPER_PLAN'', 3, ''LIVE'', 1, SYSUTCDATETIME(), N''{}'', N''ravni'');', N'engine_test';
EXEC t8.assert_that N'The same test number in another environment is its own test',
 N'(SELECT Passed FROM ops.vLatestTestRun WHERE Kind = ''PAPER_PLAN'' AND TestNo = 3 AND Env = ''PAPER'') = 0 AND (SELECT Passed FROM ops.vLatestTestRun WHERE Kind = ''PAPER_PLAN'' AND TestNo = 3 AND Env = ''LIVE'') = 1';
EXEC t8.expect N'The kind must be a known one', 547,
 N'INSERT ops.TestRun (Kind, TestNo, Env, Passed, RunUtc, NotesJson, RecordedBy) VALUES (''UNIT'', 1, ''PAPER'', 1, SYSUTCDATETIME(), N''{}'', N''ravni'');', N'engine_test';
EXEC t8.expect N'Test numbers start at 1', 547,
 N'INSERT ops.TestRun (Kind, TestNo, Env, Passed, RunUtc, NotesJson, RecordedBy) VALUES (''PC_CHECK'', 0, ''PAPER'', 1, SYSUTCDATETIME(), N''{}'', N''ravni'');', N'engine_test';
EXEC t8.expect N'The environment must be a known one', 547,
 N'INSERT ops.TestRun (Kind, TestNo, Env, Passed, RunUtc, NotesJson, RecordedBy) VALUES (''PC_CHECK'', 1, ''DEMO'', 1, SYSUTCDATETIME(), N''{}'', N''ravni'');', N'engine_test';
EXEC t8.expect N'Notes must be valid JSON', 547,
 N'INSERT ops.TestRun (Kind, TestNo, Env, Passed, RunUtc, NotesJson, RecordedBy) VALUES (''PC_CHECK'', 1, ''PAPER'', 1, SYSUTCDATETIME(), N''{not json'', N''ravni'');', N'engine_test';
EXEC t8.expect N'Engine cannot UPDATE a test result', 229,
 N'UPDATE ops.TestRun SET Passed = 1;', N'engine_test';
EXEC t8.expect N'Engine cannot DELETE a test result', 229,
 N'DELETE ops.TestRun;', N'engine_test';
EXEC t8.expect N'Nobody changes a test result', 51000,
 N'UPDATE ops.TestRun SET Passed = 1;';
EXEC t8.expect N'Nobody deletes a test result', 51000,
 N'DELETE ops.TestRun;';
EXEC t8.expect N'The report role cannot read test results, like the rest of ops', 229,
 N'DECLARE @n INT = (SELECT COUNT(*) FROM ops.TestRun);', N'report_test';
GO
/* ------------------------------------------------------------ 5. the engine is denied by name, whatever a later grant says */
EXEC t8.assert_that N'UPDATE and DELETE are denied to the engine on the three tables by name',
 N'(SELECT COUNT(*) FROM sys.database_permissions AS p WHERE p.class = 1 AND p.state = ''D'' AND p.permission_name IN (''UPDATE'', ''DELETE'') AND p.grantee_principal_id = DATABASE_PRINCIPAL_ID(N''app_engine'') AND p.major_id IN (OBJECT_ID(N''trd.ManualHolding''), OBJECT_ID(N''trd.SimShadow''), OBJECT_ID(N''ops.TestRun''))) = 6';
GO
/* ------------------------------------------------------------ report */
UPDATE r SET Actual = -2, Msg = CONCAT(N'expected ', h.Hit, N' but got: ', r.Msg)
FROM t8.Result AS r JOIN t8.ExpectedHit AS h ON h.Name = r.Name
WHERE r.Expected = r.Actual AND CHARINDEX(h.Hit, ISNULL(r.Msg, N'')) = 0;
SELECT Id, CASE WHEN Expected = Actual THEN 'PASS' ELSE 'FAIL' END AS Result, Expected, Actual, Name,
       CASE WHEN Expected = Actual THEN NULL ELSE Msg END AS Detail
FROM t8.Result ORDER BY Id;
SELECT SUM(CASE WHEN Expected = Actual THEN 1 ELSE 0 END) AS Passed, SUM(CASE WHEN Expected <> Actual THEN 1 ELSE 0 END) AS Failed, COUNT(*) AS Total,
       (SELECT COUNT(*) FROM t8.ExpectedHit) AS NamedRuleChecks FROM t8.Result;
IF EXISTS (SELECT 1 FROM t8.Result WHERE Expected <> Actual) THROW 50001, 'Some Phase 4 table tests failed.', 1;
GO
