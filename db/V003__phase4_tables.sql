/* V003__phase4_tables.sql : what Phase 4 adds to the database (Stage 5, B60). The blueprint calls this migration
   "V002"; that number went to the engine's restart tables, so it is V003 here.
   Applied by `tradingctl migrate` as a db_owner login. Batches are separated by GO.

   1. trd.TR_Promotion_OpenDiffs: a promotion is refused while a reconciliation difference is open in the account it
      comes from, counted here from trd.ReconciliationDiff and not taken from the number the API sends (Doc 12, 12.9).
   2. trd.ManualHolding: shares you hold yourself in a bot's account at IBKR (Stage 4 review, finding 6). Append-only:
      one row each time you mark or change them, and the latest row for an account and stock counts. A quantity of 0
      says you hold none any more. trd.vManualHolding gives that latest row.
   3. trd.SimShadow: for a Paper or Live order, what the simulator predicted next to what IBKR did (Doc 9, 9.10).
      One row an order, written once the order has ended, never changed.
   4. ops.TestRun: one row for each run of a Paper plan test, a kill drill or a PC check (Doc 13, 13.8 and 13.9).
      Never changed; a rerun adds a row, and ops.vLatestTestRun gives the latest run of each test. */
SET ANSI_NULLS ON;
SET QUOTED_IDENTIFIER ON;
GO

/* ---------------------------------------------------------------- 1. promotions count the open differences */
CREATE TRIGGER trd.TR_Promotion_OpenDiffs ON trd.Promotion AFTER INSERT AS
BEGIN
    SET NOCOUNT ON;
    IF EXISTS (
        SELECT 1
        FROM inserted AS i
        JOIN trd.Bot AS b ON b.BotId = i.FromBotId
        JOIN trd.ReconciliationRun AS r ON r.AccountId = b.AccountId
        JOIN trd.ReconciliationDiff AS d ON d.RunId = r.RunId
        WHERE d.ResolvedUtc IS NULL)
        THROW 51050, 'TR_Promotion_OpenDiffs: a reconciliation difference is open in the account this promotion comes from.', 1;
END;
GO

/* ---------------------------------------------------------------- 2. shares you hold yourself */
CREATE TABLE trd.ManualHolding (
    Seq             BIGINT IDENTITY(1,1) NOT NULL,
    ManualHoldingId UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_ManualHolding_Id DEFAULT NEWID(),
    AccountId       UNIQUEIDENTIFIER NOT NULL,
    Env             VARCHAR(7)     NOT NULL,
    InstrumentId    UNIQUEIDENTIFIER NOT NULL,
    Qty             DECIMAL(18,4)  NOT NULL,            -- the shares that are yours now; 0 = none any more
    MarkedBy        NVARCHAR(64)   NOT NULL,
    Note            NVARCHAR(400)  NULL,
    CreatedUtc      DATETIME2(3)   NOT NULL CONSTRAINT DF_ManualHolding_Created DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_ManualHolding PRIMARY KEY NONCLUSTERED (ManualHoldingId),
    CONSTRAINT FK_ManualHolding_Account FOREIGN KEY (AccountId, Env) REFERENCES trd.Account (AccountId, Env),
    CONSTRAINT FK_ManualHolding_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT CK_ManualHolding_Env CHECK (Env IN ('PAPER','LIVE')),   -- a Virtual account has no shares at IBKR
    CONSTRAINT CK_ManualHolding_Qty CHECK (Qty >= 0)
);
CREATE UNIQUE CLUSTERED INDEX CX_ManualHolding ON trd.ManualHolding (Seq);
CREATE INDEX IX_ManualHolding_Latest ON trd.ManualHolding (AccountId, InstrumentId, Seq DESC) INCLUDE (Qty);
GO
CREATE TRIGGER trd.TR_ManualHolding_AppendOnly ON trd.ManualHolding INSTEAD OF UPDATE, DELETE AS
BEGIN SET NOCOUNT ON; THROW 51000, 'This table is append-only.', 1; END;
GO
CREATE VIEW trd.vManualHolding AS
SELECT AccountId, Env, InstrumentId, Qty, MarkedBy, Note, CreatedUtc, ManualHoldingId
FROM (SELECT h.*, ROW_NUMBER() OVER (PARTITION BY h.AccountId, h.InstrumentId ORDER BY h.Seq DESC) AS rn
      FROM trd.ManualHolding AS h) AS x
WHERE x.rn = 1;
GO

