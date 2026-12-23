//! Which columns the values of a statement belong to: those that a value is stored in or compared with. The profiler hides
//! the values of secret ones. It reads the statement's words, not its grammar: a value belongs to every column of its
//! expression, on both sides of the `=` (`COALESCE(token, '') = ?`), and to all those of a comparison of several
//! (`(token, id) = (?, ?)`). Where it can't tell, it says so (`UNKNOWN`), and the value counts as one that could be a secret.
//!
//! The same rules as lyn-php's `SqlPlaceholders`, for SQLite's way of writing: `?`, `?2`, `:name`, `@name` and `$name` all have
//! a number, and the values are given in the order of those.

use std::collections::HashMap;

use super::redact::is_secret;

/// Stands for a column whose name the statement doesn't tell, as in `INSERT INTO users VALUES (?, ?)`.
pub(crate) const UNKNOWN: &str = "?";
/// Longer statements aren't read: a request must not wait for its profile.
const LONGEST: usize = 200_000;
/// Nor are those with more brackets in one another.
const DEEPEST: usize = 500;
/// A longer text isn't looked at for the name of a secret.
const LONGEST_NAME: usize = 200;
/// An expression with more columns than this has `UNKNOWN` for the rest.
const MOST: usize = 50;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Type {
    Text,
    Quoted,
    Word,
    Mark,
    Rest,
}

/// What a word does that isn't a column. `Any` begins another expression anywhere; `Query` only as a part of a query;
/// `Tables` as that, and what follows is where the rows come from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Does {
    Any,
    Query,
    Tables,
    Nothing,
}

fn does(word: &str) -> Option<Does> {
    Some(match word {
        "AND" | "OR" | "WHERE" | "ON" | "HAVING" | "SELECT" | "LIMIT" | "OFFSET" | "FETCH" | "ORDER" | "GROUP" | "PARTITION" | "RETURNING" | "UNION" | "INTERSECT" | "EXCEPT" | "MINUS" | "UPDATE"
        | "DELETE" | "VALUES" | "WHEN" | "THEN" | "ELSE" => Does::Any,
        "SET" | "WINDOW" => Does::Query,
        "FROM" | "JOIN" | "USING" | "WITH" => Does::Tables,
        "LIKE" | "ILIKE" | "IN" | "BETWEEN" | "IS" | "REGEXP" | "RLIKE" | "GLOB" | "MATCH" | "SIMILAR" | "NOT" | "NULL" | "ALL" | "ANY" | "SOME" | "DISTINCT" | "AS" | "TO" | "BINARY" | "TRUE" | "FALSE" | "DEFAULT"
        | "ESCAPE" | "COLLATE" | "BY" | "FOR" | "ASC" | "DESC" | "ARRAY" | "ROW" | "RECURSIVE" | "END" => Does::Nothing,
        _ => return None,
    })
}

/// The words between INSERT and the table.
const BEFORE_TABLE: [&str; 10] = ["OR", "REPLACE", "IGNORE", "ROLLBACK", "ABORT", "FAIL", "LOW_PRIORITY", "HIGH_PRIORITY", "DELAYED", "INTO"];

/// Columns by their number in `Reader::known`, each with the bracket that it is from (0: none, it is the expression's own;
/// -1: several).
type Names = Vec<(usize, i32)>;

/// An expression that holds a value or a bracket. `inside`: the one its bracket is a part of; `bracket`: that bracket's
/// number; `all`: whether it takes over every column from there, or only those from other brackets.
#[derive(Clone)]
struct Expression {
    names: Names,
    inside: Option<usize>,
    bracket: i32,
    all: bool,
}

/// The columns that a row's values, or those of a SELECT, are stored in.
#[derive(Clone)]
enum Target {
    /// By position; None where the list has no name
    Columns(Vec<Option<usize>>),
    /// Told after the rows: `(VALUES (?, ?)) AS source (id, token)`
    Later(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Is {
    Statement,
    Round,
    Case,
    Values,
}

/// An open bracket; the statement itself is the first.
struct Open {
    is: Is,
    number: i32,
    inside: Option<usize>,
    /// When it is one of a query's tables: the word before them
    source: Option<&'static str>,
    /// Whether it is a query, whose commas end an expression
    query: bool,
    /// The columns whose values it stands for
    given: Names,
    /// Where the SELECT in it is stored
    into: Option<Target>,
    list: Option<Target>,
    item: usize,
    /// What the WHENs of `CASE a WHEN ...` are compared with
    kept: Option<Kept>,
    // The expression that is read now
    names: Names,
    places: Vec<usize>,
    at: Option<usize>,
    /// Whether the next AND is BETWEEN's
    between: bool,
    /// Whether its columns are among `given`
    gives: bool,
    tables: Option<&'static str>,
    /// Whether a SELECT can follow
    fresh: bool,
}

#[derive(Default)]
struct Kept {
    names: Names,
    places: Vec<usize>,
    at: Option<usize>,
    there: bool,
}

struct Reader<'a> {
    types: Vec<Type>,
    texts: Vec<&'a str>,
    /// Every name that was seen, once. The first is `UNKNOWN`
    known: Vec<String>,
    by_name: HashMap<String, usize>,
    /// Which value each placeholder stands for, from 1
    numbers: Vec<usize>,
    named: HashMap<&'a str, usize>,
    highest: usize,
    /// The expression each placeholder is in
    places: Vec<usize>,
    expressions: Vec<Option<Expression>>,
    /// Those that are alike: a statement may have 32,766 placeholders
    alike: HashMap<(Option<usize>, i32, bool, Vec<usize>), usize>,
    open: Vec<Open>,
    brackets: i32,
    /// Something is where it can't be
    broken: bool,
    later: Vec<Vec<Option<usize>>>,
    aliases: HashMap<String, Names>,
}

/// What is known of the columns of one value.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Belongs {
    pub secret: bool,
    /// One of its columns isn't told: a text could be anything
    pub unsure: bool,
}

