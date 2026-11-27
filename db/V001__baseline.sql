/* V001__baseline.sql : Trading platform baseline schema (SQL Server 2025)
   Applied by `tradingctl migrate` as a db_owner login. Batches are separated by GO.
   Conventions: UTC DATETIME2 columns end in Utc; money DECIMAL(19,4); prices DECIMAL(18,6);
   quantities DECIMAL(18,4); every environment-scoped row carries Env, and foreign keys
   include (Id, Env) so a row can never point at another environment's account, bot or order. */
SET ANSI_NULLS ON;
SET QUOTED_IDENTIFIER ON;
GO
CREATE SCHEMA ref AUTHORIZATION dbo;
GO
CREATE SCHEMA md AUTHORIZATION dbo;
GO
CREATE SCHEMA trd AUTHORIZATION dbo;
GO
CREATE SCHEMA ai AUTHORIZATION dbo;
GO
CREATE SCHEMA ops AUTHORIZATION dbo;
GO

/* ---------------------------------------------------------------- ref: reference data */
CREATE TABLE ref.Instrument (
    InstrumentId     UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Instrument_Id DEFAULT NEWID(),
    Symbol           VARCHAR(16)   NOT NULL,
    PrimaryExchange  VARCHAR(16)   NOT NULL,
    Currency         CHAR(3)       NOT NULL,
    SecType          VARCHAR(8)    NOT NULL CONSTRAINT DF_Instrument_SecType DEFAULT 'STK',
    IbkrConId        BIGINT        NULL,
    Name             NVARCHAR(200) NULL,
    MinTick          DECIMAL(18,6) NULL,
    IsActive         BIT           NOT NULL CONSTRAINT DF_Instrument_IsActive DEFAULT 1,
    CreatedUtc       DATETIME2(3)  NOT NULL CONSTRAINT DF_Instrument_Created DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_Instrument PRIMARY KEY CLUSTERED (InstrumentId),
    CONSTRAINT UQ_Instrument_Listing UNIQUE (Symbol, PrimaryExchange, Currency, SecType),
    CONSTRAINT CK_Instrument_SecType CHECK (SecType IN ('STK','CASH')),
    CONSTRAINT CK_Instrument_Currency CHECK (Currency IN ('USD','CAD'))
);
CREATE UNIQUE INDEX UX_Instrument_ConId ON ref.Instrument (IbkrConId) WHERE IbkrConId IS NOT NULL;
GO
CREATE TABLE ref.TradingSession (
    CalendarCode     VARCHAR(8)    NOT NULL,          -- XNYS for US stocks
    TradingDate      DATE          NOT NULL,          -- exchange-local date
    SessionType      VARCHAR(12)   NOT NULL,
    OpenUtc          DATETIME2(0)  NULL,
    CloseUtc         DATETIME2(0)  NULL,
    CalendarVersion  VARCHAR(16)   NOT NULL,
    IbkrConfirmedUtc DATETIME2(0)  NULL,              -- set when IBKR trading hours agreed
    CONSTRAINT PK_TradingSession PRIMARY KEY (CalendarCode, TradingDate),
    CONSTRAINT CK_TradingSession_Type CHECK (SessionType IN ('REGULAR','EARLY_CLOSE','HOLIDAY')),
    CONSTRAINT CK_TradingSession_Times CHECK (
        (SessionType = 'HOLIDAY' AND OpenUtc IS NULL AND CloseUtc IS NULL)
     OR (SessionType <> 'HOLIDAY' AND OpenUtc IS NOT NULL AND CloseUtc > OpenUtc))
);
GO
CREATE TABLE ref.Strategy (
    StrategyId        UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Strategy_Id DEFAULT NEWID(),
    Code              VARCHAR(32)    NOT NULL,
    Version           INT            NOT NULL,
    Horizon           VARCHAR(8)     NOT NULL,
    Description       NVARCHAR(400)  NOT NULL,
    EnvelopeJson      NVARCHAR(MAX)  NOT NULL,
    DefaultParamsJson NVARCHAR(MAX)  NOT NULL,
    CodeHash          BINARY(32)     NOT NULL,        -- hash of the implementation; a change needs a new Version
    IsEnabled         BIT            NOT NULL CONSTRAINT DF_Strategy_Enabled DEFAULT 1,
    CreatedUtc        DATETIME2(3)   NOT NULL CONSTRAINT DF_Strategy_Created DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_Strategy PRIMARY KEY (StrategyId),
    CONSTRAINT UQ_Strategy_CodeVersion UNIQUE (Code, Version),
    CONSTRAINT CK_Strategy_Version CHECK (Version >= 1),
    CONSTRAINT CK_Strategy_Horizon CHECK (Horizon IN ('INTRADAY','MULTIDAY')),
    CONSTRAINT CK_Strategy_Envelope CHECK (ISJSON(EnvelopeJson) = 1),
    CONSTRAINT CK_Strategy_Defaults CHECK (ISJSON(DefaultParamsJson) = 1)
);
GO
CREATE TABLE ref.Watchlist (
    WatchlistId  UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Watchlist_Id DEFAULT NEWID(),
    Name         NVARCHAR(100) NOT NULL,
    CreatedUtc   DATETIME2(3)  NOT NULL CONSTRAINT DF_Watchlist_Created DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_Watchlist PRIMARY KEY (WatchlistId),
    CONSTRAINT UQ_Watchlist_Name UNIQUE (Name)
);
CREATE TABLE ref.WatchlistItem (
    WatchlistId  UNIQUEIDENTIFIER NOT NULL,
    InstrumentId UNIQUEIDENTIFIER NOT NULL,
    AddedUtc     DATETIME2(3) NOT NULL CONSTRAINT DF_WatchlistItem_Added DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_WatchlistItem PRIMARY KEY (WatchlistId, InstrumentId),
    CONSTRAINT FK_WatchlistItem_List FOREIGN KEY (WatchlistId) REFERENCES ref.Watchlist (WatchlistId),
    CONSTRAINT FK_WatchlistItem_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId)
);
GO
CREATE TABLE ref.EarningsEvent (
    InstrumentId UNIQUEIDENTIFIER NOT NULL,
    EventDate    DATE           NOT NULL,          -- exchange-local date of the release
    Timing       VARCHAR(8)     NOT NULL,          -- BMO before open, AMC after close
    Source       VARCHAR(16)    NOT NULL,
    RetrievedUtc DATETIME2(3)   NOT NULL CONSTRAINT DF_Earnings_Retrieved DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_EarningsEvent PRIMARY KEY (InstrumentId, EventDate),
    CONSTRAINT FK_Earnings_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT CK_Earnings_Timing CHECK (Timing IN ('BMO','AMC','UNKNOWN'))
);
GO

/* ---------------------------------------------------------------- trd: accounts and bots */
CREATE TABLE trd.Account (
    AccountId         UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Account_Id DEFAULT NEWID(),
    Env               VARCHAR(7)     NOT NULL,
    Name              NVARCHAR(100)  NOT NULL,
    BaseCurrency      CHAR(3)        NOT NULL CONSTRAINT DF_Account_BaseCcy DEFAULT 'CAD',
    BrokerAccountCode VARCHAR(16)    NULL,
    StartingCapital   DECIMAL(19,4)  NULL,             -- Virtual only, in BaseCurrency
    Status            VARCHAR(12)    NOT NULL CONSTRAINT DF_Account_Status DEFAULT 'ACTIVE',
    CreatedUtc        DATETIME2(3)   NOT NULL CONSTRAINT DF_Account_Created DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_Account PRIMARY KEY (AccountId),
    CONSTRAINT UQ_Account_IdEnv UNIQUE (AccountId, Env),
    CONSTRAINT CK_Account_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Account_Status CHECK (Status IN ('ACTIVE','SUSPENDED','CLOSED')),
    CONSTRAINT CK_Account_BaseCcy CHECK (BaseCurrency IN ('CAD','USD')),
    CONSTRAINT CK_Account_Broker CHECK (
        (Env = 'VIRTUAL' AND BrokerAccountCode IS NULL AND StartingCapital > 0)
     OR (Env = 'PAPER'   AND BrokerAccountCode LIKE 'DU%' AND StartingCapital IS NULL)
     OR (Env = 'LIVE'    AND BrokerAccountCode IS NOT NULL AND BrokerAccountCode NOT LIKE 'DU%' AND StartingCapital IS NULL))
);
CREATE UNIQUE INDEX UX_Account_BrokerCode ON trd.Account (BrokerAccountCode) WHERE BrokerAccountCode IS NOT NULL;
GO
CREATE TABLE trd.Bot (
    BotId                UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Bot_Id DEFAULT NEWID(),
    AccountId            UNIQUEIDENTIFIER NOT NULL,
    Env                  VARCHAR(7)     NOT NULL,
    Name                 NVARCHAR(100)  NOT NULL,
    Status               VARCHAR(12)    NOT NULL CONSTRAINT DF_Bot_Status DEFAULT 'CREATED',
    AiAutonomy           VARCHAR(10)    NOT NULL CONSTRAINT DF_Bot_Autonomy DEFAULT 'AUTO',
    CapitalAllocationPct DECIMAL(5,2)   NOT NULL CONSTRAINT DF_Bot_Alloc DEFAULT 100.00,
    PromotedFromBotId    UNIQUEIDENTIFIER NULL,
    PromotedFromEnv      VARCHAR(7)     NULL,
    CreatedUtc           DATETIME2(3)   NOT NULL CONSTRAINT DF_Bot_Created DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_Bot PRIMARY KEY (BotId),
    CONSTRAINT UQ_Bot_IdEnv UNIQUE (BotId, Env),
    CONSTRAINT FK_Bot_Account FOREIGN KEY (AccountId, Env) REFERENCES trd.Account (AccountId, Env),
    CONSTRAINT FK_Bot_PromotedFrom FOREIGN KEY (PromotedFromBotId, PromotedFromEnv) REFERENCES trd.Bot (BotId, Env),
    CONSTRAINT CK_Bot_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Bot_Status CHECK (Status IN ('CREATED','VALIDATING','STARTING','RUNNING','PAUSED','STOPPED','ERROR','SUSPENDED')),
    CONSTRAINT CK_Bot_Autonomy CHECK (AiAutonomy IN ('OFF','RECOMMEND','AUTO')),
    CONSTRAINT CK_Bot_Alloc CHECK (CapitalAllocationPct > 0 AND CapitalAllocationPct <= 100),
    CONSTRAINT CK_Bot_Lineage CHECK (
        (Env = 'VIRTUAL' AND PromotedFromBotId IS NULL AND PromotedFromEnv IS NULL)
     OR (Env = 'PAPER'   AND ((PromotedFromBotId IS NULL AND PromotedFromEnv IS NULL) OR PromotedFromEnv = 'VIRTUAL'))
     OR (Env = 'LIVE'    AND PromotedFromBotId IS NOT NULL AND PromotedFromEnv = 'PAPER'))
);
GO
/* Universe: stocks a bot may monitor or trade. One-day or standing approvals. */
CREATE TABLE trd.ScannerSuggestion (
    SuggestionId  UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Suggestion_Id DEFAULT NEWID(),
    BotId         UNIQUEIDENTIFIER NOT NULL,
    Env           VARCHAR(7)     NOT NULL,
    TradingDate   DATE           NOT NULL,
    InstrumentId  UNIQUEIDENTIFIER NOT NULL,
    ScanCode      VARCHAR(40)    NOT NULL,
    ScanRank      INT            NOT NULL,
    MetricsJson   NVARCHAR(MAX)  NULL,
    Reason        NVARCHAR(400)  NOT NULL,
    Status        VARCHAR(18)    NOT NULL CONSTRAINT DF_Suggestion_Status DEFAULT 'PENDING',
    DecidedUtc    DATETIME2(3)   NULL,
    CreatedUtc    DATETIME2(3)   NOT NULL CONSTRAINT DF_Suggestion_Created DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_ScannerSuggestion PRIMARY KEY (SuggestionId),
    CONSTRAINT UQ_ScannerSuggestion_Day UNIQUE (BotId, TradingDate, InstrumentId),
    CONSTRAINT UQ_ScannerSuggestion_IdEnv UNIQUE (SuggestionId, Env),
    CONSTRAINT FK_Suggestion_Bot FOREIGN KEY (BotId, Env) REFERENCES trd.Bot (BotId, Env),
    CONSTRAINT FK_Suggestion_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT CK_Suggestion_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Suggestion_Status CHECK (Status IN ('PENDING','APPROVED_DAY','APPROVED_STANDING','REJECTED','EXPIRED')),
    CONSTRAINT CK_Suggestion_Metrics CHECK (MetricsJson IS NULL OR ISJSON(MetricsJson) = 1),
    CONSTRAINT CK_Suggestion_Decided CHECK ((Status = 'PENDING' AND DecidedUtc IS NULL) OR (Status <> 'PENDING' AND DecidedUtc IS NOT NULL))
);
GO
CREATE TABLE trd.UniverseEntry (
    UniverseEntryId UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Universe_Id DEFAULT NEWID(),
    BotId           UNIQUEIDENTIFIER NOT NULL,
    Env             VARCHAR(7)     NOT NULL,
    InstrumentId    UNIQUEIDENTIFIER NOT NULL,
    Scope           VARCHAR(8)     NOT NULL,          -- DAY or STANDING
    TradingDate     DATE           NULL,              -- the day, for DAY scope
    CanMonitor      BIT            NOT NULL CONSTRAINT DF_Universe_Monitor DEFAULT 1,
    CanTrade        BIT            NOT NULL CONSTRAINT DF_Universe_Trade DEFAULT 1,
    SuggestionId    UNIQUEIDENTIFIER NULL,
    ApprovedUtc     DATETIME2(3)   NOT NULL CONSTRAINT DF_Universe_Approved DEFAULT SYSUTCDATETIME(),
    RevokedUtc      DATETIME2(3)   NULL,
    CONSTRAINT PK_UniverseEntry PRIMARY KEY (UniverseEntryId),
    CONSTRAINT FK_Universe_Bot FOREIGN KEY (BotId, Env) REFERENCES trd.Bot (BotId, Env),
    CONSTRAINT FK_Universe_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT FK_Universe_Suggestion FOREIGN KEY (SuggestionId, Env) REFERENCES trd.ScannerSuggestion (SuggestionId, Env),
    CONSTRAINT CK_Universe_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Universe_Scope CHECK ((Scope = 'DAY' AND TradingDate IS NOT NULL) OR (Scope = 'STANDING' AND TradingDate IS NULL)),
    CONSTRAINT CK_Universe_TradeNeedsMonitor CHECK (CanTrade = 0 OR CanMonitor = 1)
);
CREATE UNIQUE INDEX UX_Universe_Standing ON trd.UniverseEntry (BotId, InstrumentId) WHERE Scope = 'STANDING' AND RevokedUtc IS NULL;
CREATE UNIQUE INDEX UX_Universe_Day ON trd.UniverseEntry (BotId, InstrumentId, TradingDate) WHERE Scope = 'DAY' AND RevokedUtc IS NULL;
GO

