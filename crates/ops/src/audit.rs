//! The audit log's hash chain (Doc 10, 10.4; SEC-4), worked out exactly as SQL Server works it out in
//! `ops.fn_AuditCanonical`, `ops.usp_AppendAudit` and `ops.usp_VerifyAuditChain`. A chain kept here and a chain read
//! back from the database are checked the same way, and a test in `store` shows the two agree byte for byte.
//!
//! Each row's hash is SHA-256 of its canonical text, `|`-separated, as UTF-16LE (the bytes `HASHBYTES` sees in an
//! `NVARCHAR`), and the text ends with the previous row's hash. Changing, removing or inserting a row therefore
//! breaks every hash after it. The first row's previous hash is 32 zero bytes.

use crate::health::Env;
use chrono::{DateTime, TimeDelta, Timelike, Utc};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt;

/// The previous hash of the first row.
pub const GENESIS: [u8; 32] = [0; 32];

/// `CK_Audit_Actor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Actor {
    User,
    System,
    Ai,
    Telegram,
}

impl Actor {
    pub const fn db_name(self) -> &'static str {
        match self {
            Actor::User => "USER",
            Actor::System => "SYSTEM",
            Actor::Ai => "AI",
            Actor::Telegram => "TELEGRAM",
        }
    }

    pub fn from_db(text: &str) -> Option<Actor> {
        [Actor::User, Actor::System, Actor::Ai, Actor::Telegram]
            .into_iter()
            .find(|a| a.db_name() == text)
    }
}

impl Env {
    /// `CK_Audit_Env`.
    pub const fn db_name(self) -> &'static str {
        match self {
            Env::Virtual => "VIRTUAL",
            Env::Paper => "PAPER",
            Env::Live => "LIVE",
        }
    }

    pub fn from_db(text: &str) -> Option<Env> {
        [Env::Virtual, Env::Paper, Env::Live]
            .into_iter()
            .find(|e| e.db_name() == text)
    }
}

/// What happened, before it has a place in the chain: the arguments of `ops.usp_AppendAudit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub actor: Actor,
    pub action: String,
    pub env: Option<Env>,
    pub entity_type: Option<String>,
    pub entity_id: Option<u128>,
    pub details_json: Option<String>,
}

impl Event {
    pub fn new(actor: Actor, action: &str) -> Event {
        Event {
            actor,
            action: action.to_string(),
            env: None,
            entity_type: None,
            entity_id: None,
            details_json: None,
        }
    }

    pub fn env(mut self, env: Env) -> Event {
        self.env = Some(env);
        self
    }

    pub fn entity(mut self, kind: &str, id: u128) -> Event {
        self.entity_type = Some(kind.to_string());
        self.entity_id = Some(id);
        self
    }

    /// The details as compact JSON text, which is what the row stores and hashes.
    pub fn details(mut self, json: &serde_json::Value) -> Event {
        self.details_json = Some(json.to_string());
        self
    }

    /// The table's own rules: column sizes, `CK_Audit_NoPipes` and `CK_Audit_Json`. The actor and environment are
    /// enums, so `CK_Audit_Actor` and `CK_Audit_Env` hold by construction.
    pub fn check(&self) -> Result<(), AuditError> {
        let bad = |why: String| Err(AuditError::Refused(why));
        if self.action.is_empty() || self.action.len() > 64 || !self.action.is_ascii() {
            return bad(format!(
                "the action must be 1 to 64 ASCII characters, not {:?}",
                self.action
            ));
        }
        if self.action.contains('|') {
            return bad(format!("the action {:?} contains a |", self.action));
        }
        if let Some(t) = &self.entity_type
            && (t.is_empty() || t.len() > 32 || !t.is_ascii() || t.contains('|'))
        {
            return bad(format!(
                "the entity type must be 1 to 32 ASCII characters without a |, not {t:?}"
            ));
        }
        if self.entity_id.is_some() != self.entity_type.is_some() {
            return bad("an entity needs both its type and its id".into());
        }
        if let Some(j) = &self.details_json
            && serde_json::from_str::<serde_json::Value>(j).is_err()
        {
            return bad(format!("the details are not JSON: {j:?}"));
        }
        Ok(())
    }
}

/// One row of `ops.AuditLog`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub seq: u64,
    pub audit_id: u128,
    /// `OccurredUtc`, to the millisecond.
    pub at: DateTime<Utc>,
    pub event: Event,
    pub prev_hash: [u8; 32],
    pub row_hash: [u8; 32],
}

