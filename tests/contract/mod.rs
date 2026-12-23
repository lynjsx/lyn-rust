//! Compares an answer of Studio or the Admin Console with the contract of all Lyn ports (`shapes.txt`): names and types.
use lyn::Json;

#[derive(Debug, Clone)]
enum Shape {
    Any,
    Text,
    Number,
    Bool,
    True,
    Null,
    Is(String),
    List(Box<Shape>),
    /// The fields, whether each may be missing, and what fields of any other name have
    Object(Vec<(String, bool, Shape)>, Option<Box<Shape>>),
    Either(Vec<Shape>),
}

/// The names, texts and signs of `shapes.txt`, without its comments.
fn words() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in include_str!("shapes.txt").lines().filter(|l| !l.starts_with('#')) {
        let mut rest = line.trim_start();
        while let Some(first) = rest.chars().next() {
            let end = match first {
                '"' => rest[1..].find('"').unwrap() + 2,
                '<' => rest.find('>').unwrap() + 1,
                c if c.is_alphanumeric() => rest.find(|c: char| !(c.is_alphanumeric() || "_/".contains(c))).unwrap_or(rest.len()),
                c => c.len_utf8(),
            };
            out.push(rest[..end].to_string());
            rest = rest[end..].trim_start();
        }
    }
    out
}

struct Reader<'a> {
    words: &'a [String],
    at: usize,
}

impl Reader<'_> {
    fn next(&mut self) -> &str {
        self.at += 1;
        &self.words[self.at - 1]
    }

    fn take(&mut self, word: &str) -> bool {
        let there = self.words.get(self.at).is_some_and(|w| w == word);
        self.at += there as usize;
        there
    }

    fn shape(&mut self) -> Shape {
        let mut all = vec![self.one()];
        while self.take("|") {
            all.push(self.one());
        }
        if all.len() == 1 { all.remove(0) } else { Shape::Either(all) }
    }

    fn one(&mut self) -> Shape {
        match self.next() {
            "any" => Shape::Any,
            "string" => Shape::Text,
            "number" => Shape::Number,
            "bool" => Shape::Bool,
            "true" => Shape::True,
            "null" => Shape::Null,
            "[" => {
                let of = self.shape();
                assert!(self.take("]"));
                Shape::List(Box::new(of))
            }
            "{" => {
                let (mut fields, mut others) = (Vec::new(), None);
                while !self.take("}") {
                    let name = self.next().to_string();
                    let optional = self.take("?");
                    assert!(self.take(":"), "after {name}");
                    let of = self.shape();
                    if name.starts_with('<') { others = Some(Box::new(of)) } else { fields.push((name, optional, of)) }
                    self.take(",");
                }
                Shape::Object(fields, others)
            }
            w if w.starts_with('"') => Shape::Is(w.trim_matches('"').to_string()),
            w => panic!("what is {w}?"),
        }
    }
}

fn wrong(v: &Json, shape: &Shape, at: &str) -> Option<String> {
    let fits = match (shape, v) {
        (Shape::Any, _) | (Shape::Text, Json::Str(_)) | (Shape::Bool, Json::Bool(_)) | (Shape::True, Json::Bool(true)) | (Shape::Null, Json::Null) => true,
        // (JavaScript would round one past 2^53: those are texts)
        (Shape::Number, Json::Int(n)) => n.unsigned_abs() <= 1 << 53,
        (Shape::Number, Json::Float(n)) => n.is_finite(),
        (Shape::Is(text), Json::Str(s)) => s == text,
        (Shape::List(of), Json::Array(all)) => return all.iter().enumerate().find_map(|(i, v)| wrong(v, of, &format!("{at}[{i}]"))),
        (Shape::Object(fields, others), Json::Object(all)) => {
            let missing = fields.iter().find(|f| !f.1 && !all.iter().any(|(k, _)| *k == f.0)).map(|f| format!("{at} has no {}", f.0));
            return missing.or_else(|| {
                all.iter().find_map(|(k, v)| {
                    let at = format!("{at}.{k}");
                    match (fields.iter().find(|f| f.0 == *k), others) {
                        (Some(f), _) => wrong(v, &f.2, &at),
                        (None, Some(of)) => wrong(v, of, &at),
                        (None, None) => Some(format!("{at} isn't in the contract")),
                    }
                })
            });
        }
        (Shape::Either(all), _) => {
            let why: Vec<String> = all.iter().filter_map(|s| wrong(v, s, at)).collect();
            // (the one that says most: of the shape that it is almost)
            return if why.len() == all.len() { why.into_iter().max_by_key(String::len) } else { None };
        }
        _ => false,
    };
    (!fits).then(|| format!("{at} is {}, not {shape:?}", v.to_json_string().chars().take(200).collect::<String>()))
}

/// The answer of an action is what the contract says.
#[track_caller]
pub fn check(action: &str, answer: &Json) {
    let words = words();
    let start = words.windows(2).position(|w| w[0] == action && w[1] == "=").unwrap_or_else(|| panic!("the contract has no {action}"));
    let shape = Reader { words: &words, at: start + 2 }.shape();
    if let Some(why) = wrong(answer, &shape, action) {
        panic!("{why}\n{}", answer.to_json_string());
    }
}

/// The names of all actions.
pub fn actions() -> Vec<String> {
    words().windows(2).filter(|w| w[1] == "=").map(|w| w[0].clone()).collect()
}

#[test]
fn an_answer_that_is_almost_right_is_wrong() {
    assert!(actions().len() == 52 && actions().contains(&"queue/work".to_string()));
    let is = |action: &'static str, text: &str| {
        let v = Json::parse(text).unwrap();
        std::panic::catch_unwind(move || check(action, &v)).map_err(|e| e.downcast_ref::<String>().unwrap().lines().next().unwrap().to_string())
    };
    assert_eq!(is("cache/forget", r#"{"ok":true}"#), Ok(()));
    assert_eq!(is("profiler/clear", r#"{"ok":false}"#).unwrap_err(), "profiler/clear.ok is false, not True");
    assert_eq!(is("cache/forget", "{}").unwrap_err(), "cache/forget has no ok");
    assert_eq!(is("cache/forget", r#"{"ok":true,"more":1}"#).unwrap_err(), "cache/forget.more isn't in the contract");
    assert!(is("cache", r#"{"store":"x","listed":true,"entries":[{"key":"a","bytes":"5","expiresAt":null}],"now":1,"error":null}"#).unwrap_err().starts_with("cache.entries[0].bytes is \"5\""));
    assert!(is("db/query", r#"{"type":"statement","affected":9007199254740993,"durationMs":0.5}"#).unwrap_err().contains("affected"));
    assert_eq!(is("db/query", r#"{"type":"select","rows":[{"n":"9007199254740993"}],"count":1,"durationMs":0.5}"#), Ok(()));
}