/* ---------------------------------------------------------------- ai: evaluations */
CREATE TABLE ai.BudgetPolicy (
    Seq              BIGINT IDENTITY(1,1) NOT NULL,
    BudgetPolicyId   UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Budget_Id DEFAULT NEWID(),
    MonthlyCapUsd    DECIMAL(10,2)  NOT NULL,
    AlertPct1        INT            NOT NULL,
    AlertPct2        INT            NOT NULL,
    EffectiveFromUtc DATETIME2(3)   NOT NULL,
    CreatedUtc       DATETIME2(3)   NOT NULL CONSTRAINT DF_Budget_Created DEFAULT SYSUTCDATETIME(),
    CreatedBy        NVARCHAR(64)   NOT NULL,
    Reason           NVARCHAR(400)  NULL,
    CONSTRAINT PK_BudgetPolicy PRIMARY KEY NONCLUSTERED (BudgetPolicyId),
    CONSTRAINT CK_Budget_Cap CHECK (MonthlyCapUsd > 0 AND MonthlyCapUsd <= 1000),
    CONSTRAINT CK_Budget_Alerts CHECK (AlertPct1 > 0 AND AlertPct1 < AlertPct2 AND AlertPct2 < 100)
);
CREATE UNIQUE CLUSTERED INDEX CX_BudgetPolicy ON ai.BudgetPolicy (Seq);
GO
CREATE TABLE ai.RegimeSnapshot (
    Seq          BIGINT IDENTITY(1,1) NOT NULL,
    SnapshotId   UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Regime_Id DEFAULT NEWID(),
    SnapshotUtc  DATETIME2(3)   NOT NULL,
    Regime       VARCHAR(16)    NOT NULL,
    FeaturesJson NVARCHAR(MAX)  NOT NULL,
    FeaturesHash BINARY(32)     NOT NULL,
    IsMaterialChange BIT        NOT NULL,
    ClassifierVersion VARCHAR(16) NOT NULL,
    CONSTRAINT PK_RegimeSnapshot PRIMARY KEY NONCLUSTERED (SnapshotId),
    CONSTRAINT CK_Regime_Code CHECK (Regime IN ('TREND_UP','TREND_DOWN','RANGE','HIGH_VOL','RISK_OFF','UNKNOWN')),
    CONSTRAINT CK_Regime_Json CHECK (ISJSON(FeaturesJson) = 1)
);
CREATE UNIQUE CLUSTERED INDEX CX_RegimeSnapshot ON ai.RegimeSnapshot (Seq);
GO
CREATE TABLE ai.[Call] (
    Seq              BIGINT IDENTITY(1,1) NOT NULL,
    AiCallId         UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_AiCall_Id DEFAULT NEWID(),
    BotId            UNIQUEIDENTIFIER NOT NULL,
    Env              VARCHAR(7)     NOT NULL,
    Purpose          VARCHAR(12)    NOT NULL,
    TriggerNote      NVARCHAR(200)  NULL,
    SnapshotId       UNIQUEIDENTIFIER NULL,
    ModelRequested   VARCHAR(64)    NOT NULL,
    ModelReturned    VARCHAR(64)    NULL,
    Effort           VARCHAR(8)     NOT NULL,
    RequestHash      BINARY(32)     NOT NULL,
    InputTokens      INT            NULL,
    OutputTokens     INT            NULL,
    CacheReadTokens  INT            NULL,
    CacheWriteTokens INT            NULL,
    CostUsd          DECIMAL(19,6)  NOT NULL CONSTRAINT DF_AiCall_Cost DEFAULT 0,
    HttpStatus       INT            NULL,
    StopReason       VARCHAR(24)    NULL,
    ProviderRequestId VARCHAR(64)   NULL,
    Outcome          VARCHAR(18)    NOT NULL,
    RequestJson      NVARCHAR(MAX)  NULL,
    ResponseJson     NVARCHAR(MAX)  NULL,
    StartedUtc       DATETIME2(3)   NOT NULL,
    FinishedUtc      DATETIME2(3)   NULL,
    CONSTRAINT PK_AiCall PRIMARY KEY NONCLUSTERED (AiCallId),
    CONSTRAINT UQ_AiCall_IdEnv UNIQUE (AiCallId, Env),
    CONSTRAINT FK_AiCall_Bot FOREIGN KEY (BotId, Env) REFERENCES trd.Bot (BotId, Env),
    CONSTRAINT FK_AiCall_Snapshot FOREIGN KEY (SnapshotId) REFERENCES ai.RegimeSnapshot (SnapshotId),
    CONSTRAINT CK_AiCall_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_AiCall_Purpose CHECK (Purpose IN ('MORNING','HOURLY','EVENT','HOLD_EXIT','DAILY_REVIEW')),
    CONSTRAINT CK_AiCall_Effort CHECK (Effort IN ('low','medium','high','xhigh','max')),
    CONSTRAINT CK_AiCall_Outcome CHECK (Outcome IN ('OK','SKIPPED_NO_CHANGE','SKIPPED_BUDGET','SKIPPED_SCHEDULE','REFUSAL','INVALID_SCHEMA','INVALID_ENVELOPE','TIMEOUT','HTTP_ERROR')),
    CONSTRAINT CK_AiCall_Cost CHECK (CostUsd >= 0),
    CONSTRAINT CK_AiCall_Tokens CHECK (ISNULL(InputTokens,0) >= 0 AND ISNULL(OutputTokens,0) >= 0 AND ISNULL(CacheReadTokens,0) >= 0 AND ISNULL(CacheWriteTokens,0) >= 0),
    CONSTRAINT CK_AiCall_Json CHECK ((RequestJson IS NULL OR ISJSON(RequestJson) = 1) AND (ResponseJson IS NULL OR ISJSON(ResponseJson) = 1))
);
CREATE UNIQUE CLUSTERED INDEX CX_AiCall ON ai.[Call] (Seq);
CREATE INDEX IX_AiCall_Started ON ai.[Call] (StartedUtc) INCLUDE (CostUsd, Outcome);
GO
CREATE TABLE ai.Decision (
    Seq            BIGINT IDENTITY(1,1) NOT NULL,
    AiDecisionId   UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_AiDecision_Id DEFAULT NEWID(),
    AiCallId       UNIQUEIDENTIFIER NOT NULL,
    BotId          UNIQUEIDENTIFIER NOT NULL,
    Env            VARCHAR(7)     NOT NULL,
    DecisionType   VARCHAR(12)    NOT NULL,
    Regime         VARCHAR(16)    NULL,
    Summary        NVARCHAR(2000) NOT NULL,
    Applied        BIT            NOT NULL,
    RejectedReason VARCHAR(64)    NULL,
    CreatedUtc     DATETIME2(3)   NOT NULL CONSTRAINT DF_AiDecision_Created DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_AiDecision PRIMARY KEY NONCLUSTERED (AiDecisionId),
    CONSTRAINT UQ_AiDecision_IdEnv UNIQUE (AiDecisionId, Env),
    CONSTRAINT FK_AiDecision_Call FOREIGN KEY (AiCallId, Env) REFERENCES ai.[Call] (AiCallId, Env),
    CONSTRAINT FK_AiDecision_Bot FOREIGN KEY (BotId, Env) REFERENCES trd.Bot (BotId, Env),
    CONSTRAINT CK_AiDecision_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_AiDecision_Type CHECK (DecisionType IN ('ASSIGNMENTS','HOLD_EXIT','REVIEW')),
    CONSTRAINT CK_AiDecision_Rejected CHECK ((Applied = 1 AND RejectedReason IS NULL) OR (Applied = 0 AND RejectedReason IS NOT NULL))
);
CREATE UNIQUE CLUSTERED INDEX CX_AiDecision ON ai.Decision (Seq);
GO
CREATE TABLE ai.DecisionItem (
    Seq           BIGINT IDENTITY(1,1) NOT NULL,
    AiDecisionId  UNIQUEIDENTIFIER NOT NULL,
    Env           VARCHAR(7)     NOT NULL,
    InstrumentId  UNIQUEIDENTIFIER NOT NULL,
    Action        VARCHAR(10)    NOT NULL,
    StrategyId    UNIQUEIDENTIFIER NULL,
    ParamsJson    NVARCHAR(MAX)  NULL,
    Confidence    DECIMAL(4,3)   NULL,
    Rationale     NVARCHAR(1000) NOT NULL,
    Accepted      BIT            NOT NULL,
    RejectReason  VARCHAR(64)    NULL,
    CONSTRAINT PK_AiDecisionItem PRIMARY KEY CLUSTERED (Seq),
    CONSTRAINT UQ_AiDecisionItem UNIQUE (AiDecisionId, InstrumentId, Action),
    CONSTRAINT FK_AiItem_Decision FOREIGN KEY (AiDecisionId, Env) REFERENCES ai.Decision (AiDecisionId, Env),
    CONSTRAINT FK_AiItem_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT FK_AiItem_Strategy FOREIGN KEY (StrategyId) REFERENCES ref.Strategy (StrategyId),
    CONSTRAINT CK_AiItem_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_AiItem_Action CHECK (Action IN ('ASSIGN','NO_TRADE','HOLD','EXIT')),
    CONSTRAINT CK_AiItem_Assign CHECK ((Action = 'ASSIGN' AND StrategyId IS NOT NULL AND ParamsJson IS NOT NULL) OR (Action <> 'ASSIGN' AND StrategyId IS NULL AND ParamsJson IS NULL)),
    CONSTRAINT CK_AiItem_Params CHECK (ParamsJson IS NULL OR ISJSON(ParamsJson) = 1),
    CONSTRAINT CK_AiItem_Confidence CHECK (Confidence IS NULL OR (Confidence >= 0 AND Confidence <= 1)),
    CONSTRAINT CK_AiItem_Reject CHECK ((Accepted = 1 AND RejectReason IS NULL) OR (Accepted = 0 AND RejectReason IS NOT NULL))
);
GO

