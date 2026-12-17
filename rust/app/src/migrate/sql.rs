//! The SQL of a db/rust_migrate file: its statements (for a `-- seera:concurrently` file, which
//! runs them one at a time), and the lint, the strong_migrations checks this project runs
//! (config/initializers/strong_migrations.rb: every check, Postgres 17) read off plain SQL.
//!
//! A statement the lint flags runs only with a `-- safety_assured: <why>` comment before it (or
//! inside it), strong_migrations' `safety_assured { }`. What the lint reads: words outside
//! strings, quoted names and comments, statement by statement; changes to a table the same file
//! creates are never flagged, as strong_migrations does not flag them.

use std::collections::HashSet;

/// The line that makes a file run outside a transaction, statement by statement: what
/// `disable_ddl_transaction!` does, and what `CREATE INDEX CONCURRENTLY` needs.
pub const CONCURRENTLY: &str = "-- seera:concurrently";

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    /// A keyword or unquoted name, in capitals.
    Word(String),
    /// A `"quoted"` name, as written.
    Quoted(String),
    /// A string or dollar-quoted body.
    Text,
    Punct(char),
}

#[derive(Clone, Debug)]
pub struct Statement {
    /// 1-based line of its first word.
    pub line: usize,
    /// From its first word to its `;`.
    pub text: String,
    tokens: Vec<Token>,
    safety_assured: bool,
}

/// Whether the file carries the [`CONCURRENTLY`] line.
pub fn concurrent(sql: &str) -> bool {
    sql.lines().any(|line| line.trim() == CONCURRENTLY)
}

/// The statements, split at `;` outside strings, quoted names, dollar quotes and comments.
pub fn statements(sql: &str) -> Result<Vec<Statement>, String> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let mut tokens = Vec::new();
    let mut start: Option<(usize, usize)> = None;
    let mut assured = false;
    let mut line = 1;
    let mut i = 0;
    let finish = |tokens: &mut Vec<Token>,
                  start: &mut Option<(usize, usize)>,
                  assured: &mut bool,
                  end: usize,
                  out: &mut Vec<Statement>| {
        if let Some((at, line)) = start.take() {
            out.push(Statement {
                line,
                text: sql[at..end].to_string(),
                tokens: std::mem::take(tokens),
                safety_assured: *assured,
            });
            *assured = false;
        }
    };
    while i < bytes.len() {
        let c = bytes[i];
        let begin = |start: &mut Option<(usize, usize)>| {
            if start.is_none() {
                *start = Some((i, line));
            }
        };
        match c {
            b'\n' => {
                line += 1;
                i += 1;
            }
            b' ' | b'\t' | b'\r' | b'\x0c' => i += 1,
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                let end = sql[i..].find('\n').map_or(sql.len(), |n| i + n);
                let comment = sql[i + 2..end].trim();
                if comment.starts_with("safety_assured") {
                    assured = true;
                }
                i = end;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let mut depth = 0;
                loop {
                    if i >= bytes.len() {
                        return Err(format!("line {line}: a /* comment that does not end"));
                    }
                    if bytes[i..].starts_with(b"/*") {
                        depth += 1;
                        i += 2;
                    } else if bytes[i..].starts_with(b"*/") {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        if bytes[i] == b'\n' {
                            line += 1;
                        }
                        i += 1;
                    }
                }
            }
            b';' => {
                finish(&mut tokens, &mut start, &mut assured, i + 1, &mut out);
                i += 1;
            }
            b'\'' => {
                begin(&mut start);
                // E'...' strings take backslash escapes.
                let escapes = matches!(tokens.last(), Some(Token::Word(w)) if w == "E")
                    && i > 0
                    && bytes[i - 1].eq_ignore_ascii_case(&b'e');
                if escapes {
                    tokens.pop();
                }
                i += 1;
                loop {
                    match bytes.get(i) {
                        None => return Err(format!("line {line}: a string that does not end")),
                        Some(b'\\') if escapes => i += 2,
                        Some(b'\'') if bytes.get(i + 1) == Some(&b'\'') => i += 2,
                        Some(b'\'') => break,
                        Some(b) => {
                            if *b == b'\n' {
                                line += 1;
                            }
                            i += 1;
                        }
                    }
                }
                i += 1;
                tokens.push(Token::Text);
            }
            b'"' => {
                begin(&mut start);
                let mut name = String::new();
                i += 1;
                loop {
                    match bytes.get(i) {
                        None => {
                            return Err(format!("line {line}: a quoted name that does not end"));
                        }
                        Some(b'"') if bytes.get(i + 1) == Some(&b'"') => {
                            name.push('"');
                            i += 2;
                        }
                        Some(b'"') => break,
                        Some(_) => {
                            let ch = sql[i..].chars().next().unwrap_or('\0');
                            name.push(ch);
                            i += ch.len_utf8();
                        }
                    }
                }
                i += 1;
                tokens.push(Token::Quoted(name));
            }
            b'$' if dollar_tag(&sql[i..]).is_some() => {
                begin(&mut start);
                let tag = dollar_tag(&sql[i..]).unwrap_or_default();
                let body = i + tag.len();
                let Some(end) = sql[body..].find(tag) else {
                    return Err(format!("line {line}: a {tag} quote that does not end"));
                };
                line += sql[body..body + end].matches('\n').count();
                i = body + end + tag.len();
                tokens.push(Token::Text);
            }
            c if c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80 => {
                begin(&mut start);
                let end = sql[i..]
                    .find(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '$'))
                    .map_or(sql.len(), |n| i + n);
                tokens.push(Token::Word(sql[i..end].to_uppercase()));
                i = end;
            }
            _ => {
                begin(&mut start);
                let ch = sql[i..].chars().next().unwrap_or('\0');
                tokens.push(Token::Punct(ch));
                i += ch.len_utf8();
            }
        }
    }
    finish(&mut tokens, &mut start, &mut assured, sql.len(), &mut out);
    Ok(out)
}

