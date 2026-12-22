// The limits as tradingd serves them, for the Settings page's tests: the 17 fields and Doc 7, 7.2's defaults, copied
// from the API's own output (api::limits::fields() and LimitValues of risk::Limits' defaults).
import type { LimitField, LimitValues } from '../api/types.gen'

export const FIELDS: LimitField[] = [
  {
    "key": "riskPerTradePct",
    "label": "Risk per trade",
    "unit": "% of equity",
    "note": "The loss if the stop fills at its price",
    "kind": "decimal",
    "min": "0",
    "minExclusive": true,
    "max": "5",
    "decimals": 2,
    "looser": "higher"
  },
  {
    "key": "maxPositionPct",
    "label": "Max position",
    "unit": "% of equity",
    "note": null,
    "kind": "decimal",
    "min": "0",
    "minExclusive": true,
    "max": "100",
    "decimals": 2,
    "looser": "higher"
  },
  {
    "key": "maxStrategySharePct",
    "label": "Max share of one strategy",
    "unit": "% of equity",
    "note": "Positions plus working entries",
    "kind": "decimal",
    "min": "0",
    "minExclusive": true,
    "max": "100",
    "decimals": 2,
    "looser": "higher"
  },
  {
    "key": "maxOpenPositions",
    "label": "Max open positions",
    "unit": null,
    "note": "Positions plus working entries",
    "kind": "count",
    "min": "1",
    "minExclusive": false,
    "max": "100",
    "decimals": 0,
    "looser": "higher"
  },
  {
    "key": "maxTradesPerDay",
    "label": "Max entries a day",
    "unit": null,
    "note": "Entries with a fill, plus working ones",
    "kind": "count",
    "min": "1",
    "minExclusive": false,
    "max": "500",
    "decimals": 0,
    "looser": "higher"
  },
  {
    "key": "maxOrdersPerMinute",
    "label": "Max order actions a minute",
    "unit": null,
    "note": "A bracket counts once; this stops runaway loops",
    "kind": "count",
    "min": "1",
    "minExclusive": false,
    "max": "60",
    "decimals": 0,
    "looser": "higher"
  },
  {
    "key": "maxDailyLossPct",
    "label": "Max daily loss",
    "unit": "% of start-of-day equity",
    "note": "Trading P&L only, including this trade's stop",
    "kind": "decimal",
    "min": "0",
    "minExclusive": true,
    "max": "50",
    "decimals": 2,
    "looser": "higher"
  },
  {
    "key": "maxDrawdownPct",
    "label": "Max drawdown",
    "unit": "% below the peak",
    "note": "Trading equity; reaching it suspends the account",
    "kind": "decimal",
    "min": "0",
    "minExclusive": true,
    "max": "90",
    "decimals": 2,
    "looser": "higher"
  },
  {
    "key": "maxOvernightExposurePct",
    "label": "Max overnight exposure",
    "unit": "% of equity",
    "note": "Applied at the hold-or-exit time and to late entries",
    "kind": "decimal",
    "min": "0",
    "minExclusive": false,
    "max": "100",
    "decimals": 2,
    "looser": "higher"
  },
  {
    "key": "maxOrderValueCad",
    "label": "Max order value",
    "unit": "CAD",
    "note": "A backstop against a sizing bug",
    "kind": "decimal",
    "min": "0",
    "minExclusive": true,
    "max": "999999999999999",
    "decimals": 4,
    "looser": "higher"
  },
  {
    "key": "maxHoldingDays",
    "label": "Max holding days",
    "unit": "sessions",
    "note": "The entry day is day 1; 1 means never overnight",
    "kind": "count",
    "min": "1",
    "minExclusive": false,
    "max": "60",
    "decimals": 0,
    "looser": "higher"
  },
  {
    "key": "minPriceUsd",
    "label": "Min share price",
    "unit": "USD",
    "note": null,
    "kind": "decimal",
    "min": "0",
    "minExclusive": false,
    "max": "999999999999",
    "decimals": 6,
    "looser": "lower"
  },
  {
    "key": "maxSpreadBps",
    "label": "Max spread",
    "unit": "basis points of the mid",
    "note": null,
    "kind": "count",
    "min": "1",
    "minExclusive": false,
    "max": "1000",
    "decimals": 0,
    "looser": "higher"
  },
  {
    "key": "maxParticipationPct",
    "label": "Max share of volume",
    "unit": "%",
    "note": "Of the median 1-minute volume over the last 20 bars",
    "kind": "decimal",
    "min": "0",
    "minExclusive": true,
    "max": "25",
    "decimals": 2,
    "looser": "higher"
  },
  {
    "key": "allowWeekendHolds",
    "label": "Weekend holds",
    "unit": null,
    "note": "The overnight cap still applies",
    "kind": "flag",
    "min": null,
    "minExclusive": false,
    "max": null,
    "decimals": 0,
    "looser": "higher"
  },
  {
    "key": "holdThroughEarnings",
    "label": "Hold through earnings",
    "unit": null,
    "note": "An earnings gap can jump straight past a stop",
    "kind": "flag",
    "min": null,
    "minExclusive": false,
    "max": null,
    "decimals": 0,
    "looser": "higher"
  },
  {
    "key": "entryCutoffMinutes",
    "label": "Entry cutoff",
    "unit": "minutes before the close",
    "note": "Shifts with early closes",
    "kind": "count",
    "min": "0",
    "minExclusive": false,
    "max": "120",
    "decimals": 0,
    "looser": "lower"
  }
]

/** Paper and Live's defaults on CAD 100,000. */
export const BROKER_DEFAULTS: LimitValues = {"riskPerTradePct": "0.5", "maxPositionPct": "20", "maxStrategySharePct": "50", "maxOpenPositions": 5, "maxTradesPerDay": 10, "maxOrdersPerMinute": 20, "maxDailyLossPct": "2", "maxDrawdownPct": "10", "maxOvernightExposurePct": "50", "maxOrderValueCad": "20000", "maxHoldingDays": 5, "minPriceUsd": "5", "maxSpreadBps": 30, "maxParticipationPct": "2", "allowWeekendHolds": true, "holdThroughEarnings": false, "entryCutoffMinutes": 15}

/** Virtual's defaults on CAD 25,000. */
export const VIRTUAL_DEFAULTS: LimitValues = {"riskPerTradePct": "1", "maxPositionPct": "25", "maxStrategySharePct": "60", "maxOpenPositions": 10, "maxTradesPerDay": 40, "maxOrdersPerMinute": 30, "maxDailyLossPct": "5", "maxDrawdownPct": "30", "maxOvernightExposurePct": "100", "maxOrderValueCad": "6200", "maxHoldingDays": 60, "minPriceUsd": "5", "maxSpreadBps": 50, "maxParticipationPct": "5", "allowWeekendHolds": true, "holdThroughEarnings": false, "entryCutoffMinutes": 15}