/* ---------------------------------------------------------------- trd: strategy assignments and limits */
CREATE TABLE trd.StrategyAssignment (
    Seq          BIGINT IDENTITY(1,1) NOT NULL,
    AssignmentId UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Assignment_Id DEFAULT NEWID(),
    BotId        UNIQUEIDENTIFIER NOT NULL,
    Env          VARCHAR(7)     NOT NULL,
    InstrumentId UNIQUEIDENTIFIER NOT NULL,
    StrategyId   UNIQUEIDENTIFIER NULL,              -- NULL means no trade for this stock
    ParamsJson   NVARCHAR(MAX)  NULL,
    Source       VARCHAR(8)     NOT NULL,
    AiDecisionId UNIQUEIDENTIFIER NULL,
    Rationale    NVARCHAR(1000) NULL,
    EffectiveUtc DATETIME2(3)   NOT NULL CONSTRAINT DF_Assignment_Effective DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_StrategyAssignment PRIMARY KEY NONCLUSTERED (AssignmentId),
    CONSTRAINT UQ_StrategyAssignment_IdEnv UNIQUE (AssignmentId, Env),
    CONSTRAINT FK_Assignment_Bot FOREIGN KEY (BotId, Env) REFERENCES trd.Bot (BotId, Env),
    CONSTRAINT FK_Assignment_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT FK_Assignment_Strategy FOREIGN KEY (StrategyId) REFERENCES ref.Strategy (StrategyId),
    CONSTRAINT FK_Assignment_AiDecision FOREIGN KEY (AiDecisionId, Env) REFERENCES ai.Decision (AiDecisionId, Env),
    CONSTRAINT CK_Assignment_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Assignment_Source CHECK (Source IN ('AI','USER','DEFAULT')),
    CONSTRAINT CK_Assignment_Params CHECK (ParamsJson IS NULL OR ISJSON(ParamsJson) = 1),
    CONSTRAINT CK_Assignment_NoTrade CHECK ((StrategyId IS NULL AND ParamsJson IS NULL) OR (StrategyId IS NOT NULL AND ParamsJson IS NOT NULL)),
    CONSTRAINT CK_Assignment_AiLink CHECK ((Source = 'AI' AND AiDecisionId IS NOT NULL) OR (Source <> 'AI' AND AiDecisionId IS NULL))
);
CREATE UNIQUE CLUSTERED INDEX CX_StrategyAssignment ON trd.StrategyAssignment (Seq);
CREATE INDEX IX_Assignment_Current ON trd.StrategyAssignment (BotId, InstrumentId, Seq DESC) INCLUDE (StrategyId, EffectiveUtc);
GO
CREATE TABLE trd.RiskLimitSet (
    Seq                      BIGINT IDENTITY(1,1) NOT NULL,
    RiskLimitSetId           UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Limits_Id DEFAULT NEWID(),
    AccountId                UNIQUEIDENTIFIER NOT NULL,
    Env                      VARCHAR(7)     NOT NULL,
    RiskPerTradePct          DECIMAL(5,2)   NOT NULL,
    MaxPositionPct           DECIMAL(5,2)   NOT NULL,
    MaxStrategySharePct      DECIMAL(5,2)   NOT NULL,
    MaxOpenPositions         INT            NOT NULL,
    MaxTradesPerDay          INT            NOT NULL,
    MaxOrdersPerMinute       INT            NOT NULL,
    MaxDailyLossPct          DECIMAL(5,2)   NOT NULL,
    MaxDrawdownPct           DECIMAL(5,2)   NOT NULL,
    MaxOvernightExposurePct  DECIMAL(5,2)   NOT NULL,
    MaxOrderValueCad         DECIMAL(19,4)  NOT NULL,
    MaxHoldingDays           INT            NOT NULL,
    MinPrice                 DECIMAL(18,6)  NOT NULL,
    MaxSpreadBps             INT            NOT NULL,
    MaxParticipationPct      DECIMAL(5,2)   NOT NULL,
    AllowWeekendHolds        BIT            NOT NULL,
    HoldThroughEarnings      BIT            NOT NULL,
    EntryCutoffMinutes       INT            NOT NULL,
    EffectiveFromUtc         DATETIME2(3)   NOT NULL,
    CreatedUtc               DATETIME2(3)   NOT NULL CONSTRAINT DF_Limits_Created DEFAULT SYSUTCDATETIME(),
    CreatedBy                NVARCHAR(64)   NOT NULL,
    Reason                   NVARCHAR(400)  NULL,
    CONSTRAINT PK_RiskLimitSet PRIMARY KEY NONCLUSTERED (RiskLimitSetId),
    CONSTRAINT UQ_RiskLimitSet_Account UNIQUE (RiskLimitSetId, AccountId, Env),
    CONSTRAINT FK_Limits_Account FOREIGN KEY (AccountId, Env) REFERENCES trd.Account (AccountId, Env),
    CONSTRAINT CK_Limits_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Limits_Pct CHECK (RiskPerTradePct > 0 AND RiskPerTradePct <= 5
        AND MaxPositionPct > 0 AND MaxPositionPct <= 100 AND MaxStrategySharePct > 0 AND MaxStrategySharePct <= 100
        AND MaxDailyLossPct > 0 AND MaxDailyLossPct <= 50 AND MaxDrawdownPct > 0 AND MaxDrawdownPct <= 90
        AND MaxOvernightExposurePct >= 0 AND MaxOvernightExposurePct <= 100 AND MaxParticipationPct > 0 AND MaxParticipationPct <= 25),
    CONSTRAINT CK_Limits_Counts CHECK (MaxOpenPositions BETWEEN 1 AND 100 AND MaxTradesPerDay BETWEEN 1 AND 500
        AND MaxOrdersPerMinute BETWEEN 1 AND 60 AND MaxHoldingDays BETWEEN 1 AND 60 AND MaxSpreadBps BETWEEN 1 AND 1000
        AND EntryCutoffMinutes BETWEEN 0 AND 120),
    CONSTRAINT CK_Limits_Money CHECK (MaxOrderValueCad > 0 AND MinPrice >= 0),
    CONSTRAINT CK_Limits_Effective CHECK (EffectiveFromUtc >= DATEADD(SECOND, -5, CreatedUtc))
);
CREATE UNIQUE CLUSTERED INDEX CX_RiskLimitSet ON trd.RiskLimitSet (Seq);
CREATE INDEX IX_Limits_Account ON trd.RiskLimitSet (AccountId, Seq DESC) INCLUDE (EffectiveFromUtc);
GO
/* Raising any Paper or Live limit needs a 15-minute cooling-off; lowering is immediate.
   Judged against the server clock, so a caller cannot dodge it by back-dating CreatedUtc. */
CREATE TRIGGER trd.TR_RiskLimitSet_CoolingOff ON trd.RiskLimitSet AFTER INSERT AS
BEGIN
    SET NOCOUNT ON;
    DECLARE @now DATETIME2(3) = SYSUTCDATETIME();
    IF EXISTS (SELECT 1 FROM inserted WHERE ABS(DATEDIFF(SECOND, CreatedUtc, @now)) > 300)
        THROW 51011, 'CreatedUtc must be the server time.', 1;
    IF EXISTS (
        SELECT 1
        FROM inserted AS i
        CROSS APPLY (SELECT TOP (1) p.*
                     FROM trd.RiskLimitSet AS p
                     WHERE p.AccountId = i.AccountId AND p.Seq < i.Seq AND p.EffectiveFromUtc <= @now
                     ORDER BY p.Seq DESC) AS cur
        WHERE i.Env IN ('PAPER','LIVE')
          AND i.EffectiveFromUtc < DATEADD(MINUTE, 15, @now)
          AND (   i.RiskPerTradePct > cur.RiskPerTradePct OR i.MaxPositionPct > cur.MaxPositionPct
               OR i.MaxStrategySharePct > cur.MaxStrategySharePct OR i.MaxOpenPositions > cur.MaxOpenPositions
               OR i.MaxTradesPerDay > cur.MaxTradesPerDay OR i.MaxOrdersPerMinute > cur.MaxOrdersPerMinute
               OR i.MaxDailyLossPct > cur.MaxDailyLossPct OR i.MaxDrawdownPct > cur.MaxDrawdownPct
               OR i.MaxOvernightExposurePct > cur.MaxOvernightExposurePct OR i.MaxOrderValueCad > cur.MaxOrderValueCad
               OR i.MaxHoldingDays > cur.MaxHoldingDays OR i.MinPrice < cur.MinPrice OR i.MaxSpreadBps > cur.MaxSpreadBps
               OR i.MaxParticipationPct > cur.MaxParticipationPct
               OR (i.AllowWeekendHolds = 1 AND cur.AllowWeekendHolds = 0)
               OR (i.HoldThroughEarnings = 1 AND cur.HoldThroughEarnings = 0)
               OR i.EntryCutoffMinutes < cur.EntryCutoffMinutes))
        THROW 51010, 'Raising a Paper or Live risk limit needs a 15-minute cooling-off.', 1;
END;
GO