/// `$tag$` (or `$$`) at the start of `text`.
fn dollar_tag(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('$')?;
    let end = rest.find('$')?;
    let tag = &rest[..end];
    let valid = tag.is_empty()
        || (tag.chars().all(|c| c.is_alphanumeric() || c == '_')
            && !tag.starts_with(|c: char| c.is_ascii_digit()));
    valid.then(|| &text[..end + 2])
}

/// One check that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub line: usize,
    /// strong_migrations' name for the check.
    pub check: &'static str,
    pub message: String,
}

/// The checks strong_migrations would make, for a file run in a transaction or (with
/// `concurrent`) outside one.
pub fn lint(sql: &str) -> Result<Vec<Finding>, String> {
    let concurrent = concurrent(sql);
    let statements = statements(sql)?;
    let mut findings = Vec::new();
    let mut created: HashSet<String> = HashSet::new();
    let mut not_valid: HashSet<String> = HashSet::new();
    for statement in &statements {
        let t = &statement.tokens;
        let mut flag = |check: &'static str, message: &str| {
            if !statement.safety_assured {
                findings.push(Finding {
                    line: statement.line,
                    check,
                    message: message.to_string(),
                });
            }
        };
        let first = word_at(t, 0);
        if matches!(
            first,
            Some("BEGIN" | "COMMIT" | "ROLLBACK" | "START" | "END" | "ABORT" | "SAVEPOINT")
        ) {
            // Not skippable: the runner owns the transaction.
            findings.push(Finding {
                line: statement.line,
                check: "transaction",
                message: "the runner wraps each file in a transaction (or, with \
                          `-- seera:concurrently`, none): leave BEGIN and COMMIT out"
                    .into(),
            });
            continue;
        }
        if !concurrent && t.iter().any(|tok| is_word(tok, "CONCURRENTLY")) {
            findings.push(Finding {
                line: statement.line,
                check: "concurrently",
                message: format!(
                    "CONCURRENTLY cannot run in a transaction: put `{CONCURRENTLY}` in the file \
                     (its statements then run one at a time, outside a transaction)"
                ),
            });
            continue;
        }
        match (first, word_at(t, 1)) {
            (Some("CREATE"), _) => {
                let mut i = 1;
                let unique = word_at(t, i) == Some("UNIQUE");
                if unique {
                    i += 1;
                }
                if word_at(t, i) == Some("INDEX") {
                    i += 1;
                    let concurrently = word_at(t, i) == Some("CONCURRENTLY");
                    if concurrently {
                        i += 1;
                    }
                    if words(t, i, &["IF", "NOT", "EXISTS"]) {
                        i += 3;
                    }
                    if word_at(t, i) != Some("ON") {
                        i = skip_name(t, i).1;
                    }
                    if word_at(t, i) == Some("ON") {
                        i += 1;
                    }
                    if word_at(t, i) == Some("ONLY") {
                        i += 1;
                    }
                    let (table, after) = skip_name(t, i);
                    let new_table = table.as_ref().is_some_and(|name| created.contains(name));
                    if !concurrently && !new_table {
                        flag(
                            "add_index",
                            "adding an index non-concurrently blocks writes: \
                             CREATE INDEX CONCURRENTLY, in a `-- seera:concurrently` file",
                        );
                    }
                    if !unique && index_columns(t, after) > 3 {
                        flag(
                            "add_index_columns",
                            "a non-unique index with more than three columns rarely helps: \
                             index fewer columns",
                        );
                    }
                } else {
                    // CREATE [UNLOGGED|TEMP...] TABLE [IF NOT EXISTS] name
                    if let Some(at) = t.iter().take(4).position(|tok| is_word(tok, "TABLE")) {
                        let mut i = at + 1;
                        if words(t, i, &["IF", "NOT", "EXISTS"]) {
                            i += 3;
                        }
                        if let (Some(name), _) = skip_name(t, i) {
                            created.insert(name);
                        }
                    }
                }
            }
            (Some("DROP"), Some("INDEX")) if word_at(t, 2) != Some("CONCURRENTLY") => flag(
                "remove_index",
                "removing an index non-concurrently blocks writes: DROP INDEX CONCURRENTLY, \
                 in a `-- seera:concurrently` file",
            ),
            (Some("ALTER"), Some("TABLE")) => {
                let mut i = 2;
                if words(t, i, &["IF", "EXISTS"]) {
                    i += 2;
                }
                if word_at(t, i) == Some("ONLY") {
                    i += 1;
                }
                let (table, after) = skip_name(t, i);
                if table.as_ref().is_some_and(|name| created.contains(name)) {
                    continue;
                }
                for action in split_top_level(&t[after..]) {
                    if let Some((check, message)) = alter_action(action, &mut not_valid) {
                        flag(check, &message);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(findings)
}

/// One `ALTER TABLE` action on a table that exists already.
fn alter_action(a: &[Token], not_valid: &mut HashSet<String>) -> Option<(&'static str, String)> {
    let has = |w: &str| a.iter().any(|tok| is_word(tok, w));
    match word_at(a, 0)? {
        "RENAME" => match word_at(a, 1) {
            Some("CONSTRAINT") => None,
            Some("TO") => Some((
                "rename_table",
                "renaming a table breaks the code still reading the old name: create the new \
                 table, write to both, backfill, move reads, then drop the old one"
                    .into(),
            )),
            _ => Some((
                "rename_column",
                "renaming a column breaks the code still reading the old name: add the new \
                 column, write to both, backfill, move reads, then drop the old one"
                    .into(),
            )),
        },
        "DROP" if word_at(a, 1) != Some("CONSTRAINT") => Some((
            "remove_column",
            "the running code may still read this column: deploy code that no longer uses it \
             (Rails: `self.ignored_columns`) first, then drop it"
                .into(),
        )),
        "ALTER" => {
            if has("TYPE") {
                Some((
                    "change_column",
                    "changing a column's type rewrites the table under an exclusive lock: add \
                     a new column, backfill, then switch (varchar to text and longer varchar \
                     limits are safe: say so with safety_assured)"
                        .into(),
                ))
            } else if has("SET") && has("NOT") && has("NULL") {
                Some((
                    "change_column_null",
                    "SET NOT NULL scans the table under an exclusive lock: add \
                     CHECK (column IS NOT NULL) NOT VALID, VALIDATE it in a later file, then \
                     SET NOT NULL (Postgres uses the valid check and skips the scan)"
                        .into(),
                ))
            } else {
                None
            }
        }
        "ADD" => {
            let mut i = 1;
            let mut name = None;
            if word_at(a, 1) == Some("CONSTRAINT") {
                name = skip_name(a, 2).0;
                i = skip_name(a, 2).1;
            }
            match word_at(a, i) {
                Some("FOREIGN" | "CHECK" | "UNIQUE" | "PRIMARY" | "EXCLUDE") => {
                    constraint(&a[i..], name, not_valid)
                }
                _ => column(&a[i..]),
            }
        }
        "VALIDATE" if word_at(a, 1) == Some("CONSTRAINT") => {
            let name = skip_name(a, 2).0?;
            not_valid.contains(&name).then(|| {
                (
                    "validate_constraint",
                    "validate in a later file than the one that adds the constraint: \
                     in one transaction the validation keeps the add's lock"
                        .into(),
                )
            })
        }
        _ => None,
    }
}

fn constraint(
    c: &[Token],
    name: Option<String>,
    not_valid: &mut HashSet<String>,
) -> Option<(&'static str, String)> {
    let is_not_valid = c
        .windows(2)
        .any(|w| is_word(&w[0], "NOT") && is_word(&w[1], "VALID"));
    match word_at(c, 0)? {
        "FOREIGN" | "CHECK" if is_not_valid => {
            if let Some(name) = name {
                not_valid.insert(name);
            }
            None
        }
        "FOREIGN" => Some((
            "add_foreign_key",
            "adding a foreign key blocks writes on both tables: add it NOT VALID, then \
             VALIDATE CONSTRAINT in a later file"
                .into(),
        )),
        "CHECK" => Some((
            "add_check_constraint",
            "adding a check constraint blocks reads and writes while every row is checked: \
             add it NOT VALID, then VALIDATE CONSTRAINT in a later file"
                .into(),
        )),
        "UNIQUE" | "PRIMARY"
            if c.windows(2)
                .any(|w| is_word(&w[0], "USING") && is_word(&w[1], "INDEX")) =>
        {
            None
        }
        "UNIQUE" | "PRIMARY" => Some((
            "add_unique_constraint",
            "adding a unique constraint builds its index under a lock: CREATE UNIQUE INDEX \
             CONCURRENTLY first, then ADD CONSTRAINT ... UNIQUE USING INDEX"
                .into(),
        )),
        _ => Some((
            "add_exclusion_constraint",
            "adding an exclusion constraint blocks reads and writes while every row is checked"
                .into(),
        )),
    }
}

/// `ADD [COLUMN] [IF NOT EXISTS] name type ...`.
fn column(c: &[Token]) -> Option<(&'static str, String)> {
    let mut i = 0;
    if word_at(c, i) == Some("COLUMN") {
        i += 1;
    }
    if words(c, i, &["IF", "NOT", "EXISTS"]) {
        i += 3;
    }
    i = skip_name(c, i).1;
    let kind = word_at(c, i);
    let rest = &c[i..];
    let has = |w: &str| rest.iter().any(|tok| is_word(tok, w));
    if kind == Some("JSON") {
        return Some((
            "add_column_json",
            "json has no equality operator, which breaks SELECT DISTINCT: use jsonb".into(),
        ));
    }
    if matches!(
        kind,
        Some("SERIAL" | "BIGSERIAL" | "SMALLSERIAL" | "SERIAL2" | "SERIAL4" | "SERIAL8")
    ) || (has("GENERATED") && has("IDENTITY"))
    {
        return Some((
            "add_column_auto_incrementing",
            "an auto-incrementing column rewrites the table under an exclusive lock".into(),
        ));
    }
    if has("GENERATED") && has("STORED") {
        return Some((
            "add_column_generated_stored",
            "a stored generated column rewrites the table under an exclusive lock".into(),
        ));
    }
    if let Some(at) = rest.iter().position(|tok| is_word(tok, "DEFAULT")) {
        const VOLATILE: [&str; 8] = [
            "RANDOM",
            "GEN_RANDOM_UUID",
            "UUID_GENERATE_V1",
            "UUID_GENERATE_V4",
            "UUIDV7",
            "CLOCK_TIMESTAMP",
            "TIMEOFDAY",
            "NEXTVAL",
        ];
        if rest[at..]
            .iter()
            .any(|tok| VOLATILE.iter().any(|w| is_word(tok, w)))
        {
            return Some((
                "add_column_default",
                "a volatile default rewrites the table under an exclusive lock: add the column \
                 without it, set the default, then backfill in batches"
                    .into(),
            ));
        }
    }
    if has("REFERENCES") {
        return Some((
            "add_foreign_key",
            "a column with REFERENCES validates the foreign key under a lock: add the column, \
             then the constraint NOT VALID, then VALIDATE CONSTRAINT in a later file"
                .into(),
        ));
    }
    if has("UNIQUE") || (has("PRIMARY") && has("KEY")) {
        return Some((
            "add_unique_constraint",
            "a UNIQUE or PRIMARY KEY column builds its index under a lock".into(),
        ));
    }
    if has("CHECK") {
        return Some((
            "add_check_constraint",
            "a column CHECK checks every row under a lock: add the column, then the check NOT \
             VALID, then VALIDATE CONSTRAINT in a later file"
                .into(),
        ));
    }
    None
}

fn is_word(token: &Token, word: &str) -> bool {
    matches!(token, Token::Word(w) if w == word)
}

fn word_at(t: &[Token], i: usize) -> Option<&str> {
    match t.get(i) {
        Some(Token::Word(w)) => Some(w),
        _ => None,
    }
}

fn words(t: &[Token], i: usize, expected: &[&str]) -> bool {
    expected
        .iter()
        .enumerate()
        .all(|(n, w)| word_at(t, i + n) == Some(w))
}

/// A possibly qualified name at `i` (`a`, `"A"`, `public.a`): its last part, as Postgres folds it
/// (unquoted in lower case), and the index after it.
fn skip_name(t: &[Token], mut i: usize) -> (Option<String>, usize) {
    let mut last = None;
    loop {
        match t.get(i) {
            Some(Token::Word(w)) => last = Some(w.to_lowercase()),
            Some(Token::Quoted(q)) => last = Some(q.clone()),
            _ => return (last, i),
        }
        i += 1;
        if t.get(i) == Some(&Token::Punct('.')) {
            i += 1;
        } else {
            return (last, i);
        }
    }
}

/// The columns in the first parenthesis from `i`: its top-level commas, plus one.
fn index_columns(t: &[Token], i: usize) -> usize {
    let Some(open) = t[i.min(t.len())..]
        .iter()
        .position(|tok| *tok == Token::Punct('('))
    else {
        return 0;
    };
    let mut depth = 0;
    let mut columns = 1;
    for tok in &t[i + open..] {
        match tok {
            Token::Punct('(') => depth += 1,
            Token::Punct(')') => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            Token::Punct(',') if depth == 1 => columns += 1,
            _ => {}
        }
    }
    columns
}

/// The comma-separated parts outside parentheses.
fn split_top_level(t: &[Token]) -> Vec<&[Token]> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, tok) in t.iter().enumerate() {
        match tok {
            Token::Punct('(') => depth += 1,
            Token::Punct(')') => depth -= 1,
            Token::Punct(',') if depth == 0 => {
                parts.push(&t[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&t[start..]);
    parts.into_iter().filter(|p| !p.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checks(sql: &str) -> Vec<&'static str> {
        lint(sql)
            .expect("lexes")
            .into_iter()
            .map(|f| f.check)
            .collect()
    }

    #[test]
    fn splits_statements_outside_strings_and_comments() {
        let sql = "-- a; comment\nINSERT INTO t VALUES ('a;b', E'c\\';d', \"q;\"\"\");\n\
                   /* x; /* nested; */ */ DO $body$ BEGIN; END $body$;\nSELECT $$;$$";
        let found = statements(sql).expect("lexes");
        let texts: Vec<&str> = found.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "INSERT INTO t VALUES ('a;b', E'c\\';d', \"q;\"\"\");",
                "DO $body$ BEGIN; END $body$;",
                "SELECT $$;$$"
            ]
        );
        assert_eq!(found[0].line, 2);
        assert_eq!(found[1].line, 3);
        assert!(statements("SELECT 'x").is_err());
        assert!(statements("SELECT $a$ x").is_err());
    }

    #[test]
    fn passes_what_strong_migrations_passes() {
        let safe = "CREATE TABLE things (id bigserial PRIMARY KEY, data json, user_id bigint REFERENCES users);\n\
                    CREATE INDEX index_things_on_user_id ON things (user_id);\n\
                    ALTER TABLE things ADD COLUMN extra text NOT NULL, DROP COLUMN data;\n\
                    ALTER TABLE users ADD COLUMN nickname text;\n\
                    ALTER TABLE users ADD COLUMN credits integer DEFAULT 0 NOT NULL;\n\
                    ALTER TABLE users ADD COLUMN seen_at timestamp DEFAULT now();\n\
                    ALTER TABLE users ADD CONSTRAINT fk_a FOREIGN KEY (a_id) REFERENCES a (id) NOT VALID;\n\
                    ALTER TABLE users ADD CONSTRAINT nickname_present CHECK (nickname IS NOT NULL) NOT VALID;\n\
                    ALTER TABLE users ADD CONSTRAINT u UNIQUE USING INDEX index_users_on_x;\n\
                    ALTER TABLE users ALTER COLUMN nickname SET DEFAULT 'x', RENAME CONSTRAINT a TO b, DROP CONSTRAINT c;\n\
                    UPDATE users SET nickname = 'x' WHERE id < 10;\n\
                    CREATE UNIQUE INDEX \"wide\" ON public.things (a, b, c, d);";
        assert_eq!(checks(safe), Vec::<&str>::new());
        let concurrent = "-- seera:concurrently\n\
                          CREATE INDEX CONCURRENTLY IF NOT EXISTS i ON users (nickname);\n\
                          DROP INDEX CONCURRENTLY old_index;";
        assert_eq!(checks(concurrent), Vec::<&str>::new());
    }

    #[test]
    fn flags_what_strong_migrations_flags() {
        let cases = [
            ("CREATE INDEX i ON users (email);", "add_index"),
            (
                "CREATE INDEX ON public.users USING btree (email);",
                "add_index",
            ),
            (
                "CREATE INDEX CONCURRENTLY i ON users (email);",
                "concurrently",
            ),
            (
                "-- seera:concurrently\nCREATE INDEX CONCURRENTLY i ON users (a, b, c, d);",
                "add_index_columns",
            ),
            ("DROP INDEX i;", "remove_index"),
            ("ALTER TABLE users DROP COLUMN email;", "remove_column"),
            ("ALTER TABLE users DROP email;", "remove_column"),
            ("ALTER TABLE users RENAME COLUMN a TO b;", "rename_column"),
            ("ALTER TABLE users RENAME a TO b;", "rename_column"),
            ("ALTER TABLE users RENAME TO people;", "rename_table"),
            (
                "ALTER TABLE users ALTER COLUMN a TYPE bigint;",
                "change_column",
            ),
            (
                "ALTER TABLE users ALTER a SET DATA TYPE text;",
                "change_column",
            ),
            (
                "ALTER TABLE users ALTER COLUMN a SET NOT NULL;",
                "change_column_null",
            ),
            ("ALTER TABLE users ADD COLUMN a json;", "add_column_json"),
            (
                "ALTER TABLE users ADD COLUMN a bigserial;",
                "add_column_auto_incrementing",
            ),
            (
                "ALTER TABLE users ADD a int GENERATED ALWAYS AS IDENTITY;",
                "add_column_auto_incrementing",
            ),
            (
                "ALTER TABLE users ADD a int GENERATED ALWAYS AS (b + 1) STORED;",
                "add_column_generated_stored",
            ),
            (
                "ALTER TABLE users ADD COLUMN token uuid DEFAULT gen_random_uuid();",
                "add_column_default",
            ),
            (
                "ALTER TABLE users ADD COLUMN a_id bigint REFERENCES a;",
                "add_foreign_key",
            ),
            (
                "ALTER TABLE users ADD CONSTRAINT f FOREIGN KEY (a_id) REFERENCES a (id);",
                "add_foreign_key",
            ),
            (
                "ALTER TABLE users ADD FOREIGN KEY (a_id) REFERENCES a (id);",
                "add_foreign_key",
            ),
            (
                "ALTER TABLE users ADD CONSTRAINT c CHECK (a > 0);",
                "add_check_constraint",
            ),
            (
                "ALTER TABLE users ADD COLUMN a int CHECK (a > 0);",
                "add_check_constraint",
            ),
            (
                "ALTER TABLE users ADD CONSTRAINT u UNIQUE (email);",
                "add_unique_constraint",
            ),
            (
                "ALTER TABLE users ADD COLUMN code text UNIQUE;",
                "add_unique_constraint",
            ),
            (
                "ALTER TABLE users ADD CONSTRAINT e EXCLUDE USING gist (r WITH &&);",
                "add_exclusion_constraint",
            ),
            (
                "ALTER TABLE users ADD CONSTRAINT c CHECK (a > 0) NOT VALID;\nALTER TABLE users VALIDATE CONSTRAINT c;",
                "validate_constraint",
            ),
            (
                "BEGIN;\nALTER TABLE users ADD COLUMN a text;\nCOMMIT;",
                "transaction",
            ),
        ];
        for (sql, check) in cases {
            assert!(checks(sql).contains(&check), "{sql}: {:?}", checks(sql));
        }
        // Several actions, each checked.
        assert_eq!(
            checks("ALTER TABLE users ADD COLUMN a text, DROP COLUMN b, ALTER c TYPE int;"),
            ["remove_column", "change_column"]
        );
    }

    #[test]
    fn safety_assured_skips_one_statement() {
        let sql = "-- safety_assured: varchar to text, no rewrite\n\
                   ALTER TABLE users ALTER COLUMN a TYPE text;\n\
                   ALTER TABLE users ALTER COLUMN b TYPE text;";
        let findings = lint(sql).expect("lexes");
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].line, 3);
        // But never the transaction statements.
        assert_eq!(checks("-- safety_assured\nCOMMIT;"), ["transaction"]);
    }
}
