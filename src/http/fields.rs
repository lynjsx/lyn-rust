//! The fields of a JSON body, as the pages of Studio and the Admin Console send them. One of another type is refused by
//! its name: a list isn't text, and nothing is switched on by what isn't `true`.

use crate::http::Request;
use crate::json::Json;

pub(crate) struct Fields(Json);

/// Why a body isn't taken: the status, and the text.
#[derive(Debug, PartialEq)]
pub(crate) struct Wrong(pub u16, pub String);

fn wrong(name: &str, must: &str) -> Wrong {
    Wrong(422, format!("\"{}\" must {}", name, must))
}

impl Fields {
    /// An empty body has no fields. Anything else than an object is a 400.
    pub fn of(req: &Request) -> Result<Self, Wrong> {
        if req.body.iter().all(u8::is_ascii_whitespace) {
            return Ok(Self(Json::object()));
        }
        req.json().ok().filter(|j| j.as_object().is_some()).map(Self).ok_or_else(|| Wrong(400, "Send a JSON object".into()))
    }

    fn get(&self, name: &str) -> Option<&Json> {
        self.0.get(name).filter(|v| !v.is_null())
    }

    /// The field as it was sent.
    pub fn sent(&self, name: &str) -> Json {
        self.0.get(name).cloned().unwrap_or(Json::Null)
    }

    /// Text (or a number, as text), as it was sent; empty without one.
    pub fn raw(&self, name: &str) -> Result<String, Wrong> {
        match self.get(name) {
            None => Ok(String::new()),
            Some(v @ (Json::Str(_) | Json::Int(_) | Json::Float(_))) => Ok(v.to_string_value()),
            _ => Err(wrong(name, "be text")),
        }
    }

    /// The same, without spaces around it.
    pub fn text(&self, name: &str) -> Result<String, Wrong> {
        self.raw(name).map(|t| t.trim().to_string())
    }

    /// An id, which is compared as text: `7` and `"7"` are the same one, `"7x"` is another. `None` without one.
    pub fn id(&self, name: &str) -> Result<Option<String>, Wrong> {
        match self.get(name) {
            Some(Json::Float(_)) => Err(wrong(name, "be an id: a whole number or text")),
            _ => self.raw(name).map_err(|_| wrong(name, "be an id: a whole number or text")).map(|t| Some(t).filter(|t| !t.trim().is_empty())),
        }
    }

    /// The id of a row whose ids count up from 1. `None` without one, and for 0.
    pub fn row(&self, name: &str) -> Result<Option<i64>, Wrong> {
        self.id(name)?.map_or(Ok(None), |t| row_id(&t, name))
    }

    /// A whole number, brought between `least` and `most`.
    pub fn number(&self, name: &str, or: i64, least: i64, most: i64) -> Result<i64, Wrong> {
        self.id(name).ok().and_then(|t| t.map_or(Some(or), |t| t.trim().parse().ok())).map(|n| n.clamp(least, most)).ok_or_else(|| wrong(name, "be a whole number"))
    }

    pub fn flag(&self, name: &str) -> Result<bool, Wrong> {
        match self.get(name) {
            Some(Json::Bool(b)) => Ok(*b),
            Some(Json::Int(1)) => Ok(true),
            None | Some(Json::Int(0)) => Ok(false),
            Some(Json::Str(s)) if matches!(s.as_str(), "" | "0" | "1") => Ok(s == "1"),
            _ => Err(wrong(name, "be true or false")),
        }
    }

    /// An object of the app's own, as it is; an empty one without it.
    pub fn object(&self, name: &str) -> Result<Json, Wrong> {
        match self.get(name) {
            None => Ok(Json::object()),
            Some(v) if v.as_object().is_some() => Ok(v.clone()),
            // (PHP's empty map)
            Some(Json::Array(a)) if a.is_empty() => Ok(Json::object()),
            _ => Err(wrong(name, "be an object")),
        }
    }

    /// The texts of a list, whole numbers as text too, without the empty ones.
    pub fn texts(&self, name: &str) -> Result<Vec<String>, Wrong> {
        let Some(list) = self.get(name) else { return Ok(Vec::new()) };
        let list = list.as_array().ok_or_else(|| wrong(name, "be a list"))?;
        let texts = list.iter().map(|v| match v {
            Json::Str(_) | Json::Int(_) => Ok(v.to_string_value().trim().to_string()),
            _ => Err(wrong(name, "hold only texts and whole numbers")),
        });
        texts.filter(|t| t.as_ref() != Ok(&String::new())).collect()
    }

