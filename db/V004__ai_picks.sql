/* V004__ai_picks.sql : Claude picks the day's stocks from the scanner's list, where an environment's Settings turn
   it on (off everywhere by default).
   Applied by `tradingctl migrate` as a db_owner login. Batches are separated by GO.

   1. ai.[Call] takes the PICKS purpose: the 8:45 call that reads the day's suggestions.
   2. trd.ScannerSuggestion keeps Claude's verdict on each suggestion it judged: PICK or PASS, the rank among the
      picks (1 is the most wanted), its reason and when. A pick is then approved for its day like one of yours, with
      an AI audit row; a pass stays PENDING, so you can still approve it yourself. The four columns are all set or
      all empty, and set once: a verdict is never changed or taken back. */
SET ANSI_NULLS ON;
SET QUOTED_IDENTIFIER ON;
GO

/* ---------------------------------------------------------------- 1. the PICKS purpose */
ALTER TABLE ai.[Call] DROP CONSTRAINT CK_AiCall_Purpose;
GO
ALTER TABLE ai.[Call] WITH CHECK ADD CONSTRAINT CK_AiCall_Purpose CHECK (Purpose IN ('MORNING','HOURLY','EVENT','HOLD_EXIT','DAILY_REVIEW','PICKS'));
GO

/* ---------------------------------------------------------------- 2. Claude's verdict on a suggestion */
ALTER TABLE trd.ScannerSuggestion ADD
    AiVerdict    VARCHAR(4)    NULL,
    AiRank       INT           NULL,
    AiReason     NVARCHAR(400) NULL,
    AiDecidedUtc DATETIME2(3)  NULL;
GO
ALTER TABLE trd.ScannerSuggestion WITH CHECK ADD
    CONSTRAINT CK_Suggestion_AiVerdict CHECK (AiVerdict IS NULL OR AiVerdict IN ('PICK','PASS')),
    -- ISNULL throughout: a CHECK passes on UNKNOWN, so no part may compare a NULL.
    CONSTRAINT CK_Suggestion_Ai CHECK (
        (AiVerdict IS NULL AND AiRank IS NULL AND AiReason IS NULL AND AiDecidedUtc IS NULL)
     OR (ISNULL(AiVerdict, '') = 'PICK' AND ISNULL(AiRank, 0) >= 1 AND LEN(ISNULL(AiReason, N'')) > 0
         AND AiDecidedUtc IS NOT NULL)
     OR (ISNULL(AiVerdict, '') = 'PASS' AND AiRank IS NULL AND LEN(ISNULL(AiReason, N'')) > 0
         AND AiDecidedUtc IS NOT NULL));
GO
CREATE TRIGGER trd.TR_Suggestion_AiOnce ON trd.ScannerSuggestion AFTER UPDATE AS
BEGIN
    SET NOCOUNT ON;
    IF EXISTS (
        SELECT 1
        FROM deleted AS d
        JOIN inserted AS i ON i.SuggestionId = d.SuggestionId
        WHERE d.AiVerdict IS NOT NULL
          AND (i.AiVerdict IS NULL OR i.AiVerdict <> d.AiVerdict OR ISNULL(i.AiRank, 0) <> ISNULL(d.AiRank, 0)
               OR i.AiReason <> d.AiReason OR i.AiDecidedUtc <> d.AiDecidedUtc))
        THROW 51060, 'TR_Suggestion_AiOnce: a suggestion''s AI verdict is set once and never changed.', 1;
END;
GO
