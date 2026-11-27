/* T001__constraints.sql : behaviour tests for V001__baseline.sql.
   Run as a sysadmin against a throw-away copy of the database:
     sqlcmd -S <server> -d TradingTest -b -I -i T001__constraints.sql
   Each test records the error number it expected and the one it got. 0 means success.
   547 = CHECK or FOREIGN KEY violation, 2601 = unique index, 2627 = unique constraint or key,
   229 = permission denied, 51000-51040 = the schema's own THROW numbers. */
SET NOCOUNT ON;
SET XACT_ABORT OFF;
GO
CREATE SCHEMA tst AUTHORIZATION dbo;
GO
CREATE TABLE tst.Result (Id INT IDENTITY PRIMARY KEY, Name NVARCHAR(200) NOT NULL, Expected INT NOT NULL, Actual INT NOT NULL, Msg NVARCHAR(2000) NULL);
GO
/* The constraint or object each expected failure must name, so a test cannot pass by tripping the wrong rule. */
CREATE TABLE tst.ExpectedHit (Name NVARCHAR(200) NOT NULL PRIMARY KEY, Hit NVARCHAR(128) NOT NULL);
INSERT tst.ExpectedHit (Name, Hit) VALUES
 (N'Virtual bot cannot point at the Paper account', N'FK_Bot_Account'),
 (N'Live bot needs a Paper parent', N'CK_Bot_Lineage'),
 (N'Live bot cannot be promoted straight from Virtual', N'CK_Bot_Lineage'),
 (N'Lineage env must match the parent bot''s real env', N'FK_Bot_PromotedFrom'),
 (N'Paper account code must look like a paper account', N'CK_Account_Broker'),
 (N'Live account code cannot be a paper code', N'CK_Account_Broker'),
 (N'Virtual account needs starting capital', N'CK_Account_Broker'),
 (N'A broker account code is registered once', N'UX_Account_BrokerCode'),
 (N'Risk decision cannot cite another account''s limits', N'FK_RiskDecision_Limits'),
 (N'Intent needs an APPROVE decision (REJECT cited)', N'FK_Intent_ApprovedRisk'),
 (N'Virtual intent cannot cite a Paper approval', N'FK_Intent_ApprovedRisk'),
 (N'Approval for AAPL cannot be used for MSFT', N'FK_Intent_ApprovedRisk'),
 (N'Long-only: an entry cannot be a SELL', N'CK_Intent_LongOnly'),
 (N'Entries are DAY orders', N'CK_Intent_EntryIsDay'),
 (N'One approval allows one entry', N'UX_Intent_OneEntryPerApproval'),
 (N'Protective stop must be a stop order', N'CK_Intent_StopType'),
 (N'No IBKR order id for a Virtual intent', N'CK_BrokerOrder_Env'),
 (N'Paper broker order must carry a paper account code', N'CK_BrokerOrder_Code'),
 (N'Broker order env must match its intent', N'FK_BrokerOrder_Intent'),
 (N'Order id is saved once per intent', N'PK_BrokerOrder'),
 (N'Simulated fill cannot be recorded in Paper', N'CK_Execution_Source'),
 (N'Broker fill cannot be recorded in Virtual', N'CK_Execution_Source'),
 (N'Fill must match its intent''s stock', N'FK_Execution_Intent'),
 (N'A replayed execId is rejected', N'UQ_Execution_Ref'),
 (N'Virtual fill without its simulator version is rejected', N'CK_Execution_Source'),
 (N'No deposits into a Paper account', N'CK_Ledger_FakeMoney'),
 (N'A BUY must debit cash', N'CK_Ledger_Signs'),
 (N'No broker sync rows in Virtual', N'CK_Ledger_BrokerSync'),
 (N'Ledger row cannot cite another environment''s fill', N'FK_Ledger_Execution'),
 (N'No short positions', N'CK_Position_LongOnly'),
 (N'One position row per account and stock', N'PK_Position'),
 (N'A stock has one owning bot per account', N'PK_SymbolOwner'),
 (N'Order state must match its intent''s account', N'FK_OrderState_Intent'),
 (N'Engine cannot UPDATE the cash ledger', N'CashLedger'),
 (N'Engine cannot DELETE executions', N'Execution'),
 (N'Engine cannot DELETE risk decisions', N'RiskDecision'),
 (N'Engine cannot write the audit table directly', N'AuditLog'),
 (N'Engine cannot UPDATE an audit row', N'AuditLog'),
 (N'Report role cannot read password hashes', N'AppUser'),
 (N'Report role cannot write', N'CashLedger'),
 (N'Engine can purge old bars only through the procedure', N'Bar5s'),
 (N'Back-dated EffectiveFromUtc is rejected', N'CK_Limits_Effective'),
 (N'Risk per trade above 5% is out of range', N'CK_Limits_Pct'),
 (N'Telegram cannot resume', N'CK_Halt_TelegramHaltsOnly'),
 (N'Promotion must go Virtual to Paper or Paper to Live', N'CK_Promotion_Path'),
 (N'No promotion while reconciliation differences are open', N'CK_Promotion_NoOpenDiffs'),
 (N'AI effort must be a known level', N'CK_AiCall_Effort'),
 (N'AI budget alerts must be ordered', N'CK_Budget_Alerts'),
 (N'Settings must be valid JSON', N'CK_Settings_Json'),
 (N'Only Argon2id hashes are stored', N'CK_AppUser_Hashes'),
 (N'Bar with high below low is rejected', N'CK_Bar5s_Ohlc');
GO
CREATE USER engine_test WITHOUT LOGIN;
ALTER ROLE app_engine ADD MEMBER engine_test;
CREATE USER report_test WITHOUT LOGIN;
ALTER ROLE app_report ADD MEMBER report_test;
GO
/* Run @sql (optionally as a database user) and record the error number it raised. */
CREATE PROCEDURE tst.expect @name NVARCHAR(200), @expected INT, @sql NVARCHAR(MAX), @as SYSNAME = NULL AS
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
    INSERT tst.Result (Name, Expected, Actual, Msg) VALUES (@name, @expected, @actual, @msg);