impl Row {
    /// The hash this row should have, from its own fields.
    pub fn expected_hash(&self) -> [u8; 32] {
        row_hash(&canonical(
            self.audit_id,
            self.at,
            &self.event,
            &self.prev_hash,
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditError {
    /// The database would refuse the row.
    Refused(String),
    /// `UQ_AuditLog_Id`.
    DuplicateId(u128),
}

impl fmt::Display for AuditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuditError::Refused(why) => write!(f, "audit row refused: {why}"),
            AuditError::DuplicateId(id) => {
                write!(f, "audit id {} is already in the chain", guid_text(*id))
            }
        }
    }
}

impl std::error::Error for AuditError {}

/// A `UNIQUEIDENTIFIER` as `CONVERT(NCHAR(36), ...)` writes it: upper-case hex in 8-4-4-4-12 groups.
pub fn guid_text(id: u128) -> String {
    let h = format!("{id:032X}");
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// The reverse of [`guid_text`], in either case.
pub fn parse_guid(text: &str) -> Option<u128> {
    let t = text.trim();
    let groups: Vec<&str> = t.split('-').collect();
    let sizes: Vec<usize> = groups.iter().map(|g| g.len()).collect();
    if sizes != [8, 4, 4, 4, 12]
        || !groups
            .iter()
            .all(|g| g.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return None;
    }
    u128::from_str_radix(&groups.concat(), 16).ok()
}

/// A time as `DATETIME2(3)` holds it: rounded half up to the millisecond, as SQL Server rounds into that type.
pub fn to_millis(at: DateTime<Utc>) -> DateTime<Utc> {
    let nanos = at.nanosecond() % 1_000_000_000;
    let base = at - TimeDelta::nanoseconds(i64::from(nanos));
    let ms = (nanos + 500_000) / 1_000_000;
    base + TimeDelta::milliseconds(i64::from(ms))
}

/// `CONVERT(NVARCHAR(30), @At, 127)` of a `DATETIME2(3)`: the milliseconds are left out when they are zero.
pub fn time_text(at: DateTime<Utc>) -> String {
    let at = to_millis(at);
    let ms = at.nanosecond() / 1_000_000;
    let whole = at.format("%Y-%m-%dT%H:%M:%S").to_string();
    if ms == 0 {
        whole
    } else {
        format!("{whole}.{ms:03}")
    }
}

/// Upper-case hex without `0x`, as `CONVERT(NVARCHAR(64), @Prev, 2)` writes it.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// A missing entity id in the canonical text: 36 spaces, not nothing. The function writes
/// `ISNULL(CONVERT(NCHAR(36), @EntityId), N'')`, and `ISNULL` takes the type of its first argument, so the empty
/// string becomes an `NCHAR(36)` of spaces. Every row already in a database was hashed that way (V001 is applied and
/// can't change), so the chain here does the same; the SQL Server test in `store` caught it.
fn no_entity_id() -> String {
    " ".repeat(36)
}

/// `ops.fn_AuditCanonical`.
pub fn canonical(audit_id: u128, at: DateTime<Utc>, e: &Event, prev: &[u8; 32]) -> String {
    [
        guid_text(audit_id),
        time_text(at),
        e.actor.db_name().to_string(),
        e.action.clone(),
        e.env.map(|v| v.db_name().to_string()).unwrap_or_default(),
        e.entity_type.clone().unwrap_or_default(),
        e.entity_id.map(guid_text).unwrap_or_else(no_entity_id),
        e.details_json.clone().unwrap_or_default(),
        hex(prev),
    ]
    .join("|")
}

/// `HASHBYTES('SHA2_256', ...)` of an `NVARCHAR`: SHA-256 of its UTF-16LE bytes.
pub fn row_hash(canonical: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    for unit in canonical.encode_utf16() {
        h.update(unit.to_le_bytes());
    }
    h.finalize().into()
}

/// What `ops.usp_VerifyAuditChain` returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    /// The first row whose previous hash isn't the hash of the row before it, or whose own hash doesn't match its
    /// fields. None when the chain is whole.
    pub first_bad: Option<u64>,
    pub rows_checked: u64,
    pub last_hash: Option<[u8; 32]>,
}

impl Verified {
    pub fn is_whole(&self) -> bool {
        self.first_bad.is_none()
    }
}

/// Checks rows in `Seq` order, as the procedure does. Gaps in `Seq` are allowed, as an IDENTITY column can skip,
/// but a removed row still shows, because the next row's previous hash no longer matches.
pub fn verify(rows: &[Row]) -> Verified {
    let mut sorted: Vec<&Row> = rows.iter().collect();
    sorted.sort_by_key(|r| r.seq);
    let mut expected_prev = GENESIS;
    let mut first_bad = None;
    for r in &sorted {
        if first_bad.is_none() && (r.prev_hash != expected_prev || r.row_hash != r.expected_hash())
        {
            first_bad = Some(r.seq);
        }
        expected_prev = r.row_hash;
    }
    Verified {
        first_bad,
        rows_checked: sorted.len() as u64,
        last_hash: sorted.last().map(|r| r.row_hash),
    }
}

/// A chain kept in memory: what the engine writes when it runs offline, and the model the database's chain is
/// checked against.
#[derive(Debug, Clone, Default)]
pub struct Chain {
    rows: Vec<Row>,
    ids: HashSet<u128>,
}

impl Chain {
    pub fn new() -> Chain {
        Chain::default()
    }