/* ---------------------------------------------------------------- 3. the simulator's prediction next to the real fill */
CREATE TABLE trd.SimShadow (
    Seq                   BIGINT IDENTITY(1,1) NOT NULL,
    IntentId              UNIQUEIDENTIFIER NOT NULL,
    Env                   VARCHAR(7)     NOT NULL,
    SimModelVersion       VARCHAR(16)    NOT NULL,
    PredictedFirstFillUtc DATETIME2(3)   NULL,
    PredictedQty          DECIMAL(18,4)  NOT NULL,      -- 0 = the simulator predicted no fill
    PredictedAvgPrice     DECIMAL(18,6)  NULL,
    PredictedBasis        VARCHAR(12)    NULL,          -- the rule that made the first predicted fill (Doc 9, 9.4)
    ActualFirstFillUtc    DATETIME2(3)   NULL,
    ActualQty             DECIMAL(18,4)  NOT NULL,      -- 0 = IBKR filled nothing
    ActualAvgPrice        DECIMAL(18,6)  NULL,
    CreatedUtc            DATETIME2(3)   NOT NULL CONSTRAINT DF_SimShadow_Created DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_SimShadow PRIMARY KEY NONCLUSTERED (IntentId),
    CONSTRAINT FK_SimShadow_Intent FOREIGN KEY (IntentId, Env) REFERENCES trd.OrderIntent (IntentId, Env),
    CONSTRAINT CK_SimShadow_Env CHECK (Env IN ('PAPER','LIVE')),       -- in Virtual the simulator's fill is the fill
    CONSTRAINT CK_SimShadow_Predicted CHECK (
        (PredictedQty = 0 AND PredictedFirstFillUtc IS NULL AND PredictedAvgPrice IS NULL AND PredictedBasis IS NULL)
     OR (PredictedQty > 0 AND PredictedFirstFillUtc IS NOT NULL AND PredictedAvgPrice IS NOT NULL AND PredictedAvgPrice > 0
         AND PredictedBasis IS NOT NULL)),
    CONSTRAINT CK_SimShadow_Actual CHECK (
        (ActualQty = 0 AND ActualFirstFillUtc IS NULL AND ActualAvgPrice IS NULL)
     OR (ActualQty > 0 AND ActualFirstFillUtc IS NOT NULL AND ActualAvgPrice IS NOT NULL AND ActualAvgPrice > 0)),
    CONSTRAINT CK_SimShadow_Basis CHECK (PredictedBasis IS NULL
        OR PredictedBasis IN ('Marketable','PriceCame','TradeThrough','Queue','Stop','BarReplay'))
);
CREATE UNIQUE CLUSTERED INDEX CX_SimShadow ON trd.SimShadow (Seq);
GO
CREATE TRIGGER trd.TR_SimShadow_AppendOnly ON trd.SimShadow INSTEAD OF UPDATE, DELETE AS
BEGIN SET NOCOUNT ON; THROW 51000, 'This table is append-only.', 1; END;
GO

/* ---------------------------------------------------------------- 4. test results */
CREATE TABLE ops.TestRun (
    Seq        BIGINT IDENTITY(1,1) NOT NULL,
    TestRunId  UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_TestRun_Id DEFAULT NEWID(),
    Kind       VARCHAR(10)    NOT NULL,
    TestNo     INT            NOT NULL,
    Env        VARCHAR(7)     NOT NULL,
    Passed     BIT            NOT NULL,
    RunUtc     DATETIME2(3)   NOT NULL,                 -- when the test was run
    NotesJson  NVARCHAR(MAX)  NOT NULL CONSTRAINT DF_TestRun_Notes DEFAULT N'{}',
    RecordedBy NVARCHAR(64)   NOT NULL,                 -- your user name, or SYSTEM for what tradingd measures itself
    CreatedUtc DATETIME2(3)   NOT NULL CONSTRAINT DF_TestRun_Created DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_TestRun PRIMARY KEY NONCLUSTERED (TestRunId),
    CONSTRAINT CK_TestRun_Kind CHECK (Kind IN ('PAPER_PLAN','KILL_DRILL','PC_CHECK')),
    CONSTRAINT CK_TestRun_TestNo CHECK (TestNo > 0),
    CONSTRAINT CK_TestRun_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_TestRun_Json CHECK (ISJSON(NotesJson) = 1)
);
CREATE UNIQUE CLUSTERED INDEX CX_TestRun ON ops.TestRun (Seq);
CREATE INDEX IX_TestRun_Latest ON ops.TestRun (Kind, TestNo, Env, Seq DESC) INCLUDE (Passed, RunUtc);
GO
CREATE TRIGGER ops.TR_TestRun_AppendOnly ON ops.TestRun INSTEAD OF UPDATE, DELETE AS
BEGIN SET NOCOUNT ON; THROW 51000, 'This table is append-only.', 1; END;
GO
CREATE VIEW ops.vLatestTestRun AS
SELECT Kind, TestNo, Env, Passed, RunUtc, NotesJson, RecordedBy, CreatedUtc, TestRunId
FROM (SELECT t.*, ROW_NUMBER() OVER (PARTITION BY t.Kind, t.TestNo, t.Env ORDER BY t.Seq DESC) AS rn
      FROM ops.TestRun AS t) AS x
WHERE x.rn = 1;
GO

/* ---------------------------------------------------------------- permissions
   The schema-level grants in V001 already let the engine read and insert. These three are append-only for it too. */
DENY UPDATE, DELETE ON trd.ManualHolding TO app_engine;
DENY UPDATE, DELETE ON trd.SimShadow TO app_engine;
DENY UPDATE, DELETE ON ops.TestRun TO app_engine;
GO