END;
GO
/* Evaluate a scalar condition; 0 = true, -1 = false. */
CREATE PROCEDURE tst.assert_that @name NVARCHAR(200), @condition NVARCHAR(MAX) AS
BEGIN
    SET NOCOUNT ON;
    DECLARE @ok BIT = 0, @sql NVARCHAR(MAX) = N'SELECT @ok = CASE WHEN ' + @condition + N' THEN 1 ELSE 0 END;';
    BEGIN TRY
        EXEC sys.sp_executesql @sql, N'@ok BIT OUTPUT', @ok = @ok OUTPUT;
        INSERT tst.Result (Name, Expected, Actual, Msg) VALUES (@name, 0, CASE WHEN @ok = 1 THEN 0 ELSE -1 END, CASE WHEN @ok = 1 THEN NULL ELSE @condition END);
    END TRY
    BEGIN CATCH
        INSERT tst.Result (Name, Expected, Actual, Msg) VALUES (@name, 0, ERROR_NUMBER(), ERROR_MESSAGE());
    END CATCH;
END;
GO
/* A future EffectiveFromUtc gets 5 extra seconds: the trigger reads the clock a moment after this INSERT, so a raise timed at
   exactly 15 minutes is refused about 2% of the time (T004 and Doc 7). The API adds the same margin. */
CREATE PROCEDURE tst.add_limits @Id UNIQUEIDENTIFIER = NULL, @AccountId UNIQUEIDENTIFIER, @Env VARCHAR(7), @Risk DECIMAL(5,2) = 0.50,
    @EffectiveOffsetMin INT = 0, @CreatedOffsetMin INT = NULL AS
BEGIN
    SET NOCOUNT ON;
    DECLARE @now DATETIME2(3) = SYSUTCDATETIME();
    INSERT trd.RiskLimitSet (RiskLimitSetId, AccountId, Env, RiskPerTradePct, MaxPositionPct, MaxStrategySharePct, MaxOpenPositions,
        MaxTradesPerDay, MaxOrdersPerMinute, MaxDailyLossPct, MaxDrawdownPct, MaxOvernightExposurePct, MaxOrderValueCad, MaxHoldingDays,
        MinPrice, MaxSpreadBps, MaxParticipationPct, AllowWeekendHolds, HoldThroughEarnings, EntryCutoffMinutes, EffectiveFromUtc, CreatedUtc, CreatedBy)
    VALUES (ISNULL(@Id, NEWID()), @AccountId, @Env, @Risk, 20, 50, 5, 20, 10, 2, 10, 50, 5000, 5, 5, 30, 5, 0, 0, 15,
        DATEADD(SECOND, IIF(@EffectiveOffsetMin > 0, 5, 0), DATEADD(MINUTE, @EffectiveOffsetMin, SYSUTCDATETIME())), DATEADD(MINUTE, ISNULL(@CreatedOffsetMin, 0), @now), N'test');
END;
GO
CREATE PROCEDURE tst.add_intent @IntentId UNIQUEIDENTIFIER, @AccountId UNIQUEIDENTIFIER, @Env VARCHAR(7), @BotId UNIQUEIDENTIFIER,
    @InstrumentId UNIQUEIDENTIFIER, @RiskDecisionId UNIQUEIDENTIFIER, @Purpose VARCHAR(8) = 'ENTRY', @Side VARCHAR(4) = 'BUY',
    @Qty DECIMAL(18,4) = 10, @OrderType VARCHAR(8) = 'LMT', @Limit DECIMAL(18,6) = 100, @Stop DECIMAL(18,6) = NULL,
    @Tif VARCHAR(4) = 'DAY', @Parent UNIQUEIDENTIFIER = NULL AS
BEGIN
    SET NOCOUNT ON;
    INSERT trd.OrderIntent (IntentId, AccountId, Env, BotId, InstrumentId, ParentIntentId, Purpose, Side, Qty, OrderType, LimitPrice, StopPrice,
        TimeInForce, StrategyId, RiskDecisionId, Reason)
    VALUES (@IntentId, @AccountId, @Env, @BotId, @InstrumentId, @Parent, @Purpose, @Side, @Qty, @OrderType, @Limit, @Stop, @Tif,
        '00000000-0000-0000-0004-000000000001', @RiskDecisionId, N'test');
END;
GO

/* ------------------------------------------------------------ fixtures */
INSERT ref.Instrument (InstrumentId, Symbol, PrimaryExchange, Currency, IbkrConId, Name, MinTick) VALUES
 ('00000000-0000-0000-0001-000000000001', 'AAPL', 'NASDAQ', 'USD', 265598, N'Apple Inc', 0.01),
 ('00000000-0000-0000-0001-000000000002', 'MSFT', 'NASDAQ', 'USD', 272093, N'Microsoft Corp', 0.01);
INSERT ref.Strategy (StrategyId, Code, Version, Horizon, Description, EnvelopeJson, DefaultParamsJson, CodeHash) VALUES
 ('00000000-0000-0000-0004-000000000001', 'ORB', 1, 'INTRADAY', N'Opening range breakout', N'{"or_minutes":{"min":5,"max":30}}', N'{"or_minutes":15}', HASHBYTES('SHA2_256', 'orb-v1'));
INSERT trd.Account (AccountId, Env, Name, BrokerAccountCode, StartingCapital) VALUES
 ('00000000-0000-0000-0002-000000000001', 'VIRTUAL', N'Virtual', NULL, 10000),
 ('00000000-0000-0000-0002-000000000002', 'PAPER',   N'Paper',   'DU1234567', NULL),
 ('00000000-0000-0000-0002-000000000003', 'LIVE',    N'Live',    'U7654321', NULL);
INSERT trd.Bot (BotId, AccountId, Env, Name) VALUES
 ('00000000-0000-0000-0003-000000000001', '00000000-0000-0000-0002-000000000001', 'VIRTUAL', N'Virtual bot');
INSERT trd.Bot (BotId, AccountId, Env, Name, PromotedFromBotId, PromotedFromEnv) VALUES
 ('00000000-0000-0000-0003-000000000002', '00000000-0000-0000-0002-000000000002', 'PAPER', N'Paper bot', '00000000-0000-0000-0003-000000000001', 'VIRTUAL');