/// For each of the `count` values of a statement, whether it goes to a secret column.
pub(crate) fn belongs(sql: &str, count: usize) -> Vec<Belongs> {
    let unsure = || vec![Belongs { secret: false, unsure: true }; count];
    let Some((known, columns)) = read(sql).filter(|(_, c)| c.len() == count) else { return unsure() };
    let secret: Vec<bool> = known.iter().map(|k| is_secret(k)).collect();
    columns.iter().map(|c| Belongs { secret: c.iter().any(|n| secret[*n]), unsure: c.contains(&0) }).collect()
}

/// The names there are, and the columns of each value by their numbers in those. None: the statement can't be read, or
/// nothing can be told of any of its values.
fn read(sql: &str) -> Option<(Vec<String>, Vec<std::rc::Rc<Vec<usize>>>)> {
    if sql.len() > LONGEST {
        return None;
    }
    let mut r = Reader {
        types: Vec::new(), texts: Vec::new(), known: vec![UNKNOWN.into()], by_name: HashMap::from([(UNKNOWN.into(), 0)]), numbers: Vec::new(), named: HashMap::new(), highest: 0,
        places: Vec::new(), expressions: Vec::new(), alike: HashMap::new(), open: Vec::new(), brackets: 0, broken: false, later: Vec::new(), aliases: HashMap::new(),
    };
    r.tokens(sql)?;
    r.push(Is::Statement, None)?;
    let mut i = 0;
    while i < r.types.len() {
        i = r.token(i)? + 1;
    }
    if r.broken || r.open.len() > 1 {
        return None;
    }
    r.end_of_expression();
    r.result()
}

fn add(names: &mut Names, mut name: usize, bracket: i32) {
    if !names.iter().any(|n| n.0 == name) && names.len() >= MOST {
        name = 0;
    }
    match names.iter_mut().find(|n| n.0 == name) {
        Some(n) => n.1 = if n.1 == bracket { bracket } else { -1 },
        None => names.push((name, bracket)),
    }
}

/// `first` before the others, once.
fn before(first: usize, names: Names) -> Names {
    let mut out = vec![(first, 0)];
    out.extend(names.into_iter().filter(|n| n.0 != first));
    out
}

/// How long the quoted text at the start of `s` is, quotes included. None: it has no end.
fn quoted(s: &str, close: char) -> Option<usize> {
    let mut at = 1;
    loop {
        at += s[at..].find(close)? + 1;
        if close == ']' || !s[at..].starts_with(close) {
            return Some(at);
        }
        at += 1;
    }
}