/* ---------------------------------------------------------------- trd: orders, executions, money */
CREATE TABLE trd.RiskDecision (
    Seq             BIGINT IDENTITY(1,1) NOT NULL,
    RiskDecisionId  UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_RiskDecision_Id DEFAULT NEWID(),
    AccountId       UNIQUEIDENTIFIER NOT NULL,
    Env             VARCHAR(7)     NOT NULL,
    BotId           UNIQUEIDENTIFIER NULL,
    InstrumentId    UNIQUEIDENTIFIER NOT NULL,
    IsEntry         BIT            NOT NULL,
    Outcome         VARCHAR(8)     NOT NULL,
    RequestedQty    DECIMAL(18,4)  NOT NULL,
    ApprovedQty     DECIMAL(18,4)  NULL,
    FailedRule      VARCHAR(40)    NULL,
    ChecksJson      NVARCHAR(MAX)  NOT NULL,
    RiskLimitSetId  UNIQUEIDENTIFIER NOT NULL,
    EngineVersion   VARCHAR(32)    NOT NULL,
    DecidedUtc      DATETIME2(3)   NOT NULL CONSTRAINT DF_RiskDecision_Decided DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_RiskDecision PRIMARY KEY NONCLUSTERED (RiskDecisionId),
    CONSTRAINT UQ_RiskDecision_Scope UNIQUE (RiskDecisionId, AccountId, Env, InstrumentId, Outcome),
    CONSTRAINT FK_RiskDecision_Account FOREIGN KEY (AccountId, Env) REFERENCES trd.Account (AccountId, Env),
    CONSTRAINT FK_RiskDecision_Bot FOREIGN KEY (BotId, Env) REFERENCES trd.Bot (BotId, Env),
    CONSTRAINT FK_RiskDecision_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT FK_RiskDecision_Limits FOREIGN KEY (RiskLimitSetId, AccountId, Env) REFERENCES trd.RiskLimitSet (RiskLimitSetId, AccountId, Env),
    CONSTRAINT CK_RiskDecision_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_RiskDecision_Outcome CHECK (
        (Outcome = 'APPROVE' AND ApprovedQty > 0 AND ApprovedQty <= RequestedQty AND FailedRule IS NULL)
     OR (Outcome = 'REJECT' AND ApprovedQty IS NULL AND FailedRule IS NOT NULL)),
    CONSTRAINT CK_RiskDecision_Json CHECK (ISJSON(ChecksJson) = 1)
);
CREATE UNIQUE CLUSTERED INDEX CX_RiskDecision ON trd.RiskDecision (Seq);
GO
/* The outbox: an order intent is saved before any adapter sees it. IntentId is sent to IBKR as orderRef. */
CREATE TABLE trd.OrderIntent (
    Seq              BIGINT IDENTITY(1,1) NOT NULL,
    IntentId         UNIQUEIDENTIFIER NOT NULL,
    AccountId        UNIQUEIDENTIFIER NOT NULL,
    Env              VARCHAR(7)     NOT NULL,
    BotId            UNIQUEIDENTIFIER NULL,          -- NULL for your manual actions such as flatten
    InstrumentId     UNIQUEIDENTIFIER NOT NULL,
    ParentIntentId   UNIQUEIDENTIFIER NULL,          -- bracket children point at the entry
    OcaGroup         VARCHAR(40)    NULL,
    Purpose          VARCHAR(8)     NOT NULL,
    Side             VARCHAR(4)     NOT NULL,
    Qty              DECIMAL(18,4)  NOT NULL,
    OrderType        VARCHAR(8)     NOT NULL,
    LimitPrice       DECIMAL(18,6)  NULL,
    StopPrice        DECIMAL(18,6)  NULL,
    TimeInForce      VARCHAR(4)     NOT NULL,
    StrategyId       UNIQUEIDENTIFIER NULL,
    AssignmentId     UNIQUEIDENTIFIER NULL,
    RiskDecisionId   UNIQUEIDENTIFIER NOT NULL,
    ApprovedOutcome  AS CAST('APPROVE' AS VARCHAR(8)) PERSISTED NOT NULL,
    Reason           NVARCHAR(400)  NULL,
    CreatedUtc       DATETIME2(3)   NOT NULL CONSTRAINT DF_Intent_Created DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_OrderIntent PRIMARY KEY NONCLUSTERED (IntentId),
    CONSTRAINT UQ_OrderIntent_IdEnv UNIQUE (IntentId, Env),
    CONSTRAINT UQ_OrderIntent_Scope UNIQUE (IntentId, Env, AccountId, InstrumentId),
    CONSTRAINT FK_Intent_Account FOREIGN KEY (AccountId, Env) REFERENCES trd.Account (AccountId, Env),
    CONSTRAINT FK_Intent_Bot FOREIGN KEY (BotId, Env) REFERENCES trd.Bot (BotId, Env),
    CONSTRAINT FK_Intent_Parent FOREIGN KEY (ParentIntentId, Env) REFERENCES trd.OrderIntent (IntentId, Env),
    CONSTRAINT FK_Intent_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT FK_Intent_Strategy FOREIGN KEY (StrategyId) REFERENCES ref.Strategy (StrategyId),
    CONSTRAINT FK_Intent_Assignment FOREIGN KEY (AssignmentId, Env) REFERENCES trd.StrategyAssignment (AssignmentId, Env),
    CONSTRAINT FK_Intent_ApprovedRisk FOREIGN KEY (RiskDecisionId, AccountId, Env, InstrumentId, ApprovedOutcome)
        REFERENCES trd.RiskDecision (RiskDecisionId, AccountId, Env, InstrumentId, Outcome),
    CONSTRAINT CK_Intent_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Intent_Purpose CHECK (Purpose IN ('ENTRY','STOP','TARGET','EXIT','FLATTEN')),
    CONSTRAINT CK_Intent_Side CHECK (Side IN ('BUY','SELL')),
    CONSTRAINT CK_Intent_Qty CHECK (Qty > 0),
    CONSTRAINT CK_Intent_Type CHECK (OrderType IN ('MKT','LMT','STP','STP_LMT')),
    CONSTRAINT CK_Intent_Tif CHECK (TimeInForce IN ('DAY','GTC')),
    CONSTRAINT CK_Intent_Prices CHECK (
        (OrderType = 'MKT'     AND LimitPrice IS NULL AND StopPrice IS NULL)
     OR (OrderType = 'LMT'     AND LimitPrice > 0     AND StopPrice IS NULL)
     OR (OrderType = 'STP'     AND StopPrice > 0      AND LimitPrice IS NULL)
     OR (OrderType = 'STP_LMT' AND StopPrice > 0      AND LimitPrice > 0)),
    CONSTRAINT CK_Intent_LongOnly CHECK (Purpose <> 'ENTRY' OR Side = 'BUY'),
    CONSTRAINT CK_Intent_ExitsSell CHECK (Purpose = 'ENTRY' OR Side = 'SELL'),
    CONSTRAINT CK_Intent_EntryIsDay CHECK (Purpose <> 'ENTRY' OR TimeInForce = 'DAY'),
    CONSTRAINT CK_Intent_StopType CHECK (Purpose <> 'STOP' OR OrderType IN ('STP','STP_LMT'))
);
CREATE UNIQUE CLUSTERED INDEX CX_OrderIntent ON trd.OrderIntent (Seq);
CREATE INDEX IX_Intent_Account ON trd.OrderIntent (AccountId, CreatedUtc) INCLUDE (InstrumentId, Purpose);
CREATE UNIQUE INDEX UX_Intent_OneEntryPerApproval ON trd.OrderIntent (RiskDecisionId) WHERE Purpose = 'ENTRY';
GO
/* An intent may not exceed the approved quantity, and entries need an entry approval. */
CREATE TRIGGER trd.TR_OrderIntent_Approval ON trd.OrderIntent AFTER INSERT AS
BEGIN
    SET NOCOUNT ON;
    IF EXISTS (
        SELECT 1
        FROM inserted AS i
        JOIN trd.RiskDecision AS rd ON rd.RiskDecisionId = i.RiskDecisionId
        WHERE i.Qty > rd.ApprovedQty
           OR (i.Purpose = 'ENTRY' AND rd.IsEntry = 0)
           OR (i.Purpose IN ('EXIT','FLATTEN') AND rd.IsEntry = 1))
        THROW 51040, 'Order intent does not match its risk approval.', 1;
END;
GO
/* IBKR order id, saved before place_order is called. Never exists for Virtual. */
CREATE TABLE trd.BrokerOrder (
    Seq               BIGINT IDENTITY(1,1) NOT NULL,
    IntentId          UNIQUEIDENTIFIER NOT NULL,
    Env               VARCHAR(7)     NOT NULL,
    BrokerAccountCode VARCHAR(16)    NOT NULL,
    ClientId          INT            NOT NULL,
    BrokerOrderId     INT            NOT NULL,
    AssignedUtc       DATETIME2(3)   NOT NULL CONSTRAINT DF_BrokerOrder_Assigned DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_BrokerOrder PRIMARY KEY NONCLUSTERED (IntentId),
    CONSTRAINT FK_BrokerOrder_Intent FOREIGN KEY (IntentId, Env) REFERENCES trd.OrderIntent (IntentId, Env),
    CONSTRAINT UQ_BrokerOrder_Ibkr UNIQUE (Env, BrokerAccountCode, ClientId, BrokerOrderId),
    CONSTRAINT CK_BrokerOrder_Env CHECK (Env IN ('PAPER','LIVE')),
    CONSTRAINT CK_BrokerOrder_Code CHECK ((Env = 'PAPER' AND BrokerAccountCode LIKE 'DU%') OR (Env = 'LIVE' AND BrokerAccountCode NOT LIKE 'DU%'))
);
CREATE UNIQUE CLUSTERED INDEX CX_BrokerOrder ON trd.BrokerOrder (Seq);
GO
CREATE TABLE trd.OrderEvent (
    Seq            BIGINT IDENTITY(1,1) NOT NULL,
    OrderEventId   UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_OrderEvent_Id DEFAULT NEWID(),
    IntentId       UNIQUEIDENTIFIER NOT NULL,
    Env            VARCHAR(7)     NOT NULL,
    EventType      VARCHAR(18)    NOT NULL,
    Source         VARCHAR(10)    NOT NULL,
    BrokerStatus   VARCHAR(24)    NULL,
    PermId         BIGINT         NULL,
    FilledQty      DECIMAL(18,4)  NULL,
    RemainingQty   DECIMAL(18,4)  NULL,
    AvgFillPrice   DECIMAL(18,6)  NULL,
    NewQty         DECIMAL(18,4)  NULL,
    NewLimitPrice  DECIMAL(18,6)  NULL,
    NewStopPrice   DECIMAL(18,6)  NULL,
    ErrorCode      INT            NULL,
    Message        NVARCHAR(1000) NULL,
    EventUtc       DATETIME2(3)   NOT NULL,
    RecordedUtc    DATETIME2(3)   NOT NULL CONSTRAINT DF_OrderEvent_Recorded DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_OrderEvent PRIMARY KEY NONCLUSTERED (OrderEventId),
    CONSTRAINT FK_OrderEvent_Intent FOREIGN KEY (IntentId, Env) REFERENCES trd.OrderIntent (IntentId, Env),
    CONSTRAINT CK_OrderEvent_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_OrderEvent_Type CHECK (EventType IN ('SUBMIT_REQUESTED','SUBMITTED','ACKNOWLEDGED','PARTIALLY_FILLED','FILLED',
        'MODIFY_REQUESTED','MODIFIED','CANCEL_REQUESTED','CANCELLED','REJECTED','EXPIRED','UNKNOWN','RECONCILED')),
    CONSTRAINT CK_OrderEvent_Source CHECK (
        (Env = 'VIRTUAL' AND Source IN ('SIMULATED','SYSTEM'))
     OR (Env IN ('PAPER','LIVE') AND Source IN ('BROKER','SYSTEM')))
);
CREATE UNIQUE CLUSTERED INDEX CX_OrderEvent ON trd.OrderEvent (Seq);
CREATE INDEX IX_OrderEvent_Intent ON trd.OrderEvent (IntentId, Seq);
GO
/* Current state of each order: a projection rebuilt from OrderEvent if ever in doubt. */
CREATE TABLE trd.OrderState (
    IntentId          UNIQUEIDENTIFIER NOT NULL,
    Env               VARCHAR(7)     NOT NULL,
    AccountId         UNIQUEIDENTIFIER NOT NULL,
    InstrumentId      UNIQUEIDENTIFIER NOT NULL,
    Status            VARCHAR(16)    NOT NULL,
    CurrentQty        DECIMAL(18,4)  NOT NULL,
    CurrentLimitPrice DECIMAL(18,6)  NULL,
    CurrentStopPrice  DECIMAL(18,6)  NULL,
    FilledQty         DECIMAL(18,4)  NOT NULL CONSTRAINT DF_OrderState_Filled DEFAULT 0,
    AvgFillPrice      DECIMAL(18,6)  NULL,
    PermId            BIGINT         NULL,
    LastEventSeq      BIGINT         NOT NULL,
    UpdatedUtc        DATETIME2(3)   NOT NULL,
    CONSTRAINT PK_OrderState PRIMARY KEY (IntentId),
    CONSTRAINT FK_OrderState_Intent FOREIGN KEY (IntentId, Env, AccountId, InstrumentId) REFERENCES trd.OrderIntent (IntentId, Env, AccountId, InstrumentId),
    CONSTRAINT FK_OrderState_Account FOREIGN KEY (AccountId, Env) REFERENCES trd.Account (AccountId, Env),
    CONSTRAINT CK_OrderState_Status CHECK (Status IN ('PENDING_SUBMIT','SUBMITTED','WORKING','PARTIALLY_FILLED','FILLED','CANCELLED','REJECTED','EXPIRED','UNKNOWN')),
    CONSTRAINT CK_OrderState_Qty CHECK (FilledQty >= 0 AND FilledQty <= CurrentQty)
);
CREATE INDEX IX_OrderState_Open ON trd.OrderState (AccountId, Status)
    WHERE Status IN ('PENDING_SUBMIT','SUBMITTED','WORKING','PARTIALLY_FILLED','UNKNOWN');
