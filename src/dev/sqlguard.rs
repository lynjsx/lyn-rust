//! Keeps Studio's SQL runner reading only, unless "Allow write queries" is on: one statement that starts as a read, without
//! a word or function that writes, locks or opens files. It then also runs with SQLite's `query_only`.
//!
//! Where a comment or a quote ends can be read in more than one way, and a write hides where this file and the database
//! disagree: such spellings are refused rather than guessed.

const WORDS: &str = "INSERT UPDATE DELETE MERGE UPSERT CREATE DROP ALTER TRUNCATE RENAME ATTACH DETACH VACUUM REINDEX \
    ANALYZE ANALYSE GRANT REVOKE INTO COPY CALL EXEC EXECUTE DO LOCK UNLOCK SET RESET LOAD HANDLER PREPARE DEALLOCATE \
    LISTEN NOTIFY CHECKPOINT CLUSTER BEGIN COMMIT ROLLBACK SAVEPOINT RELEASE OUTFILE DUMPFILE UESCAPE SHUTDOWN KILL \
    DBCC BACKUP RESTORE DENY RECONFIGURE WAITFOR WRITETEXT UPDATETEXT BULK";

/// Functions that read or write files, change something, wait, or run SQL given as text. `*` stands for anything
const FUNCTIONS: &str = "LOAD_EXTENSION LOAD_FILE READFILE WRITEFILE EDIT FTS3_TOKENIZER LO_* LOWRITE LOREAD NEXTVAL SETVAL LASTVAL \
    SET_CONFIG SLEEP BENCHMARK XP_* SP_* OPENROWSET OPENQUERY OPENDATASOURCE DBLINK* QUERY_TO_XML* CURSOR_TO_XML* TABLE_TO_XML* \
    SCHEMA_TO_XML* DATABASE_TO_XML* GET_LOCK RELEASE_LOCK RELEASE_ALL_LOCKS MASTER_*_WAIT SOURCE_POS_WAIT SYS_EXEC SYS_EVAL \
    PG_READ_* PG_LS_* PG_FILE_* PG_SLEEP* PG_ADVISORY_* PG_TRY_ADVISORY_* PG_LOGICAL_* PG_REPLICATION_* PG_CREATE_* PG_DROP_* PG_COPY_* \
    PG_BACKUP_* PG_START_BACKUP* PG_STOP_BACKUP* PG_STAT_RESET* PG_STAT_FILE* PG_WAL_REPLAY_* PG_LOG_* PG_TERMINATE_* PG_CANCEL_* \
    PG_RELOAD_CONF* PG_ROTATE_LOGFILE* PG_SWITCH_WAL* PG_PROMOTE* PG_NOTIFY* PG_EXPORT_SNAPSHOT*";

const PRAGMAS: &str = "database_list collation_list compile_options function_list module_list pragma_list table_list user_version \
    schema_version application_id page_count page_size freelist_count encoding journal_mode foreign_keys data_version auto_vacuum \
    cache_size synchronous busy_timeout query_only";

/// These take the name of a table or an index in parentheses; for the others, parentheses set the value
const PRAGMAS_OF_A_TABLE: &str = "table_info table_xinfo index_list index_info index_xinfo foreign_key_list foreign_key_check integrity_check quick_check";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    /// Quoted as a name: "a", `a` or [a]
    Name,
    Text,
    Mark,
}

type Token<'a> = (Kind, &'a str);

/// Why `sql` can't run as a read on SQLite, or `None` when it can.
pub fn problem(sql: &str) -> Option<String> {
    let mut tokens = match tokens(sql) {
        Ok(t) => t,
        Err(why) => return Some(why.into()),
    };
    while tokens.last().is_some_and(|t| t.1 == ";") {
        tokens.pop();
    }
    if tokens.iter().any(|t| t.1 == ";") {
        return Some("only one statement at a time".into());
    }
    let first = tokens.first().filter(|t| t.0 == Kind::Word).map(|t| t.1.to_ascii_uppercase()).unwrap_or_default();
    if first == "PRAGMA" {
        return pragma_problem(&tokens[1..]);
    }
    if !["SELECT", "WITH", "VALUES", "EXPLAIN", "SHOW", "DESCRIBE", "DESC"].contains(&first.as_str()) {
        return Some("a read starts with SELECT, WITH, VALUES, EXPLAIN, SHOW, DESCRIBE or PRAGMA".into());
    }
    let denied: Vec<&str> = WORDS.split_whitespace().collect();
    for (i, (kind, text)) in tokens.iter().enumerate() {
        let upper = match kind {
            Kind::Name => text.get(1..text.len() - 1).unwrap_or("").trim().to_ascii_uppercase(),
            _ => text.to_ascii_uppercase(),
        };
        if *kind == Kind::Word && i > 0 && (first != "SHOW" || upper == "INTO") {
            // Servers read 1.0INTO as 1.0 INTO
            let digit = upper.starts_with(|c: char| c.is_ascii_digit());
            for (at, _) in upper.char_indices().take_while(|(at, _)| *at == 0 || digit) {
                if denied.contains(&&upper[at..]) {
                    return Some(format!("{} is not for reading", &upper[at..]));
                }
            }
        }
        if matches!(kind, Kind::Word | Kind::Name) && tokens.get(i + 1).is_some_and(|t| t.1 == "(") && FUNCTIONS.split_whitespace().any(|f| like(f, &upper)) {
            return Some(format!("{}() does more than read the database", upper));
        }
    }
    None
}

