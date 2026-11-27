//! The migration runner behind `tradingctl migrate` (Doc 3, 3.14).
//!
//! * It applies `V###__name.sql` files in version order, each in one transaction with `XACT_ABORT ON`, splitting the
//!   file into batches on lines that hold only `GO`, as sqlcmd does.
//! * It records each file's SHA-256 in `ops.SchemaVersion` in the same transaction, so a failed file leaves nothing.
//! * It refuses a file whose checksum changed after it was applied, an applied version whose file is gone, and a
//!   `GO` inside a block comment or a string, which would cut a statement in two.
//! * The service runs [`compare`] at start and refuses to start on any difference, a pending file included.

use crate::{Client, StoreError};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// One migration file.
#[derive(Debug, Clone)]
pub struct Migration {
    pub version: i32,
    pub name: String,
    pub file: PathBuf,
    pub text: String,
    pub checksum: [u8; 32],
}

/// One row of `ops.SchemaVersion`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub version: i32,
    pub name: String,
    pub checksum: Vec<u8>,
}

/// A difference between the files and the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The file was edited after it was applied.
    Changed { version: i32, file: PathBuf },
    /// The file was renamed after it was applied.
    Renamed {
        version: i32,
        applied: String,
        file: PathBuf,
    },
    /// The database has a version no file describes, for example after installing an older build.
    Missing { version: i32, name: String },
    /// A file that hasn't been applied yet.
    Pending { version: i32, name: String },
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Problem::Changed { version, file } => write!(
                f,
                "V{version:03} was changed after it was applied: {} no longer has the checksum recorded in \
                 ops.SchemaVersion. Put the file back as it was and write the change as a new migration",
                file.display()
            ),
            Problem::Renamed {
                version,
                applied,
                file,
            } => write!(
                f,
                "V{version:03} was applied as {applied:?}, but its file is now {}",
                file.display()
            ),
            Problem::Missing { version, name } => write!(
                f,
                "V{version:03} ({name}) is applied in the database, but there is no file for it: is this an \
                 older build?"
            ),
            Problem::Pending { version, name } => {
                write!(
                    f,
                    "V{version:03} ({name}) is not applied yet: run tradingctl migrate"
                )
            }
        }
    }
}

/// What lexing found open at the start of a `GO` line.
fn open_construct(state: &Lexer) -> Option<&'static str> {
    if state.block_depth > 0 {
        Some("a block comment")
    } else if state.in_string {
        Some("a string")
    } else if state.in_bracket {
        Some("a [bracketed] name")
    } else {
        None
    }
}

/// Enough of T-SQL's lexing to know whether a line starts inside a comment, a string or a bracketed name.
#[derive(Default)]
struct Lexer {
    block_depth: u32,
    in_string: bool,
    in_bracket: bool,
}