    pub fn rows(&self, name: &str) -> Result<Vec<i64>, Wrong> {
        self.texts(name)?.iter().map(|t| row_id(t, name)?.ok_or_else(|| wrong(name, "hold ids"))).collect()
    }
}

/// The id of a row, sent as text.
pub(crate) fn row_id(text: &str, name: &str) -> Result<Option<i64>, Wrong> {
    match text.trim().parse::<i64>() {
        Ok(0) => Ok(None),
        Ok(n) if n > 0 => Ok(Some(n)),
        _ => Err(wrong(name, "be a whole number, 1 or more")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(body: &str) -> Result<Fields, Wrong> {
        let mut r = Request::new("POST", "/");
        r.body = body.as_bytes().to_vec();
        Fields::of(&r)
    }

    #[test]
    fn only_an_object_has_fields() {
        for body in ["{", "nope", "{\"a\":1,}", "\u{0}", "[]", "[1]", "null", "7", "\"text\"", "true"] {
            assert_eq!(of(body).err(), Some(Wrong(400, "Send a JSON object".into())), "{body:?}");
        }
        for body in ["", " \r\n\t", "{}"] {
            let f = of(body).unwrap_or_else(|e| panic!("{body:?} {}", e.1));
            assert_eq!((f.raw("a").unwrap().as_str(), f.id("a").unwrap(), f.row("a").unwrap(), f.flag("a").unwrap(), f.texts("a").unwrap().len(), f.number("a", 25, 1, 100).unwrap()), ("", None, None, false, 0, 25));
        }
    }

    #[test]
    fn a_field_is_what_it_is_asked_for_or_refused() {
        let f = of(r#"{"t":" é🫖 ","n":7,"x":1.5,"big":99999999999999999999,"min":-3,"yes":true,"one":1,"one2":"1","no":false,"zero":0,"zero2":"0","empty":"","none":null,"list":["a "," ",7],"ids":["5",6],"obj":{"a":1},"true":"true","word":"7x"}"#).unwrap();
        let why = |r: Result<String, Wrong>| r.map_err(|e| (e.0, e.1)).unwrap_err();
        assert_eq!((f.raw("t"), f.text("t"), f.text("n"), f.text("x"), f.text("none")), (Ok(" é🫖 ".into()), Ok("é🫖".into()), Ok("7".into()), Ok("1.5".into()), Ok("".into())));
        for name in ["yes", "list", "obj"] {
            assert_eq!(why(f.text(name)), (422, format!("\"{name}\" must be text")));
            assert_eq!(why(f.id(name).map(|_| "".into())), (422, format!("\"{name}\" must be an id: a whole number or text")));
        }
        assert_eq!((f.id("n").unwrap().as_deref(), f.id("word").unwrap().as_deref(), f.id("empty").unwrap(), f.id("big").is_err()), (Some("7"), Some("7x"), None, true));
        assert_eq!((f.row("n"), f.row("one2"), f.row("zero"), f.row("none")), (Ok(Some(7)), Ok(Some(1)), Ok(None), Ok(None)));
        assert!(["word", "min", "x", "t", "obj"].iter().all(|n| f.row(n).is_err()));
        assert_eq!((f.number("n", 1, 1, 5), f.number("min", 1, 1, 5), f.number("one2", 9, 0, 5)), (Ok(5), Ok(1), Ok(1)));
        assert!(["word", "x", "list", "yes"].iter().all(|n| f.number(n, 1, 1, 5).unwrap_err().1.ends_with("must be a whole number")));
        for (name, on) in [("yes", true), ("one", true), ("one2", true), ("no", false), ("zero", false), ("zero2", false), ("empty", false), ("none", false), ("missing", false)] {
            assert_eq!(f.flag(name), Ok(on), "{name}");
        }
        assert!(["true", "n", "min", "x", "list", "obj", "t"].iter().all(|n| f.flag(n).is_err()), "nothing is switched on by its type");
        assert_eq!((f.texts("list"), f.rows("ids")), (Ok(vec!["a".into(), "7".into()]), Ok(vec![5, 6])));
        assert_eq!((f.texts("obj").unwrap_err().1, f.rows("list").unwrap_err().1), ("\"obj\" must be a list".into(), "\"list\" must be a whole number, 1 or more".into()));
        let odd = of(r#"{"a":[[1]],"b":[null],"c":[true],"d":[1.5],"e":[0]}"#).unwrap();
        assert!(["a", "b", "c", "d"].iter().all(|n| odd.texts(n).unwrap_err().1.contains("hold only texts")) && odd.rows("e").is_err());
    }
}