CREATE UNIQUE INDEX UX_OrderState_PermId ON trd.OrderState (Env, PermId) WHERE PermId IS NOT NULL;
GO
CREATE TABLE trd.Execution (
    Seq                 BIGINT IDENTITY(1,1) NOT NULL,
    ExecutionId         UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Execution_Id DEFAULT NEWID(),
    IntentId            UNIQUEIDENTIFIER NULL,       -- NULL only for an unexpected broker fill (alerted)
    AccountId           UNIQUEIDENTIFIER NOT NULL,
    Env                 VARCHAR(7)     NOT NULL,
    InstrumentId        UNIQUEIDENTIFIER NOT NULL,
    Side                VARCHAR(4)     NOT NULL,
    Qty                 DECIMAL(18,4)  NOT NULL,
    Price               DECIMAL(18,6)  NOT NULL,
    Currency            CHAR(3)        NOT NULL,
    Source              VARCHAR(10)    NOT NULL,
    ExecRef             VARCHAR(64)    NOT NULL,     -- IBKR execId, or SIM-<guid> in Virtual
    ExecRefBase         AS (CASE WHEN CHARINDEX('.', ExecRef) > 0
                                 THEN LEFT(ExecRef, LEN(ExecRef) - CHARINDEX('.', REVERSE(ExecRef)))
                                 ELSE ExecRef END) PERSISTED,
    CorrectsExecutionId UNIQUEIDENTIFIER NULL,
    ExecUtc             DATETIME2(3)   NOT NULL,
    BidAtFill           DECIMAL(18,6)  NULL,
    AskAtFill           DECIMAL(18,6)  NULL,
    SimModelVersion     VARCHAR(16)    NULL,
    RecordedUtc         DATETIME2(3)   NOT NULL CONSTRAINT DF_Execution_Recorded DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_Execution PRIMARY KEY NONCLUSTERED (ExecutionId),
    CONSTRAINT UQ_Execution_IdEnv UNIQUE (ExecutionId, Env),
    CONSTRAINT UQ_Execution_Ref UNIQUE (Env, ExecRef),
    CONSTRAINT FK_Execution_Account FOREIGN KEY (AccountId, Env) REFERENCES trd.Account (AccountId, Env),
    CONSTRAINT FK_Execution_Intent FOREIGN KEY (IntentId, Env, AccountId, InstrumentId) REFERENCES trd.OrderIntent (IntentId, Env, AccountId, InstrumentId),
    CONSTRAINT FK_Execution_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT FK_Execution_Corrects FOREIGN KEY (CorrectsExecutionId, Env) REFERENCES trd.Execution (ExecutionId, Env),
    CONSTRAINT CK_Execution_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Execution_Side CHECK (Side IN ('BUY','SELL')),
    CONSTRAINT CK_Execution_QtyPrice CHECK (Qty > 0 AND Price > 0),
    CONSTRAINT CK_Execution_Source CHECK (
        (Env = 'VIRTUAL' AND Source = 'SIMULATED' AND SimModelVersion IS NOT NULL AND IntentId IS NOT NULL)
     OR (Env IN ('PAPER','LIVE') AND Source = 'BROKER' AND SimModelVersion IS NULL))
);
CREATE UNIQUE CLUSTERED INDEX CX_Execution ON trd.Execution (Seq);
CREATE INDEX IX_Execution_Account ON trd.Execution (AccountId, InstrumentId, Seq) INCLUDE (Side, Qty, Price);
CREATE INDEX IX_Execution_RefBase ON trd.Execution (Env, ExecRefBase);
GO
CREATE TABLE trd.Commission (
    Seq               BIGINT IDENTITY(1,1) NOT NULL,
    CommissionId      UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Commission_Id DEFAULT NEWID(),
    ExecutionId       UNIQUEIDENTIFIER NOT NULL,
    Env               VARCHAR(7)     NOT NULL,
    Amount            DECIMAL(19,4)  NOT NULL,      -- positive means a cost
    Currency          CHAR(3)        NOT NULL,
    BrokerRealizedPnl DECIMAL(19,4)  NULL,          -- IBKR's own figure, informational only
    RecordedUtc       DATETIME2(3)   NOT NULL CONSTRAINT DF_Commission_Recorded DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_Commission PRIMARY KEY NONCLUSTERED (CommissionId),
    CONSTRAINT UQ_Commission_Execution UNIQUE (ExecutionId),
    CONSTRAINT FK_Commission_Execution FOREIGN KEY (ExecutionId, Env) REFERENCES trd.Execution (ExecutionId, Env),
    CONSTRAINT CK_Commission_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Commission_Amount CHECK (Amount >= 0)
);
CREATE UNIQUE CLUSTERED INDEX CX_Commission ON trd.Commission (Seq);
GO
CREATE TABLE trd.FxConversion (
    Seq            BIGINT IDENTITY(1,1) NOT NULL,
    FxConversionId UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Fx_Id DEFAULT NEWID(),
    AccountId      UNIQUEIDENTIFIER NOT NULL,
    Env            VARCHAR(7)     NOT NULL,
    FromCurrency   CHAR(3)        NOT NULL,
    ToCurrency     CHAR(3)        NOT NULL,
    FromAmount     DECIMAL(19,4)  NOT NULL,
    ToAmount       DECIMAL(19,4)  NOT NULL,
    Rate           DECIMAL(18,8)  NOT NULL,          -- ToCurrency per unit of FromCurrency
    RateSource     VARCHAR(12)    NOT NULL,
    FeeAmount      DECIMAL(19,4)  NOT NULL CONSTRAINT DF_Fx_Fee DEFAULT 0,
    FeeCurrency    CHAR(3)        NOT NULL,
    Reason         VARCHAR(16)    NOT NULL,
    IntentId       UNIQUEIDENTIFIER NULL,
    ConvertedUtc   DATETIME2(3)   NOT NULL,
    CONSTRAINT PK_FxConversion PRIMARY KEY NONCLUSTERED (FxConversionId),
    CONSTRAINT UQ_FxConversion_IdEnv UNIQUE (FxConversionId, Env),
    CONSTRAINT FK_Fx_Account FOREIGN KEY (AccountId, Env) REFERENCES trd.Account (AccountId, Env),
    CONSTRAINT FK_Fx_Intent FOREIGN KEY (IntentId, Env) REFERENCES trd.OrderIntent (IntentId, Env),
    CONSTRAINT CK_Fx_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Fx_Pair CHECK (FromCurrency IN ('CAD','USD') AND ToCurrency IN ('CAD','USD') AND FromCurrency <> ToCurrency),
    CONSTRAINT CK_Fx_Amounts CHECK (FromAmount > 0 AND ToAmount > 0 AND Rate > 0 AND FeeAmount >= 0),
    CONSTRAINT CK_Fx_RateSource CHECK (RateSource IN ('IBKR_QUOTE','BOC_DAILY','BROKER_FILL')),
    CONSTRAINT CK_Fx_Reason CHECK (Reason IN ('AUTO_FOR_ORDER','MANUAL','SWEEP','BROKER'))
);
CREATE UNIQUE CLUSTERED INDEX CX_FxConversion ON trd.FxConversion (Seq);
GO
CREATE TABLE trd.CorporateAction (
    CorporateActionId UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_CorpAction_Id DEFAULT NEWID(),
    InstrumentId      UNIQUEIDENTIFIER NOT NULL,
    ActionType        VARCHAR(10)    NOT NULL,
    ExDate            DATE           NOT NULL,
    PayDate           DATE           NULL,
    SplitRatio        DECIMAL(18,8)  NULL,           -- new shares per old share
    CashPerShare      DECIMAL(18,6)  NULL,
    Currency          CHAR(3)        NULL,
    Source            VARCHAR(16)    NOT NULL,
    RecordedUtc       DATETIME2(3)   NOT NULL CONSTRAINT DF_CorpAction_Recorded DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_CorporateAction PRIMARY KEY (CorporateActionId),
    CONSTRAINT UQ_CorporateAction UNIQUE (InstrumentId, ActionType, ExDate),
    CONSTRAINT FK_CorpAction_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT CK_CorpAction_Type CHECK (
        (ActionType = 'SPLIT'    AND SplitRatio > 0 AND CashPerShare IS NULL)
     OR (ActionType = 'DIVIDEND' AND CashPerShare > 0 AND Currency IS NOT NULL AND SplitRatio IS NULL))
);
GO
/* Cash per currency is the sum of this ledger. Append-only. */
CREATE TABLE trd.CashLedger (
    Seq               BIGINT IDENTITY(1,1) NOT NULL,
    EntryId           UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Ledger_Id DEFAULT NEWID(),
    AccountId         UNIQUEIDENTIFIER NOT NULL,
    Env               VARCHAR(7)     NOT NULL,
    Currency          CHAR(3)        NOT NULL,
    Amount            DECIMAL(19,4)  NOT NULL,       -- signed: + credit, - debit
    EntryType         VARCHAR(14)    NOT NULL,
    ExecutionId       UNIQUEIDENTIFIER NULL,
    FxConversionId    UNIQUEIDENTIFIER NULL,
    CorporateActionId UNIQUEIDENTIFIER NULL,
    Note              NVARCHAR(400)  NULL,
    EntryUtc          DATETIME2(3)   NOT NULL CONSTRAINT DF_Ledger_Entry DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_CashLedger PRIMARY KEY NONCLUSTERED (EntryId),
    CONSTRAINT FK_Ledger_Account FOREIGN KEY (AccountId, Env) REFERENCES trd.Account (AccountId, Env),
    CONSTRAINT FK_Ledger_Execution FOREIGN KEY (ExecutionId, Env) REFERENCES trd.Execution (ExecutionId, Env),
    CONSTRAINT FK_Ledger_Fx FOREIGN KEY (FxConversionId, Env) REFERENCES trd.FxConversion (FxConversionId, Env),
    CONSTRAINT FK_Ledger_CorpAction FOREIGN KEY (CorporateActionId) REFERENCES trd.CorporateAction (CorporateActionId),
    CONSTRAINT CK_Ledger_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Ledger_Ccy CHECK (Currency IN ('CAD','USD')),
    CONSTRAINT CK_Ledger_Amount CHECK (Amount <> 0),
    CONSTRAINT CK_Ledger_Type CHECK (EntryType IN ('DEPOSIT','WITHDRAWAL','RESET','BUY','SELL','COMMISSION','FX_CONVERT','FX_FEE',
        'DIVIDEND','INTEREST','ADJUSTMENT','BROKER_SYNC')),
    CONSTRAINT CK_Ledger_Links CHECK (
        (EntryType IN ('BUY','SELL','COMMISSION') AND ExecutionId IS NOT NULL)
     OR (EntryType IN ('FX_CONVERT','FX_FEE') AND FxConversionId IS NOT NULL)
     OR (EntryType = 'DIVIDEND' AND CorporateActionId IS NOT NULL)
     OR (EntryType IN ('DEPOSIT','WITHDRAWAL','RESET','INTEREST','ADJUSTMENT','BROKER_SYNC'))),
    CONSTRAINT CK_Ledger_Signs CHECK (
        (EntryType IN ('BUY','COMMISSION','FX_FEE','WITHDRAWAL') AND Amount < 0)
     OR (EntryType IN ('SELL','DEPOSIT','DIVIDEND') AND Amount > 0)
     OR (EntryType IN ('FX_CONVERT','RESET','INTEREST','ADJUSTMENT','BROKER_SYNC'))),
    CONSTRAINT CK_Ledger_FakeMoney CHECK (EntryType NOT IN ('DEPOSIT','WITHDRAWAL','RESET') OR Env = 'VIRTUAL'),
    CONSTRAINT CK_Ledger_BrokerSync CHECK (EntryType <> 'BROKER_SYNC' OR Env IN ('PAPER','LIVE'))
);
CREATE UNIQUE CLUSTERED INDEX CX_CashLedger ON trd.CashLedger (Seq);
GO
CREATE VIEW trd.vCashBalance WITH SCHEMABINDING AS
SELECT AccountId, Env, Currency, SUM(Amount) AS Balance, COUNT_BIG(*) AS Entries
FROM trd.CashLedger
GROUP BY AccountId, Env, Currency;
GO
CREATE UNIQUE CLUSTERED INDEX CX_vCashBalance ON trd.vCashBalance (AccountId, Env, Currency);
GO
/* Exclusive ownership: at most one bot owns a stock in an account at a time. */
CREATE TABLE trd.SymbolOwner (
    AccountId    UNIQUEIDENTIFIER NOT NULL,
    Env          VARCHAR(7)     NOT NULL,
    InstrumentId UNIQUEIDENTIFIER NOT NULL,
    BotId        UNIQUEIDENTIFIER NOT NULL,
    SinceUtc     DATETIME2(3)   NOT NULL CONSTRAINT DF_SymbolOwner_Since DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_SymbolOwner PRIMARY KEY (AccountId, InstrumentId),
    CONSTRAINT FK_SymbolOwner_Account FOREIGN KEY (AccountId, Env) REFERENCES trd.Account (AccountId, Env),
    CONSTRAINT FK_SymbolOwner_Bot FOREIGN KEY (BotId, Env) REFERENCES trd.Bot (BotId, Env),
    CONSTRAINT FK_SymbolOwner_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT CK_SymbolOwner_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE'))
);
GO
/* Round-trip journal: one row per trade from first entry to flat. */
CREATE TABLE trd.Trade (
    TradeId             UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Trade_Id DEFAULT NEWID(),
    AccountId           UNIQUEIDENTIFIER NOT NULL,
    Env                 VARCHAR(7)     NOT NULL,
    BotId               UNIQUEIDENTIFIER NULL,
    InstrumentId        UNIQUEIDENTIFIER NOT NULL,
    EntryStrategyId     UNIQUEIDENTIFIER NULL,
    EntryAssignmentId   UNIQUEIDENTIFIER NULL,
    EntryAiDecisionId   UNIQUEIDENTIFIER NULL,
    RegimeAtEntry       VARCHAR(16)    NULL,
    Direction           VARCHAR(5)     NOT NULL CONSTRAINT DF_Trade_Direction DEFAULT 'LONG',
    Currency            CHAR(3)        NOT NULL,
    OpenedUtc           DATETIME2(3)   NOT NULL,
    ClosedUtc           DATETIME2(3)   NULL,
    MaxQty              DECIMAL(18,4)  NOT NULL,
    AvgEntryPrice       DECIMAL(18,6)  NOT NULL,
    AvgExitPrice        DECIMAL(18,6)  NULL,
    GrossPnlNative      DECIMAL(19,4)  NULL,
    FeesNative          DECIMAL(19,4)  NOT NULL CONSTRAINT DF_Trade_Fees DEFAULT 0,
    NetPnlNative        DECIMAL(19,4)  NULL,
    TradingPnlCad       DECIMAL(19,4)  NULL,
    FxRateAtClose       DECIMAL(18,8)  NULL,
    HoldingMinutes      INT            NULL,
    HeldOvernight       BIT            NOT NULL CONSTRAINT DF_Trade_Overnight DEFAULT 0,
    EntryReason         NVARCHAR(400)  NOT NULL,
    ExitReason          VARCHAR(12)    NULL,
    ExitNote            NVARCHAR(400)  NULL,
    MaePct              DECIMAL(9,4)   NULL,
    MfePct              DECIMAL(9,4)   NULL,
    FeaturesAtEntryJson NVARCHAR(MAX)  NULL,
    CONSTRAINT PK_Trade PRIMARY KEY (TradeId),
    CONSTRAINT UQ_Trade_IdEnv UNIQUE (TradeId, Env),
    CONSTRAINT FK_Trade_Account FOREIGN KEY (AccountId, Env) REFERENCES trd.Account (AccountId, Env),
    CONSTRAINT FK_Trade_Bot FOREIGN KEY (BotId, Env) REFERENCES trd.Bot (BotId, Env),
    CONSTRAINT FK_Trade_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT FK_Trade_Strategy FOREIGN KEY (EntryStrategyId) REFERENCES ref.Strategy (StrategyId),
    CONSTRAINT FK_Trade_Assignment FOREIGN KEY (EntryAssignmentId, Env) REFERENCES trd.StrategyAssignment (AssignmentId, Env),
    CONSTRAINT FK_Trade_AiDecision FOREIGN KEY (EntryAiDecisionId, Env) REFERENCES ai.Decision (AiDecisionId, Env),
    CONSTRAINT CK_Trade_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Trade_Direction CHECK (Direction = 'LONG'),
    CONSTRAINT CK_Trade_Closed CHECK (
        (ClosedUtc IS NULL AND AvgExitPrice IS NULL AND ExitReason IS NULL)
     OR (ClosedUtc >= OpenedUtc AND AvgExitPrice > 0 AND ExitReason IS NOT NULL AND NetPnlNative IS NOT NULL)),
    CONSTRAINT CK_Trade_ExitReason CHECK (ExitReason IS NULL OR ExitReason IN ('TARGET','STOP','SIGNAL','AI_EXIT','MAX_HOLD','CUTOFF','MANUAL','FLATTEN','RISK')),
    CONSTRAINT CK_Trade_Json CHECK (FeaturesAtEntryJson IS NULL OR ISJSON(FeaturesAtEntryJson) = 1)
);
CREATE INDEX IX_Trade_Review ON trd.Trade (Env, AccountId, ClosedUtc)
    INCLUDE (BotId, InstrumentId, EntryStrategyId, RegimeAtEntry, NetPnlNative, TradingPnlCad, HoldingMinutes, HeldOvernight);