/// Whether `name` is `pattern`, in which one `*` stands for anything.
fn like(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == name,
        Some((a, b)) => name.len() >= a.len() + b.len() && name.starts_with(a) && name.ends_with(b),
    }
}

fn pragma_problem(tokens: &[Token]) -> Option<String> {
    let tokens = if tokens.get(1).is_some_and(|t| t.1 == ".") { &tokens[2..] } else { tokens }; // main.
    let name = tokens.first().map(|t| t.1.to_ascii_lowercase()).unwrap_or_default();
    let has = |list: &str| list.split_whitespace().any(|p| p == name);
    if tokens.first().is_none_or(|t| t.0 != Kind::Word) || !(has(PRAGMAS) || has(PRAGMAS_OF_A_TABLE)) {
        return Some(format!("PRAGMA {} is not one of those that only read", name));
    }
    match &tokens[1..] {
        [] => None,
        [open, of, close] if open.1 == "(" && of.0 != Kind::Mark && close.1 == ")" && has(PRAGMAS_OF_A_TABLE) => None,
        _ => Some(format!("PRAGMA {} would set a value", name)),
    }
}

/// The words, quoted names, texts and other marks of `sql` without its comments; or why that can't be told for sure.
fn tokens(sql: &str) -> Result<Vec<Token<'_>>, &'static str> {
    if sql.contains('\0') {
        return Err("it contains a NUL byte");
    }
    let b = sql.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80;
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0c | 0x0b) {
            i += 1;
        } else if sql[i..].starts_with("--") {
            let line = sql[i..].split('\n').next().unwrap_or("");
            if line.trim_end_matches('\r').contains('\r') {
                return Err("a comment contains a carriage return");
            }
            i += line.len();
        } else if sql[i..].starts_with("/*") {
            let end = sql[i + 2..].find("*/");
            let bad = end.is_none_or(|e| {
                let text = &sql[i + 2..i + 2 + e + 1];
                text.contains("/*") || text.starts_with(['!', '+']) || text.starts_with("M!")
            });
            if bad {
                return Err("a comment is nested, not closed, or one that the server runs (/*! */)");
            }
            i += 2 + end.unwrap_or(0) + 2;
        } else if matches!(c, b'\'' | b'"' | b'`' | b'[') {
            let close = if c == b'[' { b']' } else { c };
            let mut end = i + 1;
            loop {
                match b[end..].iter().position(|x| *x == close) {
                    None => return Err("a quote is not closed"),
                    // (a quote in quotes is written twice)
                    Some(n) if close != b']' && b.get(end + n + 1) == Some(&close) => end += n + 2,
                    Some(n) => {
                        end += n;
                        break;
                    }
                }
            }
            out.push((if c == b'\'' { Kind::Text } else { Kind::Name }, &sql[i..=end]));
            i = end + 1;
        } else if word(c) {
            let len = b[i..].iter().take_while(|c| word(**c) || **c == b'$').count();
            let text = &sql[i..i + len];
            if text.chars().any(|c| !c.is_ascii() && (c.is_whitespace() || c == '\u{180e}' || c == '\u{feff}')) {
                return Err("it has a space outside quotes that is not an ordinary one");
            }
            out.push((Kind::Word, text));
            i += len;
        } else {
            out.push((Kind::Mark, &sql[i..i + 1]));
            i += 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_are_let_through() {
        for sql in [
            "SELECT * FROM users",
            "select name from users where note = 'please; DROP TABLE users' ;",
            "WITH a AS (SELECT 1) SELECT * FROM a -- the end",
            "VALUES (1), (2)",
            "EXPLAIN QUERY PLAN SELECT 1",
            "SELECT \"update\", [delete], `insert` FROM t",
            "SELECT /* a note */ 1;;",
            "SELECT replace(name, 'a', 'b') FROM t",
            "PRAGMA table_info(users)",
            "PRAGMA main.user_version",
            "SELECT 'it''s'",
        ] {
            assert_eq!(problem(sql), None, "{sql}");
        }
    }

    #[test]
    fn writes_are_not() {
        for (sql, why) in [
            ("DELETE FROM users", "a read starts with"),
            ("", "a read starts with"),
            ("SELECT 1; DELETE FROM users", "only one statement"),
            ("WITH a AS (SELECT 1) DELETE FROM users", "DELETE is not for reading"),
            ("EXPLAIN INSERT INTO a VALUES (1)", "INSERT is not for reading"),
            ("SELECT 1.0INTO x", "INTO is not for reading"),
            ("SELECT load_extension('x')", "LOAD_EXTENSION() does more"),
            ("SELECT \"writefile\" ('a', 'b')", "WRITEFILE() does more"),
            ("SELECT pg_read_file('a')", "PG_READ_FILE() does more"),
            ("PRAGMA user_version = 3", "would set a value"),
            ("PRAGMA user_version(3)", "would set a value"),
            ("PRAGMA writable_schema", "is not one of those that only read"),
            ("PRAGMA wal_checkpoint", "is not one of those that only read"),
            ("ATTACH 'x' AS y", "a read starts with"),
            ("SELECT 1 /*! DROP TABLE a */", "a comment is nested"),
            ("SELECT 1 /* a /* b */", "a comment is nested"),
            ("SELECT 1 /* open", "a comment is nested"),
            ("SELECT 'open", "a quote is not closed"),
            ("SELECT 1 -- a\rDELETE", "carriage return"),
            ("SELECT\u{a0}1", "not an ordinary one"),
            ("SELECT 1\0", "NUL"),
        ] {
            assert!(problem(sql).is_some_and(|p| p.contains(why)), "{sql}: {:?}", problem(sql));
        }
    }
}