impl Lexer {
    fn feed(&mut self, line: &str) {
        let b = line.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let (c, next) = (b[i], b.get(i + 1).copied());
            if self.block_depth > 0 {
                // T-SQL block comments nest.
                match (c, next) {
                    (b'/', Some(b'*')) => {
                        self.block_depth += 1;
                        i += 2;
                    }
                    (b'*', Some(b'/')) => {
                        self.block_depth -= 1;
                        i += 2;
                    }
                    _ => i += 1,
                }
            } else if self.in_string {
                if c == b'\'' && next == Some(b'\'') {
                    i += 2;
                } else {
                    self.in_string = c != b'\'';
                    i += 1;
                }
            } else if self.in_bracket {
                if c == b']' && next == Some(b']') {
                    i += 2;
                } else {
                    self.in_bracket = c != b']';
                    i += 1;
                }
            } else {
                match (c, next) {
                    (b'-', Some(b'-')) => return, // the rest of the line is a comment
                    (b'/', Some(b'*')) => {
                        self.block_depth = 1;
                        i += 2;
                    }
                    (b'\'', _) => {
                        self.in_string = true;
                        i += 1;
                    }
                    (b'[', _) => {
                        self.in_bracket = true;
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
        }
    }
}

/// The batches of a migration, split on lines that hold only `GO` (any case, any spaces around it). Each batch keeps
/// its own text and line endings.
pub fn split_batches(sql: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut lex = Lexer::default();
    for (n, line) in sql.split_inclusive('\n').enumerate() {
        if line.trim().eq_ignore_ascii_case("go") {
            if let Some(what) = open_construct(&lex) {
                return Err(format!(
                    "line {}: GO inside {what}, where sqlcmd's split would cut a statement in two",
                    n + 1
                ));
            }
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            cur.clear();
        } else {
            lex.feed(line);
            cur.push_str(line);
        }
    }
    if let Some(what) = open_construct(&lex) {
        return Err(format!("the file ends inside {what}"));
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    Ok(out)
}

/// `V001__baseline.sql` gives `(1, "baseline")`. Any other name starting with V or v is an error, so a misnamed
/// migration such as `V002_holdings.sql` is never skipped quietly.
fn parse_name(file_name: &str) -> Result<Option<(i32, String)>, String> {
    if !file_name.starts_with(['V', 'v']) {
        return Ok(None);
    }
    let bad = || format!("{file_name:?} is not named V###__name.sql, so it can't be ordered");
    let rest = file_name.strip_prefix('V').ok_or_else(bad)?;
    let (num, tail) = rest.split_once("__").ok_or_else(bad)?;
    let name = tail.strip_suffix(".sql").ok_or_else(bad)?;
    if num.len() != 3 || !num.chars().all(|c| c.is_ascii_digit()) {
        return Err(bad());
    }
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(bad());
    }
    let version: i32 = num.parse().map_err(|_| bad())?;
    if version == 0 {
        return Err(format!("{file_name:?}: versions start at V001"));
    }
    Ok(Some((version, name.to_string())))
}

/// The migration files in `dir` (not its subfolders), in version order. Files that don't start with V, such as
/// `00__create_database.sql`, are not migrations and are left out. Versions must run 1, 2, 3 with no gaps.
pub fn scan(dir: &Path) -> Result<Vec<Migration>, StoreError> {
    let mut out = Vec::new();
    let entries = std::fs::read_dir(dir).map_err(|e| {
        StoreError::Migration(format!(
            "can't read the migrations folder {}: {e}",
            dir.display()
        ))
    })?;
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let Some((version, name)) = parse_name(&file_name).map_err(StoreError::Migration)? else {
            continue;
        };
        let file = entry.path();
        let bytes = std::fs::read(&file)?;
        let checksum: [u8; 32] = Sha256::digest(&bytes).into();
        let text = String::from_utf8(bytes)
            .map_err(|_| StoreError::Migration(format!("{} is not UTF-8 text", file.display())))?;
        split_batches(&text)
            .map_err(|e| StoreError::Migration(format!("{}: {e}", file.display())))?;
        out.push(Migration {
            version,
            name,
            file,
            text,
            checksum,
        });
    }
    out.sort_by_key(|m| m.version);
    for (i, m) in out.iter().enumerate() {
        let expected = i32::try_from(i + 1).unwrap_or(i32::MAX);
        if m.version != expected {
            return Err(StoreError::Migration(if m.version < expected {
                format!(
                    "two files have version V{:03}: {}",
                    m.version,
                    m.file.display()
                )
            } else {
                format!(
                    "V{expected:03} is missing: the files jump to {}",
                    m.file.display()
                )
            }));
        }
    }
    Ok(out)
}

/// Every difference between the files and what was applied, in version order.
pub fn compare(files: &[Migration], applied: &[Applied]) -> Vec<Problem> {
    let mut out = Vec::new();
    for a in applied {
        match files.iter().find(|m| m.version == a.version) {
            None => out.push(Problem::Missing {
                version: a.version,
                name: a.name.clone(),
            }),
            Some(m) if m.checksum.as_slice() != a.checksum.as_slice() => {
                out.push(Problem::Changed {
                    version: a.version,
                    file: m.file.clone(),
                })
            }
            Some(m) if m.name != a.name => out.push(Problem::Renamed {
                version: a.version,
                applied: a.name.clone(),
                file: m.file.clone(),
            }),
            Some(_) => {}
        }
    }
    for m in files {
        if !applied.iter().any(|a| a.version == m.version) {
            out.push(Problem::Pending {
                version: m.version,
                name: m.name.clone(),
            });
        }
    }
    out.sort_by_key(|p| match p {
        Problem::Changed { version, .. }
        | Problem::Renamed { version, .. }
        | Problem::Missing { version, .. }
        | Problem::Pending { version, .. } => *version,
    });
    out
}

/// What `ops.SchemaVersion` holds; empty on a database where V001 hasn't run yet.
pub async fn applied(c: &mut Client) -> Result<Vec<Applied>, StoreError> {
    let rows = c
        .simple_query(
            "IF OBJECT_ID(N'ops.SchemaVersion', N'U') IS NOT NULL \
             SELECT Version, Name, Checksum FROM ops.SchemaVersion ORDER BY Version;",
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| {
            Ok(Applied {
                version: r
                    .get::<i32, _>(0)
                    .ok_or(StoreError::Shape("SchemaVersion.Version"))?,
                name: r
                    .get::<&str, _>(1)
                    .ok_or(StoreError::Shape("SchemaVersion.Name"))?
                    .to_string(),
                checksum: r
                    .get::<&[u8], _>(2)
                    .ok_or(StoreError::Shape("SchemaVersion.Checksum"))?
                    .to_vec(),
            })
        })
        .collect()
}

/// Applies one file: its batches and its `ops.SchemaVersion` row commit together, or nothing does.
pub async fn apply_one(c: &mut Client, m: &Migration) -> Result<usize, StoreError> {
    let batches = split_batches(&m.text).map_err(StoreError::Migration)?;
    c.simple_query("SET XACT_ABORT ON; BEGIN TRANSACTION;")
        .await?
        .into_results()
        .await?;
    let result = async {
        // One runner at a time, and never the same version twice.
        c.simple_query(
            "DECLARE @rc INT; EXEC @rc = sp_getapplock @Resource = N'tradingctl.migrate', @LockMode = 'Exclusive', \
             @LockOwner = 'Transaction', @LockTimeout = 0; \
             IF @rc < 0 THROW 51200, 'Another tradingctl migrate is running.', 1;",
        )
        .await?
        .into_results()
        .await?;
        if applied(c).await?.iter().any(|a| a.version == m.version) {
            return Err(StoreError::Migration(format!("V{:03} was applied while this run was starting", m.version)));
        }
        for (i, b) in batches.iter().enumerate() {
            c.simple_query(b.as_str())
                .await
                .map_err(|e| StoreError::Migration(format!("V{:03}, batch {} of {}: {e}", m.version, i + 1, batches.len())))?
                .into_results()
                .await
                .map_err(|e| StoreError::Migration(format!("V{:03}, batch {} of {}: {e}", m.version, i + 1, batches.len())))?;
        }
        c.execute(
            "INSERT ops.SchemaVersion (Version, Name, Checksum) VALUES (@P1, @P2, @P3)",
            &[&m.version, &m.name.as_str(), &m.checksum.as_slice()],
        )
        .await?;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => {
            c.simple_query("COMMIT TRANSACTION;")
                .await?
                .into_results()
                .await?;
            Ok(batches.len())
        }
        Err(e) => {
            if let Ok(s) = c
                .simple_query("IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION;")
                .await
            {
                let _ = s.into_results().await;
            }
            Err(e)
        }
    }
}

/// What one run of `tradingctl migrate` did.
#[derive(Debug)]
pub struct Report {
    /// (version, name, batches) for each file applied by this run.
    pub applied: Vec<(i32, String, usize)>,
    /// How many files were already applied.
    pub already: usize,
}

/// `tradingctl migrate`: refuses on any changed, renamed or missing file, otherwise applies the pending files in
/// order and stops at the first that fails.
pub async fn run(c: &mut Client, dir: &Path) -> Result<Report, StoreError> {
    let files = scan(dir)?;
    if files.is_empty() {
        return Err(StoreError::Migration(format!(
            "no V###__name.sql files in {}",
            dir.display()
        )));
    }
    let before = applied(c).await?;
    let problems = compare(&files, &before);
    let blocking: Vec<String> = problems
        .iter()
        .filter(|p| !matches!(p, Problem::Pending { .. }))
        .map(|p| p.to_string())
        .collect();
    if !blocking.is_empty() {
        return Err(StoreError::Refused(blocking.join("\n")));
    }
    let mut report = Report {
        applied: Vec::new(),
        already: before.len(),
    };
    for m in files
        .iter()
        .filter(|m| !before.iter().any(|a| a.version == m.version))
    {
        let n = apply_one(c, m).await?;
        report.applied.push((m.version, m.name.clone(), n));
    }
    Ok(report)
}

/// For the service at start: the database must hold exactly `files` (from [`scan`] of the installed `db` folder),
/// applied and unchanged. No files at all is refused too: that is a broken install, not an empty schema.
pub async fn verify(c: &mut Client, files: &[Migration]) -> Result<(), StoreError> {
    if files.is_empty() {
        return Err(StoreError::Migration(
            "no V###__name.sql files to check the database against".into(),
        ));
    }
    let problems = compare(files, &applied(c).await?);
    if problems.is_empty() {
        Ok(())
    } else {
        Err(StoreError::Refused(
            problems
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join("\n"),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_on_go_lines_only() {
        let sql = "CREATE TABLE a (x INT);\r\nGO\r\n  go  \nSELECT 'GO';\nSELECT 1 AS GO\ngO\n-- GO\nSELECT 2;\n";
        let b = split_batches(sql).unwrap();
        assert_eq!(
            b,
            [
                "CREATE TABLE a (x INT);\r\n",
                "SELECT 'GO';\nSELECT 1 AS GO\n",
                "-- GO\nSELECT 2;\n"
            ]
        );
    }

    #[test]
    fn a_go_inside_a_block_comment_or_string_is_refused() {
        for (sql, what) in [
            (
                "/* notes\nGO\n*/\nSELECT 1;\n",
                "line 2: GO inside a block comment",
            ),
            (
                "/* outer /* inner */ still outer\nGO\n*/\n",
                "GO inside a block comment",
            ),
            (
                "SELECT 'it''s\nGO\nstill text';\n",
                "line 2: GO inside a string",
            ),
            ("SELECT N'multi\nGO\n';\n", "GO inside a string"),
            (
                "SELECT 1 AS [odd\nGO\nname];\n",
                "GO inside a [bracketed] name",
            ),
            ("SELECT 1; /* never closed\n", "ends inside a block comment"),
        ] {
            let e = split_batches(sql).unwrap_err();
            assert!(e.contains(what), "{sql:?}: {e}");
        }
    }

    #[test]
    fn comment_and_string_markers_inside_each_other_dont_count() {
        let sql = "SELECT '/* not a comment' AS a; -- it's fine\nGO\nSELECT 1; /* it's 'fine' -- too */\nGO\nSELECT ']';\nGO\n";
        assert_eq!(split_batches(sql).unwrap().len(), 3);
    }

    #[test]
    fn v001_splits_into_its_68_batches() {
        let text = include_str!("../../../db/V001__baseline.sql");
        assert_eq!(split_batches(text).unwrap().len(), 68);
    }

    #[test]
    fn names() {
        assert_eq!(
            parse_name("V001__baseline.sql").unwrap(),
            Some((1, "baseline".into()))
        );
        assert_eq!(
            parse_name("V012__manual_holding.sql").unwrap(),
            Some((12, "manual_holding".into()))
        );
        for skip in [
            "00__create_database.sql",
            "README.md",
            "T001__constraints.sql",
        ] {
            assert_eq!(parse_name(skip).unwrap(), None, "{skip}");
        }
        for bad in [
            "V002_holdings.sql",
            "V2__x.sql",
            "V0002__x.sql",
            "v002__x.sql",
            "V002__.sql",
            "V002__x.SQL",
            "V002__x y.sql",
            "V000__x.sql",
            "V002__x.sql.bak",
            "Vnew__x.sql",
        ] {
            assert!(parse_name(bad).is_err(), "{bad}");
        }
    }

    fn folder(files: &[(&str, &str)]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for (n, t) in files {
            std::fs::write(d.path().join(n), t).unwrap();
        }
        std::fs::create_dir(d.path().join("tests")).unwrap();
        std::fs::write(
            d.path().join("tests").join("V009__not_a_migration.sql"),
            "x",
        )
        .unwrap();
        d
    }

    #[test]
    fn scan_orders_checks_and_hashes_the_files() {
        let d = folder(&[
            ("V002__two.sql", "SELECT 2;\n"),
            ("V001__one.sql", "SELECT 1;\n"),
            ("00__create_database.sql", "x"),
        ]);
        let m = scan(d.path()).unwrap();
        assert_eq!(
            m.iter()
                .map(|m| (m.version, m.name.as_str()))
                .collect::<Vec<_>>(),
            [(1, "one"), (2, "two")]
        );
        assert_eq!(
            m[0].checksum.as_slice(),
            Sha256::digest(b"SELECT 1;\n").as_slice()
        );
    }

    #[test]
    fn scan_refuses_gaps_duplicates_bad_names_and_bad_files() {
        for (files, why) in [
            (
                vec![("V001__one.sql", "x"), ("V003__three.sql", "x")],
                "V002 is missing",
            ),
            (vec![("V002__two.sql", "x")], "V001 is missing"),
            (
                vec![("V001__one.sql", "x"), ("V001__uno.sql", "x")],
                "two files have version V001",
            ),
            (
                vec![("V001__one.sql", "x"), ("V002_two.sql", "x")],
                "not named V###__name.sql",
            ),
            (
                vec![("V001__one.sql", "/*\nGO\n*/")],
                "GO inside a block comment",
            ),
        ] {
            let e = scan(folder(&files).path()).unwrap_err().to_string();
            assert!(e.contains(why), "{files:?}: {e}");
        }
        let d = folder(&[]);
        std::fs::write(d.path().join("V001__one.sql"), [0xFFu8, 0xFE, 0x00]).unwrap();
        assert!(
            scan(d.path())
                .unwrap_err()
                .to_string()
                .contains("not UTF-8")
        );
    }

    fn mig(version: i32, name: &str, text: &str) -> Migration {
        Migration {
            version,
            name: name.into(),
            file: PathBuf::from(format!("V{version:03}__{name}.sql")),
            text: text.into(),
            checksum: Sha256::digest(text.as_bytes()).into(),
        }
    }

    fn app(m: &Migration) -> Applied {
        Applied {
            version: m.version,
            name: m.name.clone(),
            checksum: m.checksum.to_vec(),
        }
    }

    #[test]
    fn compare_finds_every_kind_of_difference() {
        let (v1, v2, v3) = (mig(1, "one", "a"), mig(2, "two", "b"), mig(3, "three", "c"));
        assert_eq!(
            compare(&[v1.clone(), v2.clone()], &[app(&v1), app(&v2)]),
            []
        );
        assert_eq!(
            compare(&[v1.clone(), v2.clone(), v3.clone()], &[app(&v1)]),
            [
                Problem::Pending {
                    version: 2,
                    name: "two".into()
                },
                Problem::Pending {
                    version: 3,
                    name: "three".into()
                }
            ]
        );
        let edited = mig(1, "one", "a\n-- tidied");
        assert_eq!(
            compare(std::slice::from_ref(&edited), &[app(&v1)]),
            [Problem::Changed {
                version: 1,
                file: edited.file.clone()
            }]
        );
        let renamed = mig(1, "uno", "a");
        assert_eq!(
            compare(std::slice::from_ref(&renamed), &[app(&v1)]),
            [Problem::Renamed {
                version: 1,
                applied: "one".into(),
                file: renamed.file.clone()
            }]
        );
        assert_eq!(
            compare(std::slice::from_ref(&v1), &[app(&v1), app(&v2)]),
            [Problem::Missing {
                version: 2,
                name: "two".into()
            }]
        );
    }

    #[test]
    fn crlf_line_endings_change_the_checksum() {
        // Why .gitattributes turns off Git's line-ending conversion (Stage 5, S5.7).
        let lf = mig(1, "one", "SELECT 1;\nGO\n");
        let crlf = mig(1, "one", "SELECT 1;\r\nGO\r\n");
        assert!(matches!(
            compare(&[crlf], &[app(&lf)])[..],
            [Problem::Changed { .. }]
        ));
    }
}