impl<'a> Reader<'a> {
    fn tokens(&mut self, sql: &'a str) -> Option<()> {
        let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$' || !c.is_ascii();
        let mut at = 0;
        while let Some(c) = sql[at..].chars().next() {
            let rest = &sql[at..];
            let word = |from: usize| from + rest[from..].find(|c| !is_name(c)).unwrap_or(rest.len() - from);
            let (what, long) = match c {
                c if c.is_ascii_whitespace() || c == '\u{b}' => (None, 1),
                '-' if rest.starts_with("--") => (None, rest.find('\n').unwrap_or(rest.len())),
                '/' if rest.starts_with("/*") => (None, rest[2..].find("*/").map_or(rest.len(), |i| i + 4)),
                '\'' => (Some(Type::Text), quoted(rest, '\'')?),
                '"' | '`' => (Some(Type::Quoted), quoted(rest, c)?),
                '[' => (Some(Type::Quoted), quoted(rest, ']')?),
                '?' => (Some(Type::Mark), 1 + rest[1..].find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len() - 1)),
                ':' if rest.starts_with("::") => (Some(Type::Rest), 2),
                ':' | '@' | '$' | '#' if word(1) > 1 => (Some(Type::Mark), word(1)),
                c if c.is_ascii_alphabetic() || c == '_' || !c.is_ascii() => (Some(Type::Word), word(0)),
                // (a number, with what belongs to it: 1.5e3, 0x1F)
                '0'..='9' => (Some(Type::Rest), rest.find(|c: char| !(is_name(c) || c == '.')).unwrap_or(rest.len())),
                _ => (Some(Type::Rest), 1),
            };
            if let Some(t) = what {
                self.types.push(t);
                self.texts.push(&rest[..long]);
            }
            at += long;
        }
        Some(())
    }

    fn know(&mut self, name: &str) -> usize {
        if let Some(n) = self.by_name.get(name) {
            return *n;
        }
        self.known.push(name.into());
        self.by_name.insert(name.into(), self.known.len() - 1);
        self.known.len() - 1
    }

    /// The name that a word or a name in quotes says.
    fn name(&mut self, i: usize) -> usize {
        let text = self.texts[i];
        if self.types[i] != Type::Quoted {
            return self.know(text);
        }
        let inside = &text[1..text.len() - 1];
        let name = match &text[..1] {
            "[" => inside.to_string(),
            q => inside.replace(&q.repeat(2), q),
        };
        self.know(&name)
    }

    /// Whether token `i` is this word or sign (not in quotes).
    fn is(&self, i: usize, text: &str) -> bool {
        self.types.get(i).is_some_and(|t| !matches!(t, Type::Quoted | Type::Text)) && self.texts[i].eq_ignore_ascii_case(text)
    }

    fn was(&self, i: usize, text: &str) -> bool {
        i > 0 && self.is(i - 1, text)
    }

    fn top(&mut self) -> &mut Open {
        self.open.last_mut().expect("the statement itself is never closed")
    }

    /// Reads token `i`, and gives the last one that was read with it.
    fn token(&mut self, i: usize) -> Option<usize> {
        let text = self.texts[i];
        match self.types[i] {
            Type::Mark => {
                let number = match text.strip_prefix('?') {
                    Some("") => self.highest + 1,
                    Some(n) => n.parse().ok().filter(|n| (1..=LONGEST).contains(n))?,
                    None => *self.named.entry(text).or_insert(self.highest + 1),
                };
                self.highest = self.highest.max(number);
                let place = self.numbers.len();
                self.numbers.push(number);
                self.places.push(0);
                self.top().places.push(place);
            }
            Type::Quoted | Type::Word => return self.word(i),
            Type::Text => {
                // The key of a secret in JSON: data->>'token' = ?, json_set(data, '$.token', ?)
                if text.len() <= LONGEST_NAME && is_secret(text) {
                    let name = self.know(text);
                    add(&mut self.top().names, name, 0);
                }
            }
            Type::Rest => match text {
                "(" => self.push(Is::Round, None)?,
                ")" => {
                    self.broken |= self.open.len() == 1;
                    self.pop();
                }
                "," if self.top().query => {
                    self.end_of_expression();
                    self.top().item += 1;
                }
                ";" => {
                    self.broken |= self.open.len() > 1;
                    self.clause("");
                    self.top().into = None;
                }
                "*" if [".", ",", "SELECT", "DISTINCT", "ALL"].iter().any(|b| self.was(i, b)) => {
                    let top = self.top();
                    add(&mut top.names, 0, 0); // (SELECT * FROM t) = ?
                    if top.list.is_some() {
                        top.list = Some(Target::Columns(vec![])); // SELECT u.*, ?: how many columns come before it isn't known
                    }
                }
                _ => {}
            },
        }
        Some(i)
    }

    fn word(&mut self, i: usize) -> Option<usize> {
        let in_quotes = self.types[i] == Type::Quoted;
        let word = self.texts[i].to_ascii_uppercase();
        let does = if in_quotes { None } else { does(&word) };
        let plain = |w: &str| !in_quotes && word == w;
        if plain("INSERT") || plain("REPLACE") {
            return self.insert(i);
        }
        if plain("VALUES") && (self.is(i + 1, "(") || self.is(i + 1, "ROW")) {
            return self.values(i);
        }
        if plain("CASE") {
            self.push(Is::Case, None)?;
            // CASE a WHEN ...: what a is compared with is one expression with it
            self.top().kept = (!self.is(i + 1, "WHEN")).then(Kept::default);
        } else if plain("END") && self.top().is == Is::Case {
            self.pop();
        } else if matches!(does, None | Some(Does::Nothing)) {
            if plain("BETWEEN") {
                self.top().between = true;
            }
            if plain("TABLE") && self.was(i, "(") {
                add(&mut self.top().names, 0, 0); // (TABLE t) = ?
            }
            // (a name before a bracket is a function's, one before a dot a table's, one after :: a type's)
            if does.is_none() && !self.is(i + 1, "(") && !self.is(i + 1, ".") && !self.was(i, "::") {
                let name = self.name(i);
                let after_as = self.was(i, "AS");
                let top = self.open.last_mut()?;
                if top.query && top.tables.is_none() && !top.names.is_empty() && after_as {
                    let of = self.aliases.entry(self.known[name].to_uppercase()).or_default();
                    top.names.iter().for_each(|n| add(of, n.0, 0));
                }
                add(&mut top.names, name, 0);
                top.fresh = false;
            } else if does.is_none() && self.is(i + 1, "(") {
                let name = self.name(i);
                if is_secret(&self.known[name]) {
                    add(&mut self.top().names, name, 0); // set_password(?, ?)
                }
            }
        } else if plain("AND") && self.top().between {
            self.top().between = false; // BETWEEN ? AND ?
        } else if self.top().is == Is::Case && (plain("WHEN") || plain("THEN") || plain("ELSE")) {
            self.when(&word);
        } else if plain("AND") || plain("OR") {
            self.end_of_expression();
        } else {
            let distinct_from = (plain("FROM") || plain("ON")) && self.was(i, "DISTINCT");
            let top = self.top();
            // (a WITH in the middle of something is a word of that)
            let begins = !plain("WITH") || (top.names.is_empty() && top.places.is_empty()) || top.fresh;
            if (does == Some(Does::Any) || top.query || (plain("WITH") && top.fresh)) && !distinct_from && begins {
                self.clause(&word);
            }
        }
        Some(i)
    }

    /// What begins with one of a query's words.
    fn clause(&mut self, word: &str) {
        self.end_of_expression();
        let in_case = self.top().is == Is::Case;
        self.broken |= in_case;
        let top = self.top();
        top.query |= matches!(word, "SELECT" | "WITH" | "UPDATE" | "DELETE" | "VALUES");
        top.gives = matches!(word, "SELECT" | "VALUES") || !top.query;
        top.list = if word == "SELECT" { top.into.clone() } else { None };
        top.item = 0;
        top.tables = ["FROM", "JOIN", "USING", "WITH"].into_iter().find(|w| *w == word);
        top.fresh = matches!(word, "UNION" | "INTERSECT" | "EXCEPT" | "MINUS");
    }

    /// CASE [a] WHEN ... THEN ... ELSE ...: its value is one after THEN or ELSE, the others are only looked at.
    fn when(&mut self, word: &str) {
        let is_when = word == "WHEN";
        let top = self.top();
        let gives = top.gives;
        match &mut top.kept {
            Some(kept) if is_when && kept.there => {
                let kept = std::mem::take(kept);
                self.end_of_expression();
                let top = self.top();
                (top.names, top.places, top.at) = (kept.names, kept.places, kept.at);
            }
            Some(_) if is_when => {}
            Some(kept) if !gives => *kept = Kept { names: std::mem::take(&mut top.names), places: std::mem::take(&mut top.places), at: top.at.take(), there: true },
            _ => self.end_of_expression(),
        }
        self.top().gives = !is_when;
    }

    fn push(&mut self, is: Is, list: Option<Target>) -> Option<()> {
        if self.open.len() > DEEPEST {
            return None;
        }
        let (mut inside, mut source, mut into) = (None, None, None);
        if let Some(top) = self.open.last_mut() {
            inside = Some(*top.at.get_or_insert_with(|| {
                self.expressions.push(None);
                self.expressions.len() - 1
            }));
            source = top.tables.or(if top.query && list.is_none() { None } else { top.source });
            into = if is == Is::Round && top.fresh { top.into.clone() } else { None };
        }
        self.brackets += 1;
        self.open.push(Open {
            is, number: self.brackets, inside, source, query: is == Is::Statement || list.is_some(), given: vec![], into, list, item: 0, kept: None,
            names: vec![], places: vec![], at: None, between: false, gives: is == Is::Round, tables: None, fresh: is == Is::Round,
        });
        Some(())
    }

    fn pop(&mut self) {
        if self.open.len() < 2 {
            return;
        }
        self.end_of_expression();
        if let Some(kept) = self.top().kept.take().filter(|k| k.there) {
            let top = self.top();
            (top.names, top.places, top.at) = (kept.names, kept.places, kept.at);
            top.gives = false;
            self.end_of_expression();
        }
        let Some(closed) = self.open.pop() else { return };
        let top = self.top();
        for (name, _) in closed.given {
            add(&mut top.names, name, closed.number); // LOWER(token) = ?
        }
        top.fresh = false;
    }

    fn end_of_expression(&mut self) {
        let Some(top) = self.open.last_mut() else { return };
        if top.gives {
            for (name, _) in &top.names {
                add(&mut top.given, *name, 0);
            }
        }
        let mut names = std::mem::take(&mut top.names);
        let places = std::mem::take(&mut top.places);
        let at = top.at.take();
        (top.between, top.fresh) = (false, false);
        if places.is_empty() && at.is_none() {
            return;
        }
        if top.tables.is_some() && at.is_some() {
            names.retain(|n| n.0 != 0);
            names.push((0, 0)); // FROM json_each(?) AS new (id, t)
        }
        // A value of a query that is one of the tables of another: where that puts it isn't followed. MERGE's USING calls
        // its values what the table does
        let value = top.source.is_some() && top.query && (top.list.is_some() || top.gives);
        if value && (top.source != Some("USING") || names.is_empty() && top.list.is_none()) {
            names = before(0, names);
        }
        let column = match &top.list {
            None => None,
            Some(Target::Columns(list)) => Some(Ok(list.get(top.item).copied().flatten().unwrap_or(0))),
            Some(Target::Later(n)) => Some(Err(format!("\0{} {}", n, top.item))),
        };
        let inside = if top.source.is_some() && top.query && !value { None } else { top.inside };
        let bracket = if top.given.is_empty() && top.is != Is::Case { 0 } else { top.number };
        if let Some(c) = column {
            let c = c.unwrap_or_else(|later| self.know(&later));
            names = before(c, names);
        }
        let at = match at {
            Some(at) => {
                self.expressions[at] = Some(Expression { names, inside, bracket, all: !value });
                at
            }
            None => *self.alike.entry((inside, bracket, !value, names.iter().map(|n| n.0).collect())).or_insert_with(|| {
                self.expressions.push(Some(Expression { names, inside, bracket, all: !value }));
                self.expressions.len() - 1
            }),
        };
        for p in places {
            self.places[p] = at;
        }
    }

    #[allow(clippy::type_complexity)]
    fn result(self) -> Option<(Vec<String>, Vec<std::rc::Rc<Vec<usize>>>)> {
        use std::rc::Rc;
        let (mut around, mut columns): (Vec<Rc<Names>>, Vec<Rc<Vec<usize>>>) = (Vec::new(), Vec::new());
        let mut alike: HashMap<(usize, i32, bool), Rc<Names>> = HashMap::new();
        for e in &self.expressions {
            let e = e.as_ref()?;
            // (what a bracket is in has a lower number, so it is known by now)
            let seen = match e.inside {
                None => Rc::default(),
                Some(i) => {
                    let outer = &self.expressions.get(i)?.as_ref()?.names;
                    let bracket = if outer.iter().any(|n| n.1 == e.bracket) { e.bracket } else { 0 };
                    let of = around.get(i)?;
                    alike.entry((i, bracket, e.all)).or_insert_with(|| {
                        // Without what they have from its own bracket: in `(a = ? OR token = ?)` the first value isn't the token
                        let mut all = Names::clone(of);
                        outer.iter().filter(|(_, from)| (bracket == 0 || *from != bracket) && (e.all || *from != 0)).for_each(|(n, _)| add(&mut all, *n, 0));
                        Rc::new(all)
                    }).clone()
                }
            };
            let mut all: Vec<usize> = seen.iter().map(|n| n.0).collect();
            for (n, _) in &e.names {
                if !all.contains(n) {
                    all.push(*n);
                }
            }
            around.push(seen);
            columns.push(Rc::new(self.told(all)));
        }
        // One for each number, which can stand in several places
        let mut out: Vec<Option<Rc<Vec<usize>>>> = vec![None; self.highest];
        for (place, number) in self.numbers.iter().enumerate() {
            let of = &columns[self.places[place]];
            match &mut out[number - 1] {
                None => out[number - 1] = Some(of.clone()),
                Some(have) if Rc::ptr_eq(have, of) => {}
                Some(have) => {
                    let more: Vec<usize> = of.iter().filter(|n| !have.contains(n)).copied().collect();
                    if !more.is_empty() {
                        Rc::make_mut(have).extend(more);
                    }
                }
            }
        }
        Some((self.known, out.into_iter().map(|c| c.unwrap_or_else(|| Rc::new(vec![0]))).collect()))
    }

    /// The columns, with those that came after the rows in their place, and with what other names stand for.
    fn told(&self, names: Vec<usize>) -> Vec<usize> {
        let mut told: Names = Vec::new();
        for n in names {
            let later = self.known[n].strip_prefix('\0').and_then(|l| l.split_once(' ')).and_then(|(list, item)| Some((list.parse::<usize>().ok()?, item.parse::<usize>().ok()?)));
            let n = later.map_or(n, |(list, item)| self.later[list].get(item).copied().flatten().unwrap_or(0));
            if !told.iter().any(|t| t.0 == n) {
                told.push((n, 0));
            }
        }
        let mut i = 0;
        while i < told.len() && !self.aliases.is_empty() {
            for (n, _) in self.aliases.get(&self.known[told[i].0].to_uppercase()).into_iter().flatten() {
                add(&mut told, *n, 0);
            }
            i += 1;
        }
        told.into_iter().map(|t| t.0).collect()
    }

    /// INSERT [OR ...] INTO table [AS alias] [(columns)], then VALUES (...), (...), or SELECT ..., or SET column = ...
    fn insert(&mut self, at: usize) -> Option<usize> {
        let mut i = at + 1;
        if self.is(i, "(") {
            // Either MERGE's INSERT (columns) VALUES (...), or the function INSERT(...) or REPLACE(...)
            let (columns, after) = self.names(i).unwrap_or_default();
            let i = if after > 0 { after } else { i };
            return if self.is(i, "VALUES") { self.rows(i + 1, Target::Columns(columns)) } else { Some(at) };
        }
        while self.types.get(i) == Some(&Type::Word) && BEFORE_TABLE.iter().any(|w| self.texts[i].eq_ignore_ascii_case(w)) {
            i += 1;
        }
        i += 1;
        while self.is(i, ".") {
            i += 2; // schema.table
        }
        i += if self.is(i, "AS") { 2 } else { 0 };
        let (columns, after) = self.names(i).unwrap_or_default();
        i = if after > 0 { after } else { i };
        let top = self.top();
        top.query = true;
        (top.source, top.inside) = (None, None); // (WITH x AS (INSERT ...): the values are stored, whatever x is used for)
        // What may come first: OUTPUT, OVERRIDING ... VALUE
        while i < self.types.len() && !["VALUES", "SELECT", "SET", "WITH", "("].iter().any(|w| self.is(i, w)) && !self.is(i + 1, "(") {
            i += 1;
        }
        if self.is(i, "VALUES") || self.is(i, "VALUE") {
            return self.rows(i + 1, Target::Columns(columns));
        }
        self.clause("");
        let top = self.top();
        top.fresh = true;
        top.into = Some(Target::Columns(columns));
        Some(i - 1)
    }

    /// Rows of values from token `i` on: gives the last token.
    fn rows(&mut self, mut i: usize, columns: Target) -> Option<usize> {
        self.clause("VALUES");
        let depth = self.open.len();
        loop {
            i += usize::from(self.is(i, "ROW"));
            if !self.is(i, "(") {
                return Some(i - 1);
            }
            self.push(Is::Values, Some(columns.clone()))?;
            i += 1;
            while i < self.types.len() && !(self.is(i, ")") && self.open.len() == depth + 1) {
                i = self.token(i)? + 1;
            }
            self.broken |= i >= self.types.len();
            self.pop();
            if !self.is(i + 1, ",") {
                return Some(i);
            }
            i += 2;
        }
    }

    /// VALUES that aren't an INSERT's: `(VALUES (?, ?)) AS source (id, token)`.
    fn values(&mut self, i: usize) -> Option<usize> {
        if self.is(i + 3, ")") && self.types[i + 2] != Type::Mark {
            return Some(i);
        }
        if let Some(into) = self.top().into.clone() {
            return self.rows(i + 1, into);
        }
        let number = self.later.len();
        self.later.push(Vec::new());
        let end = self.rows(i + 1, Target::Later(number))?;
        let mut at = end + 1;
        if self.is(at, ")") {
            at += if self.is(at + 1, "AS") { 3 } else { 2 };
            if let Some((names, after)) = self.names(at) {
                self.later[number] = names;
                self.pop();
                return Some(after - 1);
            }
        }
        Some(end)
    }

    /// The names in the bracket at `i`, and what comes after it; None when it isn't a list of names.
    fn names(&mut self, mut i: usize) -> Option<(Vec<Option<usize>>, usize)> {
        if !self.is(i, "(") {
            return None;
        }
        let mut names: Vec<Option<usize>> = Vec::new();
        let mut item = 0;
        i += 1;
        while i < self.types.len() && !self.is(i, ")") {
            let free = names.get(item).copied().flatten().is_none();
            if matches!(self.types[i], Type::Word | Type::Quoted) && free {
                let name = self.name(i);
                names.resize(item + 1, None);
                names[item] = Some(name);
            } else if self.is(i, ",") {
                item += 1;
            } else {
                return None;
            }
            i += 1;
        }
        Some((names, i + 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The columns of each value: `a b+c`.
    fn told(sql: &str) -> String {
        let Some((known, columns)) = read(sql) else { return "unread".into() };
        columns.iter().map(|c| c.iter().map(|n| known[*n].as_str()).collect::<Vec<_>>().join("+")).collect::<Vec<_>>().join(" ")
    }

    /// (`secret` is a name of a secret; most are the cases of lyn-php's tests/ProfilerTest.php)
    #[test]
    fn a_value_belongs_to_every_column_of_its_expression() {
        for (sql, columns) in [
            ("INSERT INTO t (a, secret, b) VALUES (1, ?, ?)", "secret b"),
            ("INSERT INTO t (a, secret, b) VALUES ('x, (?', ?, NULL), (?, 'it''s', ?)", "secret a b"),
            ("INSERT INTO t (a, secret, b) VALUES (COALESCE(?, 1, 2), LOWER(?), ?)", "a secret b"),
            ("INSERT INTO t (a, b, secret) VALUES (?, -1.5e3, ?),(?,?,?)", "a secret a b secret"),
            ("INSERT INTO t (a, secret) VALUES (CASE WHEN ? THEN 1 ELSE 2 END, ?)", "a secret"),
            ("INSERT INTO t (a, owner) VALUES (?, (SELECT id FROM u WHERE token = ?))", "a owner+token"),
            (r#"INSERT INTO "my db"."my (t)" ("a, b", "secret"" (x)") VALUES (1, ?)"#, r#"secret" (x)"#),
            ("INSERT INTO `s`.`t` (`a`, `VALUES`, `secret`) VALUES (1, 2, ?)", "secret"),
            ("INSERT INTO [dbo].[my t] ([a], [secret (x)]) OUTPUT inserted.id VALUES (1, ?)", "secret (x)"),
            ("insert\n into\tt(a,secret)values(1,?)", "secret"),
            (r#"INSERT INTO t ("ключ", пароль) VALUES (1, ?)"#, "пароль"),
            ("INSERT OR REPLACE INTO t (a, secret) VALUES (1, ?)", "secret"),
            ("INSERT IGNORE INTO t (a, secret) VALUE (1, ?)", "secret"),
            ("REPLACE INTO t (a, secret) VALUES (1, ?)", "secret"),
            ("INSERT INTO t AS x (a, secret) OVERRIDING SYSTEM VALUE VALUES (1, ?)", "secret"),
            ("INSERT INTO t (a, secret) VALUES (1, ?) ON CONFLICT (a) DO UPDATE SET b = ?, secret = excluded.secret, c = ? RETURNING id", "secret b c"),
            ("INSERT INTO t (a, secret) VALUES (1, ?) ON DUPLICATE KEY UPDATE a = VALUES(a), secret = ?, b = ?", "secret secret b"),
            ("INSERT INTO t SET a = ?, secret = ?", "a secret"),
            ("INSERT INTO t (a, secret, b) SELECT 1, ?, ? FROM u WHERE id = ? UNION ALL SELECT ?, ?, 3", "secret b id a secret"),
            ("INSERT INTO t (a, secret) (SELECT 1, ? FROM u WHERE id = ?)", "secret id"),
            ("WITH u AS (SELECT id FROM v WHERE n = ?) INSERT INTO t (a, secret) SELECT id, ? FROM u", "n secret"),
            ("INSERT INTO t (a, secret) WITH u AS (SELECT 1 WHERE n = ?) SELECT 1, ? FROM u", "n secret"),
            ("INSERT INTO a (x, y) VALUES (?, ?); UPDATE b SET z = ?", "x y z"),
            ("INSERT INTO t DEFAULT VALUES", ""),
            ("INSERT INTO t VALUES (1, ?, ?)", "? ?"),
            ("INSERT INTO t SELECT ?, ? FROM u WHERE id = ?", "? ? id"),
            ("INSERT INTO t (a) VALUES (?, ?)", "a ?"),
            ("INSERT INTO t", ""),
            ("INSERT", ""),
            ("MERGE INTO t USING (SELECT ? AS [a], ? AS [secret]) AS [s] ON (t.a = s.a) WHEN NOT MATCHED THEN INSERT ([a], [secret]) VALUES ([s].[a], ?);", "a secret secret"),
            ("MERGE INTO t USING (VALUES (1, ?, ?), (?, ?, ?)) AS s (a, secret, b) ON t.a = s.a", "secret b a secret b"),
            ("SELECT * FROM (VALUES (?, ?)) v", "? ?"),
            ("SELECT * FROM (VALUES ROW(?, 1), ROW(2, ?)) AS v (a, secret)", "a+? secret+?"),
            (r#"SELECT * FROM t WHERE a = 1 AND "t"."secret" = ? OR b <> ? LIMIT ? OFFSET ?"#, "secret b  "),
            ("SELECT * FROM t WHERE secret IN (?, ?) AND b NOT IN (?) AND c NOT LIKE ? AND ? < d", "secret secret b c d"),
            ("SELECT * FROM t WHERE secret BETWEEN ? AND ? AND ? = b", "secret secret b"),
            ("UPDATE t SET a = a + ?, secret = COALESCE(?, secret), b = CASE WHEN c = ? THEN ? ELSE b END WHERE LOWER(d) = ?", "a secret b+c b d"),
            ("UPDATE t SET a = REPLACE(a, ?, ?), b = INSERT(b, 1, 2, ?), secret = ?", "a a b secret"),
            ("SELECT * FROM t WHERE LOWER(?) = secret", "secret"),
            ("SELECT * FROM t WHERE CAST(? AS TEXT) = secret", "secret+TEXT"),
            ("SELECT * FROM t WHERE (secret, a) = (?, ?) AND b = ?", "secret+a secret+a b"),
            ("SELECT * FROM t WHERE (a, secret) IN ((?, ?), (?, ?))", "a+secret a+secret a+secret a+secret"),
            ("UPDATE t SET (secret, a) = ROW(?, ?), b = ?", "secret+a secret+a b"),
            ("SELECT * FROM t WHERE COALESCE(secret, '') = ? AND ? = COALESCE(b, secret, 'x')", "secret b+secret"),
            ("SELECT * FROM t WHERE ? = LOWER(t.secret) OR ? = b", "secret b"),
            ("SELECT * FROM t WHERE secret || a = ? AND ? IN (b, secret)", "secret+a b+secret"),
            ("SELECT * FROM t WHERE (a = ? OR secret = ?) AND NOT (secret = 1 AND a = 2) AND b = ?", "a secret b"),
            ("SELECT * FROM t WHERE secret IS NOT DISTINCT FROM ? AND SUBSTRING(secret FROM ? FOR 2) = b", "secret b+secret"),
            ("SELECT * FROM t WHERE CASE secret WHEN ? THEN 1 WHEN ? THEN ? ELSE ? END = b", "b+secret b+secret b b"),
            ("SELECT * FROM t WHERE CASE ? WHEN 1 THEN 2 WHEN secret THEN a END = b", "b+secret"),
            ("SELECT CASE WHEN secret = ? AND c = ? THEN b WHEN c = ? THEN ? END, CASE a WHEN 1 THEN 2 WHEN ? END FROM t", "secret c c  a"),
            ("INSERT INTO t (a, secret) SELECT ?, ? UNION SELECT ?, ? INTERSECT SELECT ?, ?", "a secret a secret a secret"),
            ("INSERT INTO t (a, secret) (SELECT ?, ?) UNION ALL ((SELECT ?, ?)) ORDER BY 1 LIMIT ?", "a secret a secret "),
            ("INSERT INTO t (a, secret) SELECT u.*, ? FROM u", "?"),
            ("INSERT INTO t (a, secret) SELECT 1, 2 * ? FROM u ON CONFLICT (a) DO UPDATE SET b = ?", "secret b"),
            ("INSERT INTO t (a, secret) (VALUES (?, ?))", "a secret"),
            ("INSERT INTO t (a, secret) WITH u AS (SELECT ? AS x, ? AS y WHERE n = ?), v AS (SELECT 1) SELECT x, ? FROM u", "?+x ?+y n secret"),
            ("INSERT INTO t (a, secret) WITH u (x, secret) AS (VALUES (?, 1)) VALUES (?, ?)", "x+secret+? a secret"),
            ("UPDATE t SET secret = v.x FROM (SELECT ? AS x FROM w WHERE n = ?) v WHERE t.id = ?", "?+x n id"),
            ("SELECT COUNT(*) FROM (SELECT * FROM t WHERE a = ? AND secret = ?) AS s JOIN unnest(?) AS token ON b = ?", "a secret token+? b"),
            ("WITH secrets AS (INSERT INTO t (a, secret) VALUES (?, ?) RETURNING id), d AS (UPDATE t SET a = ?, secret = ? WHERE b = ?) SELECT 1", "a secret a secret b"),
            ("MERGE INTO t USING (SELECT 1 AS b, ?) AS s ON (t.a = s.a) WHEN MATCHED THEN UPDATE SET c = ?", "? c"),
            ("SELECT * FROM t WHERE data->>'secret' = ? AND data->>'a' = ? AND b = 'secret'", "data+'secret' data"),
            ("UPDATE t SET data = json_set(data, '$.secret', ?), b = ? WHERE kind = 'secret' AND c = ?", "data+'$.secret' b c"),
            ("SELECT set_secret(?, ?), LOWER(?)", "set_secret set_secret "),
            ("WITH u AS (SELECT LOWER(secret) AS s, b AS c FROM t AS b) SELECT * FROM u WHERE s = ? AND C = ?", "s+secret C+b"),
            ("SELECT x AS y, CAST(b AS y) FROM (SELECT secret AS X FROM t) AS u WHERE y = ? AND b = ?", "y+x+secret b"),
            ("SELECT 1 FROM t WHERE (SELECT * FROM u) = ? AND a = ?", "? a"),
            ("SELECT 1 FROM t WHERE ? IN (SELECT u.* FROM u) AND ? = (SELECT COUNT(*) FROM u)", "? "),
            ("SELECT 1 FROM t WHERE ? IN (SELECT a, * FROM u) OR ? IN (SELECT DISTINCT * FROM u) OR ? IN (TABLE u) OR 2 * ? = b", "a+? ? ?+TABLE+u b"),
            ("INSERT INTO t (a, secret, b, c) VALUES (?3, ?1, ?, ?1)", "secret+c ? a b"),
            ("SELECT 1 WHERE a = ?3", "? ? a"),
            ("UPDATE t SET secret = u.s FROM unnest(?, ?) AS u (id, s) WHERE t.id = u.id AND b = ?", "id+s+? id+s+? b"),
            ("SELECT * FROM login(?, LOWER(?)) WHERE a = ?", "? ? a"),
            ("INSERT INTO t (a, secret) VALUES (/* , ? */ 1, -- , ?\n ?)", "secret"),
            // SQLite's names: each has a number, the first time it stands there
            ("INSERT INTO t (a, secret, b) VALUES (:v, @s, $v), (?, :v, 1)", "a+secret secret b a"),
            ("SELECT 1 WHERE a = :x AND secret = ?1 AND b = ?", "a+secret b"),
            ("SELECT 1 WHERE a = #x AND :y::b = c", "a c"),
            // JSON, as SQLite reads it
            ("SELECT * FROM t WHERE json_extract(data, '$.secret') = ? AND data->'a' = ?", "data+'$.secret' data"),
            ("UPDATE t SET data = json_patch(data, ?) WHERE id = ?", "data id"),
            ("SELECT * FROM \"t\" WHERE \"se\"\"cret\" = ? AND `sec``ret` = ? AND [a b] = ?", "se\"cret sec`ret a b"),
            ("SELECT * FROM (TABLE u) WHERE a = ?", "a"),
            ("SELECT 1", ""), ("", ""), ("?", ""), ("REPLACE(a, ?)", "a"), ("-- ?", ""), ("SELECT 1 /* ?", ""), ("SELECT 1.5e3 = ?, 0x1F = ?", " "),
        ] {
            assert_eq!(told(sql), columns, "{sql}");
        }
    }

    #[test]
    fn nothing_is_said_of_what_cant_be_read() {
        let unsure = Belongs { secret: false, unsure: true };
        for sql in [
            // Words and brackets where they can't be, texts without an end
            "SELECT CASE a ? THEN 1 SELECT ? ; ELSE 3 END", "SELECT CASE a WHEN 1 THEN ? SELECT ? END", "SELECT CASE a WHEN ? THEN 1 FROM t", "SELECT 1 WHERE a = ?) OR b = ?", "SELECT 1 WHERE a = (? ; b = ?",
            "INSERT INTO t (a, b) VALUES (?, ?", "INSERT INTO t (a, b) VALUES (? ; ?)", "SELECT (CASE WHEN a = ?) FROM t", ")) ] END , ? (", "SELECT 1 # it's\n WHERE a = ?", "UPDATE t SET b = \"x, a = ?", "UPDATE t SET `b = 1, a = ?",
            "UPDATE t SET [b = 1, a = ?", "SELECT 'a' || ?300000000", "SELECT ?0", "SELECT ?99999999999999999999999",
        ] {
            assert_eq!(read(sql), None, "{sql}");
            assert_eq!(belongs(sql, 2), [unsure; 2], "{sql}");
        }
        // Another number of values than places
        assert_eq!(belongs("SELECT 1 WHERE a = ?", 3), [unsure; 3]);
        assert_eq!(belongs("SELECT 1 WHERE a = ? AND secret = ?", 2), [Belongs::default(), Belongs { secret: true, unsure: false }]);
        assert_eq!(belongs("INSERT INTO t VALUES (?)", 1), [unsure]);
        assert_eq!(belongs("SELECT 1 WHERE a = ?2", 2), [unsure, Belongs::default()], "a number that is left out");
        let many = |n: usize, of: &str| (1..=n).map(|i| of.replace('#', &i.to_string())).collect::<Vec<_>>();
        assert_eq!(told(&format!("SELECT 1 WHERE {} = ?", many(60, "c#").join(" || "))), format!("{}+?", many(50, "c#").join("+")));
        assert_eq!(told(&format!("SELECT {} WHERE k = ?", many(60, "c# AS k").join(", "))), format!("k+{}+?", many(49, "c#").join("+")));
        assert_eq!(told(&format!("SELECT '{}' || ?", "secret".repeat(40))), "", "a long text isn't a key");
        assert_eq!(told(&format!("UPDATE t SET a = '{}', secret = ?", "it''s ".repeat(30_000))), "secret");
        assert_eq!(read(&format!("UPDATE t SET a = '{}', secret = ?", "x".repeat(LONGEST))), None, "too long");
        assert_eq!(read(&format!("SELECT {}?{}", "(".repeat(600), ")".repeat(600))), None, "too deep");
    }

    /// A request waits for these.
    #[test]
    fn any_statement_is_read_soon() {
        let values = format!("INSERT INTO t (a, secret) VALUES {}", vec!["(?,?)"; 16_383].join(","));
        let found = belongs(&values, 32_766);
        assert!(found.len() == 32_766 && found.iter().enumerate().all(|(i, b)| *b == Belongs { secret: i % 2 == 1, unsure: false }));
        let columns = (1..=20_000).map(|i| format!("b{i}=?")).collect::<Vec<_>>().join(",");
        let deep = "a = (".repeat(490);
        let mut all: Vec<String> = [
            "(", "CASE ", "[x", "? ", "? a ", ":a", "INSERT(", "INSERT(a ", "REPLACE(a,", "INSERT INTO t OUTPUT a ", "$a ", "(?)", "a=?1 OR ", "VALUES (", "VALUES (?),", "(VALUES (?)) AS s (a) ", "CASE a WHEN ? END ", "\"\"", "''", "/*", "-", "WITH ", "é",
        ].iter().map(|part| part.repeat(190_000 / part.len())).collect();
        all.extend([
            format!("INSERT INTO t (a, b) SELECT 1, 2 {}", "UNION SELECT ?, ? ".repeat(10_000)), format!("{deep}{}", "?,".repeat(90_000)), format!("{}{}", "? ".repeat(40_000), "b".repeat(100_000)), format!("{deep}{columns}"),
            (1..=20_000).map(|i| format!("SELECT a{i} AS b, ?")).collect::<Vec<_>>().join(" "),
        ]);
        for sql in all {
            let start = std::time::Instant::now();
            belongs(&sql, sql.matches('?').count());
            // (a debug build on a busy computer, or one that counts what runs)
            assert!(start.elapsed().as_secs_f64() < 5.0, "{} took {:?}", crate::dev::mask::cut(&sql, 40), start.elapsed());
        }
    }
}