GO
CREATE TABLE trd.TradeExecution (
    TradeId     UNIQUEIDENTIFIER NOT NULL,
    ExecutionId UNIQUEIDENTIFIER NOT NULL,
    Env         VARCHAR(7)     NOT NULL,
    CONSTRAINT PK_TradeExecution PRIMARY KEY (TradeId, ExecutionId),
    CONSTRAINT UQ_TradeExecution_Execution UNIQUE (ExecutionId),
    CONSTRAINT FK_TradeExecution_Trade FOREIGN KEY (TradeId, Env) REFERENCES trd.Trade (TradeId, Env),
    CONSTRAINT FK_TradeExecution_Execution FOREIGN KEY (ExecutionId, Env) REFERENCES trd.Execution (ExecutionId, Env),
    CONSTRAINT CK_TradeExecution_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE'))
);
GO
/* Current holdings: a projection of executions, checked continuously against them. */
CREATE TABLE trd.Position (
    AccountId        UNIQUEIDENTIFIER NOT NULL,
    Env              VARCHAR(7)     NOT NULL,
    InstrumentId     UNIQUEIDENTIFIER NOT NULL,
    OwnerBotId       UNIQUEIDENTIFIER NULL,          -- NULL = unexpected position found at IBKR (alerted)
    Qty              DECIMAL(18,4)  NOT NULL,
    AvgCost          DECIMAL(18,6)  NOT NULL,        -- instrument currency, average cost incl. commissions
    AcbCad           DECIMAL(19,4)  NOT NULL,        -- adjusted cost base in CAD, FX at each purchase date
    Currency         CHAR(3)        NOT NULL,
    TradeId          UNIQUEIDENTIFIER NULL,
    EntryStrategyId  UNIQUEIDENTIFIER NULL,
    ProtectiveStop   DECIMAL(18,6)  NULL,
    OpenedUtc        DATETIME2(3)   NOT NULL,
    LastExecutionUtc DATETIME2(3)   NOT NULL,
    UpdatedUtc       DATETIME2(3)   NOT NULL,
    CONSTRAINT PK_Position PRIMARY KEY (AccountId, InstrumentId),
    CONSTRAINT FK_Position_Account FOREIGN KEY (AccountId, Env) REFERENCES trd.Account (AccountId, Env),
    CONSTRAINT FK_Position_Bot FOREIGN KEY (OwnerBotId, Env) REFERENCES trd.Bot (BotId, Env),
    CONSTRAINT FK_Position_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT FK_Position_Trade FOREIGN KEY (TradeId, Env) REFERENCES trd.Trade (TradeId, Env),
    CONSTRAINT CK_Position_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Position_LongOnly CHECK (Qty > 0 AND AvgCost > 0 AND AcbCad > 0)
);
GO
CREATE TABLE trd.DailyAccountSnapshot (
    AccountId             UNIQUEIDENTIFIER NOT NULL,
    Env                   VARCHAR(7)     NOT NULL,
    AsOfDate              DATE           NOT NULL,
    CashCad               DECIMAL(19,4)  NOT NULL,
    CashUsd               DECIMAL(19,4)  NOT NULL,
    MarketValueUsd        DECIMAL(19,4)  NOT NULL,
    UsdCadRate            DECIMAL(18,8)  NOT NULL,
    RateSource            VARCHAR(12)    NOT NULL,
    EquityCad             DECIMAL(19,4)  NOT NULL,
    RealizedTradingPnlCad DECIMAL(19,4)  NOT NULL,
    UnrealizedPnlCad      DECIMAL(19,4)  NOT NULL,
    FxPnlCad              DECIMAL(19,4)  NOT NULL,
    FeesCad               DECIMAL(19,4)  NOT NULL,
    HighWaterMarkCad      DECIMAL(19,4)  NOT NULL,
    DrawdownPct           DECIMAL(9,4)   NOT NULL,
    OpenPositions         INT            NOT NULL,
    TradesClosed          INT            NOT NULL,
    CalcVersion           VARCHAR(16)    NOT NULL,
    CreatedUtc            DATETIME2(3)   NOT NULL CONSTRAINT DF_Snapshot_Created DEFAULT SYSUTCDATETIME(),
    UpdatedUtc            DATETIME2(3)   NULL,
    CONSTRAINT PK_DailyAccountSnapshot PRIMARY KEY (AccountId, AsOfDate),
    CONSTRAINT FK_Snapshot_Account FOREIGN KEY (AccountId, Env) REFERENCES trd.Account (AccountId, Env),
    CONSTRAINT CK_Snapshot_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Snapshot_Values CHECK (UsdCadRate > 0 AND HighWaterMarkCad >= 0 AND DrawdownPct >= 0 AND OpenPositions >= 0 AND TradesClosed >= 0)
);
GO
CREATE TABLE trd.ReconciliationRun (
    RunId       UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Recon_Id DEFAULT NEWID(),
    AccountId   UNIQUEIDENTIFIER NOT NULL,
    Env         VARCHAR(7)     NOT NULL,
    TriggerType VARCHAR(10)    NOT NULL,
    StartedUtc  DATETIME2(3)   NOT NULL,
    FinishedUtc DATETIME2(3)   NULL,
    Result      VARCHAR(10)    NULL,
    DiffCount   INT            NULL,
    CONSTRAINT PK_ReconciliationRun PRIMARY KEY (RunId),
    CONSTRAINT FK_Recon_Account FOREIGN KEY (AccountId, Env) REFERENCES trd.Account (AccountId, Env),
    CONSTRAINT CK_Recon_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Recon_Trigger CHECK (TriggerType IN ('STARTUP','RECONNECT','PERIODIC','EOD','RESUME','MANUAL')),
    CONSTRAINT CK_Recon_Result CHECK (Result IS NULL OR Result IN ('OK','MISMATCH','FAILED'))
);
CREATE TABLE trd.ReconciliationDiff (
    DiffId       UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_ReconDiff_Id DEFAULT NEWID(),
    RunId        UNIQUEIDENTIFIER NOT NULL,
    Kind         VARCHAR(12)    NOT NULL,
    InstrumentId UNIQUEIDENTIFIER NULL,
    Expected     NVARCHAR(400)  NOT NULL,
    Actual       NVARCHAR(400)  NOT NULL,
    Resolution   NVARCHAR(400)  NULL,
    ResolvedUtc  DATETIME2(3)   NULL,
    CONSTRAINT PK_ReconciliationDiff PRIMARY KEY (DiffId),
    CONSTRAINT FK_ReconDiff_Run FOREIGN KEY (RunId) REFERENCES trd.ReconciliationRun (RunId),
    CONSTRAINT CK_ReconDiff_Kind CHECK (Kind IN ('POSITION','CASH','OPEN_ORDER','EXECUTION','PROTECTION'))
);
CREATE INDEX IX_ReconDiff_Open ON trd.ReconciliationDiff (RunId) WHERE ResolvedUtc IS NULL;
GO