INSERT trd.Bot (BotId, AccountId, Env, Name, PromotedFromBotId, PromotedFromEnv) VALUES
 ('00000000-0000-0000-0003-000000000003', '00000000-0000-0000-0002-000000000003', 'LIVE', N'Live bot', '00000000-0000-0000-0003-000000000002', 'PAPER');
EXEC tst.add_limits @Id = '00000000-0000-0000-0005-000000000001', @AccountId = '00000000-0000-0000-0002-000000000001', @Env = 'VIRTUAL', @Risk = 1.00;
EXEC tst.add_limits @Id = '00000000-0000-0000-0005-000000000002', @AccountId = '00000000-0000-0000-0002-000000000002', @Env = 'PAPER', @Risk = 0.50;
EXEC tst.add_limits @Id = '00000000-0000-0000-0005-000000000003', @AccountId = '00000000-0000-0000-0002-000000000003', @Env = 'LIVE', @Risk = 0.25;
INSERT trd.RiskDecision (RiskDecisionId, AccountId, Env, BotId, InstrumentId, IsEntry, Outcome, RequestedQty, ApprovedQty, FailedRule, ChecksJson, RiskLimitSetId, EngineVersion) VALUES
 ('00000000-0000-0000-0006-000000000001', '00000000-0000-0000-0002-000000000001', 'VIRTUAL', '00000000-0000-0000-0003-000000000001', '00000000-0000-0000-0001-000000000001', 1, 'APPROVE', 10, 10, NULL, N'[]', '00000000-0000-0000-0005-000000000001', 'risk-1.0.0'),
 ('00000000-0000-0000-0006-000000000002', '00000000-0000-0000-0002-000000000001', 'VIRTUAL', '00000000-0000-0000-0003-000000000001', '00000000-0000-0000-0001-000000000001', 1, 'REJECT', 10, NULL, 'R07_MAX_POSITION', N'[]', '00000000-0000-0000-0005-000000000001', 'risk-1.0.0'),
 ('00000000-0000-0000-0006-000000000003', '00000000-0000-0000-0002-000000000002', 'PAPER', '00000000-0000-0000-0003-000000000002', '00000000-0000-0000-0001-000000000001', 1, 'APPROVE', 10, 10, NULL, N'[]', '00000000-0000-0000-0005-000000000002', 'risk-1.0.0'),
 ('00000000-0000-0000-0006-000000000004', '00000000-0000-0000-0002-000000000001', 'VIRTUAL', '00000000-0000-0000-0003-000000000001', '00000000-0000-0000-0001-000000000001', 0, 'APPROVE', 10, 10, NULL, N'[]', '00000000-0000-0000-0005-000000000001', 'risk-1.0.0');
GO

/* ------------------------------------------------------------ 1. environment isolation */
EXEC tst.expect N'Virtual bot cannot point at the Paper account', 547,
 N'INSERT trd.Bot (AccountId, Env, Name) VALUES (''00000000-0000-0000-0002-000000000002'', ''VIRTUAL'', N''x'');';
EXEC tst.expect N'Live bot needs a Paper parent', 547,
 N'INSERT trd.Bot (AccountId, Env, Name) VALUES (''00000000-0000-0000-0002-000000000003'', ''LIVE'', N''x'');';
EXEC tst.expect N'Live bot cannot be promoted straight from Virtual', 547,
 N'INSERT trd.Bot (AccountId, Env, Name, PromotedFromBotId, PromotedFromEnv) VALUES (''00000000-0000-0000-0002-000000000003'', ''LIVE'', N''x'', ''00000000-0000-0000-0003-000000000001'', ''VIRTUAL'');';
EXEC tst.expect N'Lineage env must match the parent bot''s real env', 547,
 N'INSERT trd.Bot (AccountId, Env, Name, PromotedFromBotId, PromotedFromEnv) VALUES (''00000000-0000-0000-0002-000000000003'', ''LIVE'', N''x'', ''00000000-0000-0000-0003-000000000001'', ''PAPER'');';
EXEC tst.expect N'Paper account code must look like a paper account', 547,
 N'INSERT trd.Account (Env, Name, BrokerAccountCode) VALUES (''PAPER'', N''x'', ''U1111111'');';
EXEC tst.expect N'Live account code cannot be a paper code', 547,
 N'INSERT trd.Account (Env, Name, BrokerAccountCode) VALUES (''LIVE'', N''x'', ''DU1111111'');';
EXEC tst.expect N'Virtual account needs starting capital', 547,
 N'INSERT trd.Account (Env, Name, StartingCapital) VALUES (''VIRTUAL'', N''x'', 0);';
EXEC tst.expect N'A broker account code is registered once', 2601,
 N'INSERT trd.Account (Env, Name, BrokerAccountCode) VALUES (''PAPER'', N''dup'', ''DU1234567'');';
EXEC tst.expect N'Risk decision cannot cite another account''s limits', 547,
 N'INSERT trd.RiskDecision (AccountId, Env, InstrumentId, IsEntry, Outcome, RequestedQty, ApprovedQty, ChecksJson, RiskLimitSetId, EngineVersion)
   VALUES (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0001-000000000001'', 1, ''APPROVE'', 1, 1, N''[]'', ''00000000-0000-0000-0005-000000000002'', ''t'');';
GO
/* ------------------------------------------------------------ 2. the outbox needs a matching approval */
EXEC tst.expect N'Intent needs an APPROVE decision (REJECT cited)', 547,
 N'EXEC tst.add_intent ''00000000-0000-0000-0007-0000000000A1'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000001'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0006-000000000002'';';
EXEC tst.expect N'Virtual intent cannot cite a Paper approval', 547,
 N'EXEC tst.add_intent ''00000000-0000-0000-0007-0000000000A2'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000001'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0006-000000000003'';';
EXEC tst.expect N'Approval for AAPL cannot be used for MSFT', 547,
 N'EXEC tst.add_intent ''00000000-0000-0000-0007-0000000000A3'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000001'', ''00000000-0000-0000-0001-000000000002'', ''00000000-0000-0000-0006-000000000001'';';
EXEC tst.expect N'Intent cannot exceed the approved quantity', 51040,
 N'EXEC tst.add_intent ''00000000-0000-0000-0007-0000000000A4'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000001'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0006-000000000001'', @Qty = 11;';