    /// Adds a row as `ops.usp_AppendAudit` would, with its id and time given rather than drawn, so a run can be
    /// repeated. A refused event adds nothing.
    pub fn append(
        &mut self,
        id: u128,
        at: DateTime<Utc>,
        event: Event,
    ) -> Result<&Row, AuditError> {
        event.check()?;
        if self.ids.contains(&id) {
            return Err(AuditError::DuplicateId(id));
        }
        let prev_hash = self.rows.last().map_or(GENESIS, |r| r.row_hash);
        let at = to_millis(at);
        let row_hash = row_hash(&canonical(id, at, &event, &prev_hash));
        self.ids.insert(id);
        self.rows.push(Row {
            seq: self.rows.len() as u64 + 1,
            audit_id: id,
            at,
            event,
            prev_hash,
            row_hash,
        });
        Ok(self.rows.last().expect("just added"))
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn verify(&self) -> Verified {
        verify(&self.rows)
    }

    /// What the 5:00 PM summary carries (Doc 10, 10.4): the latest row number and the first 16 hex digits of its
    /// hash, to compare with the audit page later.
    pub fn anchor(&self) -> Option<(u64, String)> {
        self.rows
            .last()
            .map(|r| (r.seq, hex(&r.row_hash)[..16].to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t(ms: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 27, 14, 30, 0).unwrap()
            + TimeDelta::milliseconds(i64::from(ms))
    }

    #[test]
    fn texts_match_what_sql_server_writes() {
        // Each value was read from SQL Server 2022 with the same CONVERT the function uses.
        assert_eq!(time_text(t(0)), "2026-11-27T14:30:00");
        assert_eq!(time_text(t(120)), "2026-11-27T14:30:00.120");
        assert_eq!(time_text(t(5)), "2026-11-27T14:30:00.005");
        assert_eq!(
            guid_text(0x0000000a_0000_0000_0000_0000000000ff),
            "0000000A-0000-0000-0000-0000000000FF"
        );
        assert_eq!(hex(&[0x00, 0xAB]), "00AB");
        assert_eq!(
            hex(&row_hash("ab")),
            "8FB20EF63CED4145FC2E983FFE597D1DCFF39154C3BF21F0FA9DDE6A0C50FDC9"
        );
    }

    #[test]
    fn times_round_half_up_to_the_millisecond() {
        let base = t(0);
        // SQL Server: 14:30:00.1235 becomes .124 and .1225 becomes .123.
        assert_eq!(to_millis(base + TimeDelta::microseconds(123_500)), t(124));
        assert_eq!(to_millis(base + TimeDelta::microseconds(122_500)), t(123));
        assert_eq!(to_millis(base + TimeDelta::microseconds(122_499)), t(122));
        assert_eq!(
            to_millis(base + TimeDelta::microseconds(999_600)),
            base + TimeDelta::seconds(1)
        );
    }

    #[test]
    fn guids_read_back() {
        for id in [
            0u128,
            1,
            u128::MAX,
            0x0123_4567_89ab_cdef_0011_2233_4455_6677,
        ] {
            assert_eq!(parse_guid(&guid_text(id)), Some(id));
            assert_eq!(parse_guid(&guid_text(id).to_lowercase()), Some(id));
        }
        for bad in [
            "",
            "0000000A-0000-0000-0000-0000000000F",
            "0000000A00000000000000000000000000FF",
            "G000000A-0000-0000-0000-0000000000FF",
        ] {
            assert_eq!(parse_guid(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_canonical_text_has_every_field_in_order() {
        let e = Event::new(Actor::System, "ENTRIES_SUSPENDED")
            .env(Env::Virtual)
            .entity("ACCOUNT", 7)
            .details(&serde_json::json!({"checks": ["Database"]}));
        assert_eq!(
            canonical(1, t(0), &e, &GENESIS),
            format!(
                "00000000-0000-0000-0000-000000000001|2026-11-27T14:30:00|SYSTEM|ENTRIES_SUSPENDED|VIRTUAL|ACCOUNT|\
                 00000000-0000-0000-0000-000000000007|{{\"checks\":[\"Database\"]}}|{}",
                "0".repeat(64)
            )
        );
        let bare = Event::new(Actor::User, "SIGN_IN");
        assert_eq!(
            canonical(2, t(1), &bare, &[0xFF; 32]),
            format!(
                "00000000-0000-0000-0000-000000000002|2026-11-27T14:30:00.001|USER|SIGN_IN|||{}||{}",
                " ".repeat(36),
                "F".repeat(64)
            )
        );
    }

    fn chain(n: u32) -> Chain {
        let mut c = Chain::new();
        for i in 0..n {
            c.append(
                u128::from(i) + 100,
                t(i * 250),
                Event::new(Actor::System, "TEST")
                    .details(&serde_json::json!({"i": i, "text": "é📈"})),
            )
            .unwrap();
        }
        c
    }

    #[test]
    fn a_chain_verifies_and_links_each_row_to_the_one_before() {
        let c = chain(5);
        let v = c.verify();
        assert_eq!(v.first_bad, None);
        assert_eq!(v.rows_checked, 5);
        assert_eq!(v.last_hash, Some(c.rows()[4].row_hash));
        assert_eq!(c.rows()[0].prev_hash, GENESIS);
        for w in c.rows().windows(2) {
            assert_eq!(w[1].prev_hash, w[0].row_hash);
            assert_eq!(w[1].seq, w[0].seq + 1);
        }
        let (seq, digits) = c.anchor().unwrap();
        assert_eq!(seq, 5);
        assert_eq!(digits, hex(&c.rows()[4].row_hash)[..16]);
        assert_eq!(verify(&[]).first_bad, None);
        assert_eq!(Chain::new().anchor(), None);
    }

    #[test]
    fn a_changed_removed_inserted_or_reordered_row_is_found() {
        let c = chain(6);
        let rows = c.rows().to_vec();

        let mut changed = rows.clone();
        changed[2].event.details_json = Some("{\"i\":99}".into());
        assert_eq!(verify(&changed).first_bad, Some(3));

        let mut timed = rows.clone();
        timed[3].at += TimeDelta::milliseconds(1);
        assert_eq!(verify(&timed).first_bad, Some(4));

        let mut removed = rows.clone();
        removed.remove(1);
        assert_eq!(verify(&removed).first_bad, Some(3));

        // A row rehashed to fit its new fields still breaks the link to the next row.
        let mut rehashed = rows.clone();
        rehashed[1].event.action = "OTHER".into();
        rehashed[1].row_hash = rehashed[1].expected_hash();
        assert_eq!(verify(&rehashed).first_bad, Some(3));

        let mut inserted = rows.clone();
        let mut extra = rows[2].clone();
        extra.audit_id = 999;
        for r in inserted.iter_mut().skip(3) {
            r.seq += 1;
        }
        extra.seq = 4;
        inserted.insert(3, extra);
        assert_eq!(verify(&inserted).first_bad, Some(4));

        let mut swapped = rows.clone();
        swapped.swap(1, 2);
        let (a, b) = (swapped[1].seq, swapped[2].seq);
        swapped[1].seq = b;
        swapped[2].seq = a;
        assert_eq!(verify(&swapped).first_bad, Some(2));

        let mut first = rows;
        first[0].prev_hash = [1; 32];
        assert_eq!(verify(&first).first_bad, Some(1));
    }

    #[test]
    fn the_database_rules_refuse_a_row_before_anything_is_added() {
        let mut c = chain(1);
        for bad in [
            Event::new(Actor::System, ""),
            Event::new(Actor::System, "A|B"),
            Event::new(Actor::System, &"X".repeat(65)),
            Event::new(Actor::System, "OK").entity("A|B", 1),
            Event::new(Actor::System, "OK").entity(&"T".repeat(33), 1),
            Event {
                details_json: Some("{not json".into()),
                ..Event::new(Actor::System, "OK")
            },
            Event {
                entity_id: Some(3),
                ..Event::new(Actor::System, "OK")
            },
        ] {
            assert!(
                matches!(
                    c.append(500, t(9), bad.clone()),
                    Err(AuditError::Refused(_))
                ),
                "{bad:?}"
            );
        }
        assert_eq!(
            c.append(100, t(9), Event::new(Actor::System, "OK"))
                .unwrap_err(),
            AuditError::DuplicateId(100)
        );
        assert_eq!(c.len(), 1);
        assert!(Event::new(Actor::System, &"X".repeat(64)).check().is_ok());
    }

    #[test]
    fn names_read_back() {
        for a in [Actor::User, Actor::System, Actor::Ai, Actor::Telegram] {
            assert_eq!(Actor::from_db(a.db_name()), Some(a));
        }
        for e in [Env::Virtual, Env::Paper, Env::Live] {
            assert_eq!(Env::from_db(e.db_name()), Some(e));
        }
        assert_eq!(Actor::from_db("user"), None);
        assert_eq!(Env::from_db("Paper"), None);
    }
}