/* ---------------------------------------------------------------- md: market data */
CREATE TABLE md.Bar5s (
    InstrumentId UNIQUEIDENTIFIER NOT NULL,
    BarStartUtc  DATETIME2(0)   NOT NULL,
    [Open]       DECIMAL(18,6)  NOT NULL,
    High         DECIMAL(18,6)  NOT NULL,
    Low          DECIMAL(18,6)  NOT NULL,
    [Close]      DECIMAL(18,6)  NOT NULL,
    Volume       DECIMAL(19,4)  NOT NULL,
    Wap          DECIMAL(18,6)  NULL,
    TradeCount   INT            NULL,
    BidAtClose   DECIMAL(18,6)  NULL,
    AskAtClose   DECIMAL(18,6)  NULL,
    PriceLabel   VARCHAR(10)    NOT NULL,
    CONSTRAINT PK_Bar5s PRIMARY KEY CLUSTERED (InstrumentId, BarStartUtc) WITH (DATA_COMPRESSION = PAGE),
    CONSTRAINT FK_Bar5s_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT CK_Bar5s_Ohlc CHECK (Low > 0 AND High >= Low AND [Open] BETWEEN Low AND High AND [Close] BETWEEN Low AND High AND Volume >= 0),
    CONSTRAINT CK_Bar5s_Label CHECK (PriceLabel IN ('LIVE','DELAYED'))
);
CREATE INDEX IX_Bar5s_Time ON md.Bar5s (BarStartUtc) WITH (DATA_COMPRESSION = PAGE);
GO
CREATE TABLE md.Bar1m (
    InstrumentId UNIQUEIDENTIFIER NOT NULL,
    BarStartUtc  DATETIME2(0)   NOT NULL,
    [Open]       DECIMAL(18,6)  NOT NULL,
    High         DECIMAL(18,6)  NOT NULL,
    Low          DECIMAL(18,6)  NOT NULL,
    [Close]      DECIMAL(18,6)  NOT NULL,
    Volume       DECIMAL(19,4)  NOT NULL,
    Vwap         DECIMAL(18,6)  NULL,
    Source       VARCHAR(10)    NOT NULL,
    PriceLabel   VARCHAR(10)    NOT NULL,
    CONSTRAINT PK_Bar1m PRIMARY KEY CLUSTERED (InstrumentId, BarStartUtc) WITH (DATA_COMPRESSION = PAGE),
    CONSTRAINT FK_Bar1m_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT CK_Bar1m_Ohlc CHECK (Low > 0 AND High >= Low AND [Open] BETWEEN Low AND High AND [Close] BETWEEN Low AND High AND Volume >= 0),
    CONSTRAINT CK_Bar1m_Source CHECK (Source IN ('RT5S_AGG','IBKR_HIST')),
    CONSTRAINT CK_Bar1m_Label CHECK (PriceLabel IN ('LIVE','DELAYED','HISTORICAL'))
);
GO
CREATE TABLE md.BarDaily (
    InstrumentId UNIQUEIDENTIFIER NOT NULL,
    TradingDate  DATE           NOT NULL,
    [Open]       DECIMAL(18,6)  NOT NULL,
    High         DECIMAL(18,6)  NOT NULL,
    Low          DECIMAL(18,6)  NOT NULL,
    [Close]      DECIMAL(18,6)  NOT NULL,
    Volume       DECIMAL(19,4)  NOT NULL,
    Source       VARCHAR(10)    NOT NULL,
    CONSTRAINT PK_BarDaily PRIMARY KEY CLUSTERED (InstrumentId, TradingDate),
    CONSTRAINT FK_BarDaily_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT CK_BarDaily_Ohlc CHECK (Low > 0 AND High >= Low AND [Open] BETWEEN Low AND High AND [Close] BETWEEN Low AND High AND Volume >= 0)
);
GO
CREATE TABLE md.DataGap (
    GapId         UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Gap_Id DEFAULT NEWID(),
    InstrumentId  UNIQUEIDENTIFIER NULL,             -- NULL means the whole feed
    FromUtc       DATETIME2(0)   NOT NULL,
    ToUtc         DATETIME2(0)   NULL,
    Reason        VARCHAR(24)    NOT NULL,
    DetectedUtc   DATETIME2(3)   NOT NULL CONSTRAINT DF_Gap_Detected DEFAULT SYSUTCDATETIME(),
    BackfilledUtc DATETIME2(3)   NULL,
    CONSTRAINT PK_DataGap PRIMARY KEY (GapId),
    CONSTRAINT FK_Gap_Instrument FOREIGN KEY (InstrumentId) REFERENCES ref.Instrument (InstrumentId),
    CONSTRAINT CK_Gap_Times CHECK (ToUtc IS NULL OR ToUtc >= FromUtc)
);
GO
CREATE TABLE md.FxRate (
    Pair         CHAR(6)        NOT NULL,            -- USDCAD = CAD per USD
    RateDate     DATE           NOT NULL,
    Source       VARCHAR(12)    NOT NULL,
    Rate         DECIMAL(18,8)  NOT NULL,
    RetrievedUtc DATETIME2(3)   NOT NULL CONSTRAINT DF_FxRate_Retrieved DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_FxRate PRIMARY KEY (Pair, RateDate, Source),
    CONSTRAINT CK_FxRate_Pair CHECK (Pair IN ('USDCAD')),
    CONSTRAINT CK_FxRate_Source CHECK (Source IN ('BOC_DAILY','IBKR_CLOSE')),
    CONSTRAINT CK_FxRate_Rate CHECK (Rate > 0)
);
GO
CREATE PROCEDURE md.usp_PurgeBar5s @KeepDays INT = 90, @BatchSize INT = 50000 AS
BEGIN
    SET NOCOUNT ON;
    IF @KeepDays < 30 THROW 51030, 'Keep at least 30 days of 5-second bars.', 1;
    DECLARE @Cutoff DATETIME2(0) = DATEADD(DAY, -@KeepDays, SYSUTCDATETIME()), @n INT = 1, @total BIGINT = 0;
    WHILE @n > 0
    BEGIN
        DELETE TOP (@BatchSize) FROM md.Bar5s WHERE BarStartUtc < @Cutoff;
        SET @n = @@ROWCOUNT;
        SET @total += @n;
    END;
    SELECT @total AS RowsDeleted;
END;
GO