EXEC tst.expect N'Entry cannot use an exit approval', 51040,
 N'EXEC tst.add_intent ''00000000-0000-0000-0007-0000000000A5'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000001'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0006-000000000004'';';
EXEC tst.expect N'Long-only: an entry cannot be a SELL', 547,
 N'EXEC tst.add_intent ''00000000-0000-0000-0007-0000000000A6'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000001'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0006-000000000001'', @Side = ''SELL'';';
EXEC tst.expect N'Entries are DAY orders', 547,
 N'EXEC tst.add_intent ''00000000-0000-0000-0007-0000000000A7'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000001'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0006-000000000001'', @Tif = ''GTC'';';
EXEC tst.expect N'Valid Virtual entry intent is accepted', 0,
 N'EXEC tst.add_intent ''00000000-0000-0000-0007-000000000001'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000001'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0006-000000000001'';';
EXEC tst.expect N'One approval allows one entry', 2601,
 N'EXEC tst.add_intent ''00000000-0000-0000-0007-0000000000A8'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000001'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0006-000000000001'';';
EXEC tst.expect N'Protective stop must be a stop order', 547,
 N'EXEC tst.add_intent ''00000000-0000-0000-0007-0000000000A9'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000001'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0006-000000000001'',
    @Purpose = ''STOP'', @Side = ''SELL'', @OrderType = ''LMT'', @Tif = ''GTC'', @Parent = ''00000000-0000-0000-0007-000000000001'';';
EXEC tst.expect N'Bracket stop child (GTC) is accepted', 0,
 N'EXEC tst.add_intent ''00000000-0000-0000-0007-000000000003'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000001'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0006-000000000001'',
    @Purpose = ''STOP'', @Side = ''SELL'', @OrderType = ''STP'', @Limit = NULL, @Stop = 95, @Tif = ''GTC'', @Parent = ''00000000-0000-0000-0007-000000000001'';';
EXEC tst.expect N'Valid Paper entry intent is accepted', 0,
 N'EXEC tst.add_intent ''00000000-0000-0000-0007-000000000002'', ''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0003-000000000002'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0006-000000000003'';';
GO
/* ------------------------------------------------------------ 3. broker orders and executions */
EXEC tst.expect N'No IBKR order id for a Virtual intent', 547,
 N'INSERT trd.BrokerOrder (IntentId, Env, BrokerAccountCode, ClientId, BrokerOrderId) VALUES (''00000000-0000-0000-0007-000000000001'', ''VIRTUAL'', ''DU1234567'', 11, 1);';
EXEC tst.expect N'Paper broker order must carry a paper account code', 547,
 N'INSERT trd.BrokerOrder (IntentId, Env, BrokerAccountCode, ClientId, BrokerOrderId) VALUES (''00000000-0000-0000-0007-000000000002'', ''PAPER'', ''U7654321'', 11, 1);';
EXEC tst.expect N'Broker order env must match its intent', 547,
 N'INSERT trd.BrokerOrder (IntentId, Env, BrokerAccountCode, ClientId, BrokerOrderId) VALUES (''00000000-0000-0000-0007-000000000002'', ''LIVE'', ''U7654321'', 21, 1);';
EXEC tst.expect N'Paper broker order is accepted', 0,
 N'INSERT trd.BrokerOrder (IntentId, Env, BrokerAccountCode, ClientId, BrokerOrderId) VALUES (''00000000-0000-0000-0007-000000000002'', ''PAPER'', ''DU1234567'', 11, 1001);';
EXEC tst.expect N'Order id is saved once per intent', 2627,
 N'INSERT trd.BrokerOrder (IntentId, Env, BrokerAccountCode, ClientId, BrokerOrderId) VALUES (''00000000-0000-0000-0007-000000000002'', ''PAPER'', ''DU1234567'', 11, 1002);';
EXEC tst.expect N'Simulated fill cannot be recorded in Paper', 547,
 N'INSERT trd.Execution (IntentId, AccountId, Env, InstrumentId, Side, Qty, Price, Currency, Source, ExecRef, ExecUtc, SimModelVersion)
   VALUES (''00000000-0000-0000-0007-000000000002'', ''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0001-000000000001'', ''BUY'', 10, 100, ''USD'', ''SIMULATED'', ''SIM-1'', SYSUTCDATETIME(), ''sim-1'');';
