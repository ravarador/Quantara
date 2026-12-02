/* V002__engine_restore.sql : what the engine needs to take a Virtual account back at a start (Stage 5, B54 part 2).
   Applied by `tradingctl migrate` as a db_owner login. Batches are separated by GO.

   trd.Execution.UsdCadRate: CAD for one USD at the fill. The adjusted cost base in CAD is built from each purchase
   at its own rate (Doc 3, 3.10), so the rate is kept with the fill and a position can be rebuilt exactly.

   trd.EngineState: one row an account, the engine's own notes that no other table holds: what it knows about each
   position beyond its numbers (strategy, stop, target, the session it was opened in), the last daily snapshot's
   working figures and its counters. Small, replaced whole in the same transaction as the step that changed it, and
   read back only by the engine at a start. The books themselves stay in their own tables. */
SET ANSI_NULLS ON;
SET QUOTED_IDENTIFIER ON;
GO
ALTER TABLE trd.Execution ADD UsdCadRate DECIMAL(18,8) NULL
    CONSTRAINT CK_Execution_UsdCadRate CHECK (UsdCadRate IS NULL OR UsdCadRate > 0);
GO
CREATE TABLE trd.EngineState (
    AccountId   UNIQUEIDENTIFIER NOT NULL,
    Env         VARCHAR(7)       NOT NULL,
    StateJson   NVARCHAR(MAX)    NOT NULL,
    UpdatedUtc  DATETIME2(3)     NOT NULL CONSTRAINT DF_EngineState_Updated DEFAULT SYSUTCDATETIME(),
    CONSTRAINT PK_EngineState PRIMARY KEY (AccountId),
    CONSTRAINT FK_EngineState_Account FOREIGN KEY (AccountId, Env) REFERENCES trd.Account (AccountId, Env),
    CONSTRAINT CK_EngineState_Env CHECK (Env IN ('VIRTUAL','PAPER','LIVE')),
    CONSTRAINT CK_EngineState_Json CHECK (ISJSON(StateJson) = 1)
);
GO
GRANT UPDATE ON trd.EngineState TO app_engine;
GO