/* ---------------------------------------------------------------- ops: users, settings, audit, events */
CREATE TABLE ops.SchemaVersion (
    Version     INT            NOT NULL,
    Name        NVARCHAR(200)  NOT NULL,
    Checksum    BINARY(32)     NOT NULL,
    AppliedUtc  DATETIME2(3)   NOT NULL CONSTRAINT DF_SchemaVersion_Applied DEFAULT SYSUTCDATETIME(),
    AppliedBy   NVARCHAR(128)  NOT NULL CONSTRAINT DF_SchemaVersion_By DEFAULT SUSER_SNAME(),
    CONSTRAINT PK_SchemaVersion PRIMARY KEY (Version)
);
GO
CREATE TABLE ops.AppUser (
    UserId            UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_AppUser_Id DEFAULT NEWID(),
    Username          NVARCHAR(64)   NOT NULL,
    PasswordHash      VARCHAR(255)   NOT NULL,       -- Argon2id PHC string
    PinHash           VARCHAR(255)   NOT NULL,       -- Argon2id PHC string
    FailedLoginCount  INT            NOT NULL CONSTRAINT DF_AppUser_FailedLogin DEFAULT 0,
    FailedPinCount    INT            NOT NULL CONSTRAINT DF_AppUser_FailedPin DEFAULT 0,
    PinLockedUntilUtc DATETIME2(3)   NULL,
    LastLoginUtc      DATETIME2(3)   NULL,
    CreatedUtc        DATETIME2(3)   NOT NULL CONSTRAINT DF_AppUser_Created DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_AppUser PRIMARY KEY (UserId),
    CONSTRAINT UQ_AppUser_Username UNIQUE (Username),
    CONSTRAINT CK_AppUser_Hashes CHECK (PasswordHash LIKE '$argon2id$%' AND PinHash LIKE '$argon2id$%')
);
GO
CREATE TABLE ops.SettingsVersion (
    Seq               BIGINT IDENTITY(1,1) NOT NULL,
    SettingsVersionId UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Settings_Id DEFAULT NEWID(),
    Scope             VARCHAR(8)     NOT NULL,
    SettingsJson      NVARCHAR(MAX)  NOT NULL,
    EffectiveFromUtc  DATETIME2(3)   NOT NULL,
    CreatedUtc        DATETIME2(3)   NOT NULL CONSTRAINT DF_Settings_Created DEFAULT SYSUTCDATETIME(),
    CreatedBy         NVARCHAR(64)   NOT NULL,
    Reason            NVARCHAR(400)  NULL,
    CONSTRAINT PK_SettingsVersion PRIMARY KEY NONCLUSTERED (SettingsVersionId),
    CONSTRAINT CK_Settings_Scope CHECK (Scope IN ('GLOBAL','VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Settings_Json CHECK (ISJSON(SettingsJson) = 1)
);
CREATE UNIQUE CLUSTERED INDEX CX_SettingsVersion ON ops.SettingsVersion (Seq);
GO
CREATE TABLE ops.SystemEvent (
    Seq         BIGINT IDENTITY(1,1) NOT NULL,
    EventType   VARCHAR(24)    NOT NULL,
    Env         VARCHAR(7)     NULL,
    DetailsJson NVARCHAR(MAX)  NULL,
    OccurredUtc DATETIME2(3)   NOT NULL CONSTRAINT DF_SystemEvent_At DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_SystemEvent PRIMARY KEY CLUSTERED (Seq),
    CONSTRAINT CK_SystemEvent_Env CHECK (Env IS NULL OR Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_SystemEvent_Json CHECK (DetailsJson IS NULL OR ISJSON(DetailsJson) = 1)
);
GO
CREATE TABLE ops.AlertLog (
    Seq             BIGINT IDENTITY(1,1) NOT NULL,
    AlertId         UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Alert_Id DEFAULT NEWID(),
    Severity        VARCHAR(8)     NOT NULL,
    Category        VARCHAR(24)    NOT NULL,
    Env             VARCHAR(7)     NULL,
    Message         NVARCHAR(1000) NOT NULL,
    DedupKey        VARCHAR(100)   NULL,
    TelegramStatus  VARCHAR(8)     NULL,
    CreatedUtc      DATETIME2(3)   NOT NULL CONSTRAINT DF_Alert_Created DEFAULT SYSUTCDATETIME(),
    AcknowledgedUtc DATETIME2(3)   NULL,
    CONSTRAINT PK_AlertLog PRIMARY KEY NONCLUSTERED (AlertId),
    CONSTRAINT CK_Alert_Severity CHECK (Severity IN ('INFO','WARN','CRITICAL')),
    CONSTRAINT CK_Alert_Env CHECK (Env IS NULL OR Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Alert_Telegram CHECK (TelegramStatus IS NULL OR TelegramStatus IN ('SENT','FAILED','SKIPPED'))
);
CREATE UNIQUE CLUSTERED INDEX CX_AlertLog ON ops.AlertLog (Seq);
GO
CREATE TABLE ops.Heartbeat (
    Component   VARCHAR(32)    NOT NULL,
    Status      VARCHAR(8)     NOT NULL,
    Detail      NVARCHAR(400)  NULL,
    LastBeatUtc DATETIME2(3)   NOT NULL,
    CONSTRAINT PK_Heartbeat PRIMARY KEY (Component),
    CONSTRAINT CK_Heartbeat_Status CHECK (Status IN ('OK','DEGRADED','DOWN'))
);
GO
/* Tamper-evident audit log: each row's hash covers its fields and the previous row's hash. */
CREATE TABLE ops.AuditLog (
    Seq         BIGINT IDENTITY(1,1) NOT NULL,
    AuditId     UNIQUEIDENTIFIER NOT NULL,
    OccurredUtc DATETIME2(3)   NOT NULL,
    Actor       VARCHAR(16)    NOT NULL,
    Action      VARCHAR(64)    NOT NULL,
    Env         VARCHAR(7)     NULL,
    EntityType  VARCHAR(32)    NULL,
    EntityId    UNIQUEIDENTIFIER NULL,
    DetailsJson NVARCHAR(MAX)  NULL,
    PrevHash    BINARY(32)     NOT NULL,
    RowHash     BINARY(32)     NOT NULL,
    CONSTRAINT PK_AuditLog PRIMARY KEY CLUSTERED (Seq),
    CONSTRAINT UQ_AuditLog_Id UNIQUE (AuditId),
    CONSTRAINT CK_Audit_Actor CHECK (Actor IN ('USER','SYSTEM','AI','TELEGRAM')),
    CONSTRAINT CK_Audit_Env CHECK (Env IS NULL OR Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Audit_NoPipes CHECK (CHARINDEX('|', Action) = 0 AND CHARINDEX('|', ISNULL(EntityType, '')) = 0),
    CONSTRAINT CK_Audit_Json CHECK (DetailsJson IS NULL OR ISJSON(DetailsJson) = 1)
);
GO
CREATE FUNCTION ops.fn_AuditCanonical (
    @AuditId UNIQUEIDENTIFIER, @At DATETIME2(3), @Actor VARCHAR(16), @Action VARCHAR(64), @Env VARCHAR(7),
    @EntityType VARCHAR(32), @EntityId UNIQUEIDENTIFIER, @DetailsJson NVARCHAR(MAX), @Prev BINARY(32))
RETURNS NVARCHAR(MAX) WITH SCHEMABINDING AS
BEGIN
    RETURN CONCAT(CONVERT(NCHAR(36), @AuditId), N'|', CONVERT(NVARCHAR(30), @At, 127), N'|', @Actor, N'|', @Action, N'|',
                  ISNULL(@Env, N''), N'|', ISNULL(@EntityType, N''), N'|', ISNULL(CONVERT(NCHAR(36), @EntityId), N''), N'|',
                  ISNULL(@DetailsJson, N''), N'|', CONVERT(NVARCHAR(64), @Prev, 2));
END;
GO
CREATE PROCEDURE ops.usp_AppendAudit
    @Actor VARCHAR(16), @Action VARCHAR(64), @Env VARCHAR(7) = NULL, @EntityType VARCHAR(32) = NULL,
    @EntityId UNIQUEIDENTIFIER = NULL, @DetailsJson NVARCHAR(MAX) = NULL, @AuditId UNIQUEIDENTIFIER = NULL OUTPUT
AS
BEGIN
    SET NOCOUNT ON;
    SET XACT_ABORT ON;
    BEGIN TRANSACTION;                                  -- joins the caller's transaction when there is one
        DECLARE @rc INT;
        EXEC @rc = sp_getapplock @Resource = N'ops.AuditLog.chain', @LockMode = 'Exclusive', @LockOwner = 'Transaction', @LockTimeout = 10000;
        IF @rc < 0 THROW 51020, 'Could not lock the audit chain.', 1;
        DECLARE @Prev BINARY(32) = ISNULL((SELECT TOP (1) RowHash FROM ops.AuditLog ORDER BY Seq DESC), CAST(REPLICATE(CHAR(0), 32) AS BINARY(32)));
        DECLARE @Now DATETIME2(3) = SYSUTCDATETIME();
        SET @AuditId = NEWID();
        INSERT INTO ops.AuditLog (AuditId, OccurredUtc, Actor, Action, Env, EntityType, EntityId, DetailsJson, PrevHash, RowHash)
        VALUES (@AuditId, @Now, @Actor, @Action, @Env, @EntityType, @EntityId, @DetailsJson, @Prev,
                HASHBYTES('SHA2_256', ops.fn_AuditCanonical(@AuditId, @Now, @Actor, @Action, @Env, @EntityType, @EntityId, @DetailsJson, @Prev)));
    COMMIT TRANSACTION;
END;
GO
CREATE PROCEDURE ops.usp_VerifyAuditChain @FirstBadSeq BIGINT OUTPUT, @RowsChecked BIGINT OUTPUT, @LastHash BINARY(32) OUTPUT AS
BEGIN
    SET NOCOUNT ON;
    WITH chain AS (
        SELECT Seq, PrevHash, RowHash,
               LAG(RowHash, 1, CAST(REPLICATE(CHAR(0), 32) AS BINARY(32))) OVER (ORDER BY Seq) AS ExpectedPrev,
               HASHBYTES('SHA2_256', ops.fn_AuditCanonical(AuditId, OccurredUtc, Actor, Action, Env, EntityType, EntityId, DetailsJson, PrevHash)) AS Recomputed
        FROM ops.AuditLog)
    SELECT @FirstBadSeq = MIN(Seq) FROM chain WHERE PrevHash <> ExpectedPrev OR RowHash <> Recomputed;
    SELECT @RowsChecked = COUNT_BIG(*) FROM ops.AuditLog;
    SELECT TOP (1) @LastHash = RowHash FROM ops.AuditLog ORDER BY Seq DESC;
END;
GO

/* A halt survives restarts: the engine reads the latest row per scope at startup. Append-only. */
CREATE TABLE ops.TradingHalt (
    Seq         BIGINT IDENTITY(1,1) NOT NULL,
    HaltId      UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Halt_Id DEFAULT NEWID(),
    Scope       VARCHAR(7)     NOT NULL,             -- ALL or one environment
    Action      VARCHAR(6)     NOT NULL,
    Actor       VARCHAR(16)    NOT NULL,
    Reason      NVARCHAR(400)  NOT NULL,
    CreatedUtc  DATETIME2(3)   NOT NULL CONSTRAINT DF_Halt_Created DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_TradingHalt PRIMARY KEY NONCLUSTERED (HaltId),
    CONSTRAINT CK_Halt_Scope CHECK (Scope IN ('ALL','VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_Halt_Action CHECK (Action IN ('HALT','RESUME')),
    CONSTRAINT CK_Halt_Actor CHECK (Actor IN ('USER','SYSTEM','TELEGRAM')),
    CONSTRAINT CK_Halt_TelegramHaltsOnly CHECK (Actor <> 'TELEGRAM' OR Action = 'HALT')
);
CREATE UNIQUE CLUSTERED INDEX CX_TradingHalt ON ops.TradingHalt (Seq);
GO
/* Your promotion decisions, with the gate results you saw. Append-only. */
CREATE TABLE trd.Promotion (
    Seq             BIGINT IDENTITY(1,1) NOT NULL,
    PromotionId     UNIQUEIDENTIFIER NOT NULL CONSTRAINT DF_Promotion_Id DEFAULT NEWID(),
    FromBotId       UNIQUEIDENTIFIER NOT NULL,
    FromEnv         VARCHAR(7)     NOT NULL,
    ToBotId         UNIQUEIDENTIFIER NOT NULL,
    ToEnv           VARCHAR(7)     NOT NULL,
    GateResultsJson NVARCHAR(MAX)  NOT NULL,
    OpenReconDiffs  INT            NOT NULL,
    DecidedBy       NVARCHAR(64)   NOT NULL,
    Note            NVARCHAR(400)  NULL,
    CreatedUtc      DATETIME2(3)   NOT NULL CONSTRAINT DF_Promotion_Created DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_Promotion PRIMARY KEY NONCLUSTERED (PromotionId),
    CONSTRAINT FK_Promotion_From FOREIGN KEY (FromBotId, FromEnv) REFERENCES trd.Bot (BotId, Env),
    CONSTRAINT FK_Promotion_To FOREIGN KEY (ToBotId, ToEnv) REFERENCES trd.Bot (BotId, Env),
    CONSTRAINT CK_Promotion_Path CHECK ((FromEnv = 'VIRTUAL' AND ToEnv = 'PAPER') OR (FromEnv = 'PAPER' AND ToEnv = 'LIVE')),
    CONSTRAINT CK_Promotion_NoOpenDiffs CHECK (OpenReconDiffs = 0),
    CONSTRAINT CK_Promotion_Json CHECK (ISJSON(GateResultsJson) = 1)
);
CREATE UNIQUE CLUSTERED INDEX CX_Promotion ON trd.Promotion (Seq);
GO

/* ---------------------------------------------------------------- views */
CREATE VIEW trd.vCurrentAssignment AS
SELECT BotId, Env, InstrumentId, AssignmentId, StrategyId, ParamsJson, Source, AiDecisionId, EffectiveUtc
FROM (SELECT sa.*, ROW_NUMBER() OVER (PARTITION BY sa.BotId, sa.InstrumentId ORDER BY sa.Seq DESC) AS rn
      FROM trd.StrategyAssignment AS sa) AS x
WHERE x.rn = 1;
GO
CREATE VIEW trd.vEffectiveRiskLimits AS
SELECT x.*
FROM (SELECT r.*, ROW_NUMBER() OVER (PARTITION BY r.AccountId ORDER BY r.Seq DESC) AS rn
      FROM trd.RiskLimitSet AS r
      WHERE r.EffectiveFromUtc <= CAST(SYSUTCDATETIME() AS DATETIME2(3))) AS x  -- same precision as the column and the trigger
WHERE x.rn = 1;
GO
/* Executions that count: a corrected execution is replaced by its correction. */
CREATE VIEW trd.vEffectiveExecution AS
SELECT e.*
FROM trd.Execution AS e
WHERE NOT EXISTS (SELECT 1 FROM trd.Execution AS c WHERE c.CorrectsExecutionId = e.ExecutionId);
GO
CREATE VIEW ops.vTradingHalt AS
SELECT Scope, Action, Actor, Reason, CreatedUtc
FROM (SELECT h.*, ROW_NUMBER() OVER (PARTITION BY h.Scope ORDER BY h.Seq DESC) AS rn FROM ops.TradingHalt AS h) AS x
WHERE x.rn = 1;
GO
CREATE VIEW ai.vMonthlySpend AS
SELECT DATEFROMPARTS(YEAR(StartedUtc), MONTH(StartedUtc), 1) AS MonthUtc, SUM(CostUsd) AS CostUsd, COUNT_BIG(*) AS Calls
FROM ai.[Call]
GROUP BY DATEFROMPARTS(YEAR(StartedUtc), MONTH(StartedUtc), 1);
GO

/* ---------------------------------------------------------------- append-only guards */
DECLARE @t NVARCHAR(300), @sql NVARCHAR(MAX);
DECLARE guards CURSOR LOCAL FAST_FORWARD FOR
    SELECT v FROM (VALUES
        (N'trd.StrategyAssignment'), (N'trd.RiskLimitSet'), (N'trd.RiskDecision'), (N'trd.OrderIntent'), (N'trd.BrokerOrder'),
        (N'trd.OrderEvent'), (N'trd.Execution'), (N'trd.Commission'), (N'trd.FxConversion'), (N'trd.CashLedger'),
        (N'trd.TradeExecution'), (N'trd.Promotion'), (N'ai.BudgetPolicy'), (N'ai.RegimeSnapshot'), (N'ai.[Call]'),
        (N'ai.Decision'), (N'ai.DecisionItem'), (N'ops.SettingsVersion'), (N'ops.SystemEvent'), (N'ops.TradingHalt'),
        (N'ops.AuditLog')) AS t(v);
OPEN guards;
FETCH NEXT FROM guards INTO @t;
WHILE @@FETCH_STATUS = 0
BEGIN
    SET @sql = N'CREATE TRIGGER ' + PARSENAME(@t, 2) + N'.TR_' + REPLACE(REPLACE(PARSENAME(@t, 1), N'[', N''), N']', N'') + N'_AppendOnly ON ' + @t
             + N' INSTEAD OF UPDATE, DELETE AS BEGIN SET NOCOUNT ON; THROW 51000, ''This table is append-only.'', 1; END;';
    EXEC sys.sp_executesql @sql;
    FETCH NEXT FROM guards INTO @t;
END;
CLOSE guards;
DEALLOCATE guards;
GO

/* ---------------------------------------------------------------- permissions */
CREATE ROLE app_engine AUTHORIZATION dbo;
CREATE ROLE app_report AUTHORIZATION dbo;
GO
GRANT SELECT, INSERT ON SCHEMA::ref TO app_engine;
GRANT SELECT, INSERT ON SCHEMA::md  TO app_engine;
GRANT SELECT, INSERT ON SCHEMA::trd TO app_engine;
GRANT SELECT, INSERT ON SCHEMA::ai  TO app_engine;
GRANT SELECT, INSERT ON SCHEMA::ops TO app_engine;
GRANT UPDATE ON ref.Instrument TO app_engine;
GRANT UPDATE ON ref.TradingSession TO app_engine;
GRANT UPDATE ON ref.Strategy TO app_engine;
GRANT UPDATE, DELETE ON ref.WatchlistItem TO app_engine;
GRANT UPDATE ON ref.Watchlist TO app_engine;
GRANT UPDATE ON trd.Account TO app_engine;
GRANT UPDATE ON trd.Bot TO app_engine;
GRANT UPDATE ON trd.ScannerSuggestion TO app_engine;
GRANT UPDATE ON trd.UniverseEntry TO app_engine;
GRANT UPDATE ON trd.OrderState TO app_engine;
GRANT UPDATE, DELETE ON trd.Position TO app_engine;
GRANT UPDATE, DELETE ON trd.SymbolOwner TO app_engine;
GRANT UPDATE ON trd.Trade TO app_engine;
GRANT UPDATE ON trd.ReconciliationRun TO app_engine;
GRANT UPDATE ON trd.DailyAccountSnapshot TO app_engine;
GRANT UPDATE ON ref.EarningsEvent TO app_engine;
GRANT UPDATE ON trd.ReconciliationDiff TO app_engine;
GRANT UPDATE ON md.DataGap TO app_engine;
GRANT UPDATE ON ops.AppUser TO app_engine;
GRANT UPDATE ON ops.AlertLog TO app_engine;
GRANT UPDATE ON ops.Heartbeat TO app_engine;
GRANT EXECUTE ON ops.usp_AppendAudit TO app_engine;
GRANT EXECUTE ON ops.usp_VerifyAuditChain TO app_engine;
GRANT EXECUTE ON md.usp_PurgeBar5s TO app_engine;
DENY INSERT ON ops.AuditLog TO app_engine;
DENY UPDATE, DELETE ON trd.StrategyAssignment TO app_engine;
DENY UPDATE, DELETE ON trd.RiskLimitSet TO app_engine;
DENY UPDATE, DELETE ON trd.RiskDecision TO app_engine;
DENY UPDATE, DELETE ON trd.OrderIntent TO app_engine;
DENY UPDATE, DELETE ON trd.BrokerOrder TO app_engine;
DENY UPDATE, DELETE ON trd.OrderEvent TO app_engine;
DENY UPDATE, DELETE ON trd.Execution TO app_engine;
DENY UPDATE, DELETE ON trd.Commission TO app_engine;
DENY UPDATE, DELETE ON trd.FxConversion TO app_engine;
DENY UPDATE, DELETE ON trd.CashLedger TO app_engine;
DENY UPDATE, DELETE ON trd.TradeExecution TO app_engine;
DENY UPDATE, DELETE ON trd.Promotion TO app_engine;
DENY UPDATE, DELETE ON ai.BudgetPolicy TO app_engine;
DENY UPDATE, DELETE ON ai.RegimeSnapshot TO app_engine;
DENY UPDATE, DELETE ON ai.[Call] TO app_engine;
DENY UPDATE, DELETE ON ai.Decision TO app_engine;
DENY UPDATE, DELETE ON ai.DecisionItem TO app_engine;
DENY UPDATE, DELETE ON ops.SettingsVersion TO app_engine;
DENY UPDATE, DELETE ON ops.SystemEvent TO app_engine;
DENY UPDATE, DELETE ON ops.TradingHalt TO app_engine;
DENY UPDATE, DELETE ON ops.AuditLog TO app_engine;
GRANT SELECT ON SCHEMA::ref TO app_report;
GRANT SELECT ON SCHEMA::md  TO app_report;
GRANT SELECT ON SCHEMA::trd TO app_report;
GRANT SELECT ON SCHEMA::ai  TO app_report;
DENY SELECT ON ops.AppUser TO app_report;
GO