EXEC tst.expect N'Broker fill cannot be recorded in Virtual', 547,
 N'INSERT trd.Execution (IntentId, AccountId, Env, InstrumentId, Side, Qty, Price, Currency, Source, ExecRef, ExecUtc)
   VALUES (''00000000-0000-0000-0007-000000000001'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0001-000000000001'', ''BUY'', 10, 100, ''USD'', ''BROKER'', ''0000e0d5.1.01'', SYSUTCDATETIME());';
EXEC tst.expect N'Fill must match its intent''s stock', 547,
 N'INSERT trd.Execution (IntentId, AccountId, Env, InstrumentId, Side, Qty, Price, Currency, Source, ExecRef, ExecUtc)
   VALUES (''00000000-0000-0000-0007-000000000002'', ''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0001-000000000002'', ''BUY'', 10, 100, ''USD'', ''BROKER'', ''0000e0d5.6575a0c3.01.01'', SYSUTCDATETIME());';
EXEC tst.expect N'Paper broker fill is accepted', 0,
 N'INSERT trd.Execution (ExecutionId, IntentId, AccountId, Env, InstrumentId, Side, Qty, Price, Currency, Source, ExecRef, ExecUtc)
   VALUES (''00000000-0000-0000-0008-000000000001'', ''00000000-0000-0000-0007-000000000002'', ''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0001-000000000001'', ''BUY'', 10, 100, ''USD'', ''BROKER'', ''0000e0d5.6575a0c3.01.01'', SYSUTCDATETIME());';
EXEC tst.expect N'A replayed execId is rejected', 2627,
 N'INSERT trd.Execution (IntentId, AccountId, Env, InstrumentId, Side, Qty, Price, Currency, Source, ExecRef, ExecUtc)
   VALUES (''00000000-0000-0000-0007-000000000002'', ''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0001-000000000001'', ''BUY'', 10, 100, ''USD'', ''BROKER'', ''0000e0d5.6575a0c3.01.01'', SYSUTCDATETIME());';
EXEC tst.expect N'Correction (same base execId, new suffix) is accepted', 0,
 N'INSERT trd.Execution (ExecutionId, IntentId, AccountId, Env, InstrumentId, Side, Qty, Price, Currency, Source, ExecRef, CorrectsExecutionId, ExecUtc)
   VALUES (''00000000-0000-0000-0008-000000000002'', ''00000000-0000-0000-0007-000000000002'', ''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''00000000-0000-0000-0001-000000000001'', ''BUY'', 10, 100.05, ''USD'', ''BROKER'', ''0000e0d5.6575a0c3.01.02'', ''00000000-0000-0000-0008-000000000001'', SYSUTCDATETIME());';
EXEC tst.assert_that N'Correction shares the base execId', N'(SELECT COUNT(DISTINCT ExecRefBase) FROM trd.Execution WHERE Env = ''PAPER'') = 1 AND (SELECT MAX(ExecRefBase) FROM trd.Execution WHERE Env = ''PAPER'') = ''0000e0d5.6575a0c3.01''';
EXEC tst.assert_that N'Only the correction counts', N'(SELECT COUNT(*) FROM trd.vEffectiveExecution WHERE Env = ''PAPER'') = 1 AND (SELECT Price FROM trd.vEffectiveExecution WHERE Env = ''PAPER'') = 100.05';
EXEC tst.expect N'Virtual fill without its simulator version is rejected', 547,
 N'INSERT trd.Execution (IntentId, AccountId, Env, InstrumentId, Side, Qty, Price, Currency, Source, ExecRef, ExecUtc)
   VALUES (''00000000-0000-0000-0007-000000000001'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0001-000000000001'', ''BUY'', 10, 100, ''USD'', ''SIMULATED'', ''SIM-A'', SYSUTCDATETIME());';
EXEC tst.expect N'Virtual simulated fill is accepted', 0,
 N'INSERT trd.Execution (ExecutionId, IntentId, AccountId, Env, InstrumentId, Side, Qty, Price, Currency, Source, ExecRef, ExecUtc, SimModelVersion, BidAtFill, AskAtFill)
   VALUES (''00000000-0000-0000-0008-000000000003'', ''00000000-0000-0000-0007-000000000001'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0001-000000000001'', ''BUY'', 10, 100.02, ''USD'', ''SIMULATED'', ''SIM-00000000-0000-0000-0008-000000000003'', SYSUTCDATETIME(), ''sim-1.0'', 99.99, 100.01);';
GO
/* ------------------------------------------------------------ 4. cash ledger and balances */
EXEC tst.expect N'No deposits into a Paper account', 547,
 N'INSERT trd.CashLedger (AccountId, Env, Currency, Amount, EntryType) VALUES (''00000000-0000-0000-0002-000000000002'', ''PAPER'', ''CAD'', 1000, ''DEPOSIT'');';
EXEC tst.expect N'A BUY must debit cash', 547,
 N'INSERT trd.CashLedger (AccountId, Env, Currency, Amount, EntryType, ExecutionId) VALUES (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''USD'', 1000.20, ''BUY'', ''00000000-0000-0000-0008-000000000003'');';
EXEC tst.expect N'No broker sync rows in Virtual', 547,
 N'INSERT trd.CashLedger (AccountId, Env, Currency, Amount, EntryType) VALUES (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''USD'', 1, ''BROKER_SYNC'');';
EXEC tst.expect N'Ledger row cannot cite another environment''s fill', 547,
 N'INSERT trd.CashLedger (AccountId, Env, Currency, Amount, EntryType, ExecutionId) VALUES (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''USD'', -1000, ''BUY'', ''00000000-0000-0000-0008-000000000002'');';
EXEC tst.expect N'Virtual deposit, FX conversion, buy and commission are accepted (as the engine)', 0,
 N'INSERT trd.CashLedger (AccountId, Env, Currency, Amount, EntryType, Note) VALUES (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''CAD'', 10000, ''DEPOSIT'', N''start'');
   INSERT trd.FxConversion (FxConversionId, AccountId, Env, FromCurrency, ToCurrency, FromAmount, ToAmount, Rate, RateSource, FeeAmount, FeeCurrency, Reason, IntentId, ConvertedUtc)
   VALUES (''00000000-0000-0000-0009-000000000001'', ''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''CAD'', ''USD'', 1400, 1000, 0.71428571, ''IBKR_QUOTE'', 2.00, ''USD'', ''AUTO_FOR_ORDER'', ''00000000-0000-0000-0007-000000000001'', SYSUTCDATETIME());
   INSERT trd.CashLedger (AccountId, Env, Currency, Amount, EntryType, FxConversionId) VALUES
     (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''CAD'', -1400, ''FX_CONVERT'', ''00000000-0000-0000-0009-000000000001''),
     (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''USD'', 1000, ''FX_CONVERT'', ''00000000-0000-0000-0009-000000000001''),
     (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''USD'', -2.00, ''FX_FEE'', ''00000000-0000-0000-0009-000000000001'');
   INSERT trd.CashLedger (AccountId, Env, Currency, Amount, EntryType, ExecutionId) VALUES
     (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''USD'', -1000.20, ''BUY'', ''00000000-0000-0000-0008-000000000003''),
     (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''USD'', -1.00, ''COMMISSION'', ''00000000-0000-0000-0008-000000000003'');', N'engine_test';
EXEC tst.assert_that N'Indexed view balance (NOEXPAND): CAD 8600.00', N'(SELECT Balance FROM trd.vCashBalance WITH (NOEXPAND) WHERE AccountId = ''00000000-0000-0000-0002-000000000001'' AND Currency = ''CAD'') = 8600.00';
EXEC tst.assert_that N'Indexed view balance (NOEXPAND): USD -3.20', N'(SELECT Balance FROM trd.vCashBalance WITH (NOEXPAND) WHERE AccountId = ''00000000-0000-0000-0002-000000000001'' AND Currency = ''USD'') = -3.20';
EXEC tst.assert_that N'Indexed view agrees with the ledger', N'NOT EXISTS (SELECT AccountId, Env, Currency, SUM(Amount) FROM trd.CashLedger GROUP BY AccountId, Env, Currency
   EXCEPT SELECT AccountId, Env, Currency, Balance FROM trd.vCashBalance WITH (NOEXPAND))';
GO
/* ------------------------------------------------------------ 5. positions and ownership */
EXEC tst.expect N'No short positions', 547,
 N'INSERT trd.Position (AccountId, Env, InstrumentId, OwnerBotId, Qty, AvgCost, AcbCad, Currency, OpenedUtc, LastExecutionUtc, UpdatedUtc)
   VALUES (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0001-000000000002'', ''00000000-0000-0000-0003-000000000001'', -5, 100, 700, ''USD'', SYSUTCDATETIME(), SYSUTCDATETIME(), SYSUTCDATETIME());';
EXEC tst.expect N'Position upsert by the engine is accepted', 0,
 N'INSERT trd.Position (AccountId, Env, InstrumentId, OwnerBotId, Qty, AvgCost, AcbCad, Currency, OpenedUtc, LastExecutionUtc, UpdatedUtc)
   VALUES (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0003-000000000001'', 10, 100.12, 1401.68, ''USD'', SYSUTCDATETIME(), SYSUTCDATETIME(), SYSUTCDATETIME());
   UPDATE trd.Position SET ProtectiveStop = 95, UpdatedUtc = SYSUTCDATETIME() WHERE AccountId = ''00000000-0000-0000-0002-000000000001'' AND InstrumentId = ''00000000-0000-0000-0001-000000000001'';', N'engine_test';
EXEC tst.expect N'One position row per account and stock', 2627,
 N'INSERT trd.Position (AccountId, Env, InstrumentId, OwnerBotId, Qty, AvgCost, AcbCad, Currency, OpenedUtc, LastExecutionUtc, UpdatedUtc)
   VALUES (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0003-000000000001'', 1, 100, 140, ''USD'', SYSUTCDATETIME(), SYSUTCDATETIME(), SYSUTCDATETIME());';
EXEC tst.expect N'First owner of a stock is accepted', 0,
 N'INSERT trd.SymbolOwner (AccountId, Env, InstrumentId, BotId) VALUES (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0003-000000000001'');';
EXEC tst.expect N'A stock has one owning bot per account', 2627,
 N'INSERT trd.SymbolOwner (AccountId, Env, InstrumentId, BotId) VALUES (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0001-000000000001'', ''00000000-0000-0000-0003-000000000001'');';
EXEC tst.expect N'Order state projection insert and update by the engine', 0,
 N'INSERT trd.OrderState (IntentId, Env, AccountId, InstrumentId, Status, CurrentQty, CurrentLimitPrice, LastEventSeq, UpdatedUtc)
   VALUES (''00000000-0000-0000-0007-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0002-000000000001'', ''00000000-0000-0000-0001-000000000001'', ''WORKING'', 10, 100, 1, SYSUTCDATETIME());
   UPDATE trd.OrderState SET Status = ''FILLED'', FilledQty = 10, AvgFillPrice = 100.02, UpdatedUtc = SYSUTCDATETIME() WHERE IntentId = ''00000000-0000-0000-0007-000000000001'';', N'engine_test';
EXEC tst.expect N'Order state must match its intent''s account', 547,
 N'INSERT trd.OrderState (IntentId, Env, AccountId, InstrumentId, Status, CurrentQty, LastEventSeq, UpdatedUtc)
   VALUES (''00000000-0000-0000-0007-000000000003'', ''VIRTUAL'', ''00000000-0000-0000-0002-000000000002'', ''00000000-0000-0000-0001-000000000001'', ''WORKING'', 10, 1, SYSUTCDATETIME());';
GO
/* ------------------------------------------------------------ 6. append-only tables and permissions */
EXEC tst.expect N'Engine cannot UPDATE the cash ledger', 229, N'UPDATE trd.CashLedger SET Amount = 1 WHERE 1 = 0;', N'engine_test';
EXEC tst.expect N'Engine cannot DELETE executions', 229, N'DELETE trd.Execution WHERE 1 = 0;', N'engine_test';
EXEC tst.expect N'Engine cannot DELETE risk decisions', 229, N'DELETE trd.RiskDecision WHERE 1 = 0;', N'engine_test';
EXEC tst.expect N'Even dbo cannot UPDATE the cash ledger (trigger)', 51000, N'UPDATE trd.CashLedger SET Note = N''x'';';
EXEC tst.expect N'Even dbo cannot DELETE an order intent (trigger)', 51000, N'DELETE trd.OrderIntent WHERE IntentId = ''00000000-0000-0000-0007-000000000003'';';
EXEC tst.expect N'Engine cannot write the audit table directly', 229,
 N'INSERT ops.AuditLog (AuditId, OccurredUtc, Actor, Action, PrevHash, RowHash) VALUES (NEWID(), SYSUTCDATETIME(), ''SYSTEM'', ''x'', 0x00, 0x00);', N'engine_test';
EXEC tst.expect N'Engine appends audit rows through the procedure', 0,
 N'EXEC ops.usp_AppendAudit @Actor = ''USER'', @Action = ''LIMITS_CHANGED'', @Env = ''PAPER'', @EntityType = ''RiskLimitSet'', @DetailsJson = N''{"riskPerTradePct":0.5}'';
   EXEC ops.usp_AppendAudit @Actor = ''AI'', @Action = ''ASSIGNMENT_APPLIED'', @Env = ''VIRTUAL'', @DetailsJson = N''{"symbol":"AAPL","strategy":"ORB"}'';
   EXEC ops.usp_AppendAudit @Actor = ''TELEGRAM'', @Action = ''HALT'', @DetailsJson = N''{"scope":"ALL"}'';', N'engine_test';
EXEC tst.expect N'Engine cannot UPDATE an audit row', 229, N'UPDATE ops.AuditLog SET Action = ''x'' WHERE 1 = 0;', N'engine_test';
EXEC tst.expect N'Report role cannot read password hashes', 229, N'SELECT COUNT(*) FROM ops.AppUser;', N'report_test';
EXEC tst.expect N'Report role cannot write', 229,
 N'INSERT trd.CashLedger (AccountId, Env, Currency, Amount, EntryType) VALUES (''00000000-0000-0000-0002-000000000001'', ''VIRTUAL'', ''CAD'', 1, ''DEPOSIT'');', N'report_test';
EXEC tst.expect N'Report role can read trades', 0, N'SELECT COUNT(*) FROM trd.Trade;', N'report_test';
EXEC tst.expect N'Engine can purge old bars only through the procedure', 229, N'DELETE md.Bar5s WHERE 1 = 0;', N'engine_test';
GO
/* ------------------------------------------------------------ 7. audit chain */
DECLARE @bad BIGINT, @rows BIGINT, @last BINARY(32);
EXEC ops.usp_VerifyAuditChain @FirstBadSeq = @bad OUTPUT, @RowsChecked = @rows OUTPUT, @LastHash = @last OUTPUT;
INSERT tst.Result (Name, Expected, Actual, Msg) VALUES (N'Audit chain verifies (3 rows, no bad row)', 0,
    CASE WHEN @bad IS NULL AND @rows = 3 THEN 0 ELSE -1 END, CONCAT('bad=', @bad, ' rows=', @rows));
GO
BEGIN TRANSACTION;
    DISABLE TRIGGER ops.TR_AuditLog_AppendOnly ON ops.AuditLog;
    UPDATE ops.AuditLog SET DetailsJson = N'{"riskPerTradePct":5.0}' WHERE Seq = 1;
    ENABLE TRIGGER ops.TR_AuditLog_AppendOnly ON ops.AuditLog;
    DECLARE @bad BIGINT, @rows BIGINT, @last BINARY(32);
    EXEC ops.usp_VerifyAuditChain @FirstBadSeq = @bad OUTPUT, @RowsChecked = @rows OUTPUT, @LastHash = @last OUTPUT;
ROLLBACK TRANSACTION;
INSERT tst.Result (Name, Expected, Actual, Msg) VALUES (N'Edited audit row is detected (even by a sysadmin bypass)', 0, CASE WHEN @bad = 1 THEN 0 ELSE -1 END, CONCAT('bad=', @bad));
GO
BEGIN TRANSACTION;
    DISABLE TRIGGER ops.TR_AuditLog_AppendOnly ON ops.AuditLog;
    DELETE ops.AuditLog WHERE Seq = 2;
    ENABLE TRIGGER ops.TR_AuditLog_AppendOnly ON ops.AuditLog;
    DECLARE @bad BIGINT, @rows BIGINT, @last BINARY(32);
    EXEC ops.usp_VerifyAuditChain @FirstBadSeq = @bad OUTPUT, @RowsChecked = @rows OUTPUT, @LastHash = @last OUTPUT;
ROLLBACK TRANSACTION;
INSERT tst.Result (Name, Expected, Actual, Msg) VALUES (N'Deleted audit row is detected', 0, CASE WHEN @bad = 3 THEN 0 ELSE -1 END, CONCAT('bad=', @bad));
GO
EXEC tst.assert_that N'Chain intact again after the rollbacks', N'(SELECT COUNT(*) FROM ops.AuditLog) = 3';
GO
/* ------------------------------------------------------------ 8. risk limits cooling-off */
EXEC tst.expect N'Paper: raising a limit with immediate effect is blocked', 51010,
 N'EXEC tst.add_limits @AccountId = ''00000000-0000-0000-0002-000000000002'', @Env = ''PAPER'', @Risk = 1.00;';
EXEC tst.expect N'Live: raising a limit with immediate effect is blocked', 51010,
 N'EXEC tst.add_limits @AccountId = ''00000000-0000-0000-0002-000000000003'', @Env = ''LIVE'', @Risk = 0.30;';
EXEC tst.expect N'Paper: raising a limit effective in 15 minutes is accepted', 0,
 N'EXEC tst.add_limits @AccountId = ''00000000-0000-0000-0002-000000000002'', @Env = ''PAPER'', @Risk = 1.00, @EffectiveOffsetMin = 15;';
EXEC tst.assert_that N'Pending raise is not effective yet', N'(SELECT RiskPerTradePct FROM trd.vEffectiveRiskLimits WHERE AccountId = ''00000000-0000-0000-0002-000000000002'') = 0.50';
EXEC tst.expect N'Paper: lowering a limit is immediate', 0,
 N'EXEC tst.add_limits @AccountId = ''00000000-0000-0000-0002-000000000002'', @Env = ''PAPER'', @Risk = 0.40;';
EXEC tst.assert_that N'Lowering is effective at once', N'(SELECT RiskPerTradePct FROM trd.vEffectiveRiskLimits WHERE AccountId = ''00000000-0000-0000-0002-000000000002'') = 0.40';
EXEC tst.expect N'Virtual: raising a limit is immediate', 0,
 N'EXEC tst.add_limits @AccountId = ''00000000-0000-0000-0002-000000000001'', @Env = ''VIRTUAL'', @Risk = 2.00;';
EXEC tst.expect N'Back-dated CreatedUtc cannot dodge the cooling-off', 51011,
 N'EXEC tst.add_limits @AccountId = ''00000000-0000-0000-0002-000000000002'', @Env = ''PAPER'', @Risk = 1.00, @EffectiveOffsetMin = -5, @CreatedOffsetMin = -20;';
EXEC tst.expect N'Back-dated EffectiveFromUtc is rejected', 547,
 N'EXEC tst.add_limits @AccountId = ''00000000-0000-0000-0002-000000000002'', @Env = ''PAPER'', @Risk = 0.30, @EffectiveOffsetMin = -60;';
EXEC tst.expect N'Risk per trade above 5% is out of range', 547,
 N'EXEC tst.add_limits @AccountId = ''00000000-0000-0000-0002-000000000001'', @Env = ''VIRTUAL'', @Risk = 6.00;';
GO
/* ------------------------------------------------------------ 9. halts, promotions, AI, settings, users */
EXEC tst.expect N'Telegram can halt', 0, N'INSERT ops.TradingHalt (Scope, Action, Actor, Reason) VALUES (''ALL'', ''HALT'', ''TELEGRAM'', N''/halt'');', N'engine_test';
EXEC tst.expect N'Telegram cannot resume', 547, N'INSERT ops.TradingHalt (Scope, Action, Actor, Reason) VALUES (''ALL'', ''RESUME'', ''TELEGRAM'', N''/resume'');', N'engine_test';
EXEC tst.assert_that N'Halt state survives as the latest row', N'(SELECT Action FROM ops.vTradingHalt WHERE Scope = ''ALL'') = ''HALT''';
EXEC tst.expect N'Promotion must go Virtual to Paper or Paper to Live', 547,
 N'INSERT trd.Promotion (FromBotId, FromEnv, ToBotId, ToEnv, GateResultsJson, OpenReconDiffs, DecidedBy) VALUES (''00000000-0000-0000-0003-000000000001'', ''VIRTUAL'', ''00000000-0000-0000-0003-000000000003'', ''LIVE'', N''{}'', 0, N''ravni'');';
EXEC tst.expect N'No promotion while reconciliation differences are open', 547,
 N'INSERT trd.Promotion (FromBotId, FromEnv, ToBotId, ToEnv, GateResultsJson, OpenReconDiffs, DecidedBy) VALUES (''00000000-0000-0000-0003-000000000002'', ''PAPER'', ''00000000-0000-0000-0003-000000000003'', ''LIVE'', N''{}'', 2, N''ravni'');';
EXEC tst.expect N'Paper to Live promotion record is accepted', 0,
 N'INSERT trd.Promotion (FromBotId, FromEnv, ToBotId, ToEnv, GateResultsJson, OpenReconDiffs, DecidedBy) VALUES (''00000000-0000-0000-0003-000000000002'', ''PAPER'', ''00000000-0000-0000-0003-000000000003'', ''LIVE'', N''{"paperDays":25}'', 0, N''ravni'');';
EXEC tst.expect N'AI effort must be a known level', 547,
 N'INSERT ai.[Call] (BotId, Env, Purpose, ModelRequested, Effort, RequestHash, Outcome, StartedUtc) VALUES (''00000000-0000-0000-0003-000000000001'', ''VIRTUAL'', ''MORNING'', ''claude-opus-5-5'', ''ultra'', 0x01, ''OK'', SYSUTCDATETIME());';
EXEC tst.expect N'AI budget alerts must be ordered', 547,
 N'INSERT ai.BudgetPolicy (MonthlyCapUsd, AlertPct1, AlertPct2, EffectiveFromUtc, CreatedBy) VALUES (30, 80, 50, SYSUTCDATETIME(), N''ravni'');';
EXEC tst.expect N'AI budget policy (USD 30, 50% and 80%) is accepted', 0,
 N'INSERT ai.BudgetPolicy (MonthlyCapUsd, AlertPct1, AlertPct2, EffectiveFromUtc, CreatedBy) VALUES (30, 50, 80, SYSUTCDATETIME(), N''ravni'');';
EXEC tst.expect N'Settings must be valid JSON', 547,
 N'INSERT ops.SettingsVersion (Scope, SettingsJson, EffectiveFromUtc, CreatedBy) VALUES (''GLOBAL'', N''{not json'', SYSUTCDATETIME(), N''ravni'');';
EXEC tst.expect N'Only Argon2id hashes are stored', 547,
 N'INSERT ops.AppUser (Username, PasswordHash, PinHash) VALUES (N''ravni'', ''plaintext'', ''$argon2id$v=19$m=19456,t=2,p=1$x$y'');';
EXEC tst.expect N'Bar with high below low is rejected', 547,
 N'INSERT md.Bar5s (InstrumentId, BarStartUtc, [Open], High, Low, [Close], Volume, PriceLabel) VALUES (''00000000-0000-0000-0001-000000000001'', ''2026-11-25T15:00:00'', 100, 99, 101, 100, 10, ''LIVE'');';
GO
/* ------------------------------------------------------------ 10. bar retention */
INSERT md.Bar5s (InstrumentId, BarStartUtc, [Open], High, Low, [Close], Volume, PriceLabel)
SELECT '00000000-0000-0000-0001-000000000001', DATEADD(SECOND, 5 * n, DATEADD(DAY, d, CAST(CAST(SYSUTCDATETIME() AS DATE) AS DATETIME2(0)))), 100, 101, 99, 100.5, 1000, 'LIVE'
FROM (VALUES (-100), (-1)) AS days(d) CROSS JOIN (SELECT TOP (10) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS n FROM sys.objects) AS x;
EXEC tst.expect N'Retention below 30 days is refused', 51030, N'EXEC md.usp_PurgeBar5s @KeepDays = 10;', N'engine_test';
EXEC tst.expect N'Purge (90 days) runs as the engine', 0, N'EXEC md.usp_PurgeBar5s @KeepDays = 90;', N'engine_test';
EXEC tst.assert_that N'Purge removed only bars older than 90 days', N'(SELECT COUNT(*) FROM md.Bar5s) = 10 AND (SELECT MIN(BarStartUtc) FROM md.Bar5s) > DATEADD(DAY, -2, SYSUTCDATETIME())';
GO
/* ------------------------------------------------------------ report */
UPDATE r SET Actual = -2, Msg = CONCAT(N'expected ', h.Hit, N' but got: ', r.Msg)
FROM tst.Result AS r JOIN tst.ExpectedHit AS h ON h.Name = r.Name
WHERE r.Expected = r.Actual AND CHARINDEX(h.Hit, ISNULL(r.Msg, N'')) = 0;
SELECT Id, CASE WHEN Expected = Actual THEN 'PASS' ELSE 'FAIL' END AS Result, Expected, Actual, Name,
       CASE WHEN Expected = Actual THEN NULL ELSE Msg END AS Detail
FROM tst.Result ORDER BY Id;
SELECT SUM(CASE WHEN Expected = Actual THEN 1 ELSE 0 END) AS Passed, SUM(CASE WHEN Expected <> Actual THEN 1 ELSE 0 END) AS Failed, COUNT(*) AS Total,
       (SELECT COUNT(*) FROM tst.ExpectedHit) AS NamedRuleChecks FROM tst.Result;
IF EXISTS (SELECT 1 FROM tst.Result WHERE Expected <> Actual) THROW 50001, 'Some schema tests failed.', 1;
GO
