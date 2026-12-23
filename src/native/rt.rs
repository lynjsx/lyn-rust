//! What the Rust that `lynrs` writes for an app calls (`lyn::rt`), and what the app's own code has at hand without a
//! `use` (`lyn::rt::prelude`).

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::panic::Location;
use std::rc::Rc;

use crate::auth::permissions::Permissions;
use crate::core::{Attr, AttrValue, Node};
use crate::http::{Request, Response, RpcError};
use crate::json::Json;
use crate::native::place::{self, Place};

#[path = "serve.rs"]
pub mod serve;

pub mod prelude {
    pub use super::{
        context, cx, filter, is_allowed, len, live, map, max, min, number_format, parse_float, parse_int, publish, state,
        ucfirst, url_encode, FromJson, Page, ToJson,
    };
    pub use crate::core::Node;
    pub use crate::http::request::UploadedFile;
    pub use crate::http::{Request, Response, RpcError};
    pub use crate::json::Json;
}

// --- JSON ---------------------------------------------------------------------------------------------------------------

/// A value that can be sent to the browser. Structs and enums of `.lynrs` files have it when all their fields do.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be sent to the browser",
    label = "the browser reads this, and it has no JSON form",
    note = "structs of the project's source files have one when all their fields do: numbers, bool, String, Option, Vec, maps, Json and other such structs"
)]
pub trait ToJson {
    fn to_json(&self) -> Json;
}

/// A value that can be read from what a browser sends.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be read from what a browser sends",
    note = "use numbers, bool, String, Option, Vec, Json, or a struct of a source file made of these"
)]
pub trait FromJson: Sized {
    fn from_json(v: &Json) -> Result<Self, String>;
}

pub fn to_json<T: ToJson + ?Sized>(v: &T) -> Json {
    v.to_json()
}

macro_rules! whole {
    ($($t:ty),*) => {$(
        impl ToJson for $t {
            fn to_json(&self) -> Json {
                match i64::try_from(*self) {
                    Ok(n) => Json::Int(n),
                    Err(_) => Json::Float(*self as f64),
                }
            }
        }
        impl FromJson for $t {
            fn from_json(v: &Json) -> Result<Self, String> {
                let n = match v {
                    Json::Int(n) => *n as i128,
                    Json::Float(f) if f.fract() == 0.0 && f.abs() < 1.7e19 => *f as i128,
                    _ => return Err("must be a whole number".into()),
                };
                <$t>::try_from(n).map_err(|_| "is a number out of range".to_string())
            }
        }
        impl ToNode for $t {
            fn to_node(&self) -> Node { Node::Text(self.to_string()) }
        }
        impl ToAttr for $t {
            fn to_attr(&self) -> AttrValue { AttrValue::Str(self.to_string()) }
        }
    )*};
}
whole!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

macro_rules! float {
    ($($t:ty),*) => {$(
        impl ToJson for $t {
            fn to_json(&self) -> Json { if self.is_finite() { Json::Float(*self as f64) } else { Json::Null } }
        }
        impl FromJson for $t {
            fn from_json(v: &Json) -> Result<Self, String> { v.as_f64().map(|f| f as $t).ok_or_else(|| "must be a number".into()) }
        }
        impl ToNode for $t {
            fn to_node(&self) -> Node { Node::Text(self.to_string()) }
        }
        impl ToAttr for $t {
            fn to_attr(&self) -> AttrValue { AttrValue::Str(self.to_string()) }
        }
    )*};
}
float!(f32, f64);

impl ToJson for bool {
    fn to_json(&self) -> Json {
        Json::Bool(*self)
    }
}
impl FromJson for bool {
    fn from_json(v: &Json) -> Result<Self, String> {
        match v {
            Json::Bool(b) => Ok(*b),
            // (a bool of a database)
            Json::Int(n @ (0 | 1)) => Ok(*n == 1),
            _ => Err("must be true or false".into()),
        }
    }
}
impl ToJson for str {
    fn to_json(&self) -> Json {
        Json::from(self)
    }
}
impl ToJson for String {
    fn to_json(&self) -> Json {
        Json::from(self.as_str())
    }
}
impl FromJson for String {
    fn from_json(v: &Json) -> Result<Self, String> {
        v.as_str().map(str::to_string).ok_or_else(|| "must be a string".into())
    }
}
impl ToJson for char {
    fn to_json(&self) -> Json {
        Json::from(self.to_string())
    }
}
impl FromJson for char {
    fn from_json(v: &Json) -> Result<Self, String> {
        let mut c = v.as_str().unwrap_or("").chars();
        match (c.next(), c.next()) {
            (Some(c), None) => Ok(c),
            _ => Err("must be one character".into()),
        }
    }
}
impl ToJson for Json {
    fn to_json(&self) -> Json {
        self.clone()
    }
}
impl FromJson for Json {
    fn from_json(v: &Json) -> Result<Self, String> {
        Ok(v.clone())
    }
}
impl ToJson for () {
    fn to_json(&self) -> Json {
        Json::Null
    }
}
impl<T: ToJson + ?Sized> ToJson for &T {
    fn to_json(&self) -> Json {
        (**self).to_json()
    }
}
impl<T: ToJson + ?Sized> ToJson for &mut T {
    fn to_json(&self) -> Json {
        (**self).to_json()
    }
}
impl<T: ToJson + ?Sized> ToJson for Box<T> {
    fn to_json(&self) -> Json {
        (**self).to_json()
    }
}
impl<T: FromJson> FromJson for Box<T> {
    fn from_json(v: &Json) -> Result<Self, String> {
        T::from_json(v).map(Box::new)
    }
}
impl<T: ToJson + ?Sized> ToJson for std::rc::Rc<T> {
    fn to_json(&self) -> Json {
        (**self).to_json()
    }
}
impl<T: ToJson + ?Sized> ToJson for std::sync::Arc<T> {
    fn to_json(&self) -> Json {
        (**self).to_json()
    }
}
impl<T: ToJson + ToOwned + ?Sized> ToJson for std::borrow::Cow<'_, T> {
    fn to_json(&self) -> Json {
        (**self).to_json()
    }
}
impl<T: ToJson> ToJson for Option<T> {
    fn to_json(&self) -> Json {
        self.as_ref().map_or(Json::Null, ToJson::to_json)
    }
}
impl<T: FromJson> FromJson for Option<T> {
    fn from_json(v: &Json) -> Result<Self, String> {
        if v.is_null() { Ok(None) } else { T::from_json(v).map(Some) }
    }
}
impl<T: ToJson> ToJson for [T] {
    fn to_json(&self) -> Json {
        Json::Array(self.iter().map(ToJson::to_json).collect())
    }
}
impl<T: ToJson, const N: usize> ToJson for [T; N] {
    fn to_json(&self) -> Json {
        self.as_slice().to_json()
    }
}
impl<T: ToJson> ToJson for Vec<T> {
    fn to_json(&self) -> Json {
        self.as_slice().to_json()
    }
}
impl<T: FromJson> FromJson for Vec<T> {
    fn from_json(v: &Json) -> Result<Self, String> {
        let list = v.as_array().ok_or("must be a list")?;
        list.iter().enumerate().map(|(i, x)| T::from_json(x).map_err(|e| format!("item {} {}", i + 1, e))).collect()
    }
}
macro_rules! tuple {
    ($($t:ident $i:tt),*; $n:expr) => {
        impl<$($t: ToJson),*> ToJson for ($($t,)*) {
            fn to_json(&self) -> Json { Json::Array(vec![$(self.$i.to_json()),*]) }
        }
        impl<$($t: FromJson),*> FromJson for ($($t,)*) {
            fn from_json(v: &Json) -> Result<Self, String> {
                match v.as_array() {
                    Some(a) if a.len() == $n => Ok(($($t::from_json(&a[$i])?,)*)),
                    _ => Err(format!("must be a list of {}", $n)),
                }
            }
        }
    };
}
tuple!(A 0, B 1; 2);
tuple!(A 0, B 1, C 2; 3);
impl<V: ToJson> ToJson for BTreeMap<String, V> {
    fn to_json(&self) -> Json {
        Json::from_pairs(self.iter().map(|(k, v)| (k.clone(), v.to_json())))
    }
}
impl<V: FromJson> FromJson for BTreeMap<String, V> {
    fn from_json(v: &Json) -> Result<Self, String> {
        let pairs = v.as_object().ok_or("must be an object")?;
        pairs.iter().map(|(k, x)| V::from_json(x).map(|x| (k.clone(), x)).map_err(|e| format!("{} {}", k, e))).collect()
    }
}
impl<V: ToJson> ToJson for HashMap<String, V> {
    fn to_json(&self) -> Json {
        // (in one order, so the same page is the same text)
        let sorted: BTreeMap<&String, &V> = self.iter().collect();
        Json::from_pairs(sorted.into_iter().map(|(k, v)| (k.clone(), v.to_json())))
    }
}
impl<V: FromJson> FromJson for HashMap<String, V> {
    fn from_json(v: &Json) -> Result<Self, String> {
        BTreeMap::<String, V>::from_json(v).map(|m| m.into_iter().collect())
    }
}

/// The parts of a value that browser code reads. `what`: `*` for all of it, or its fields: `name*,tags()` is all of
/// `name`, and that `tags` is there (of a list: how many). A list's items are like the list.
pub fn pick(v: Json, what: &str) -> Json {
    fn fields(what: &str) -> Vec<(&str, &str)> {
        let b = what.as_bytes();
        let (mut out, mut i) = (Vec::new(), 0);
        while i < b.len() {
            let start = i;
            while b[i] != b'*' && b[i] != b'(' {
                i += 1;
            }
            let name = &what[start..i];
            if b[i] == b'*' {
                out.push((name, "*"));
                i += 1;
            } else {
                let (from, mut depth) = (i + 1, 0);
                loop {
                    match b[i] {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                    if depth == 0 {
                        break;
                    }
                }
                out.push((name, &what[from..i - 1]));
            }
            i += 1; // ,
        }
        out
    }
    if what == "*" {
        return v;
    }
    match v {
        Json::Array(a) => Json::Array(a.into_iter().map(|x| pick(x, what)).collect()),
        Json::Object(o) => {
            let want = fields(what);
            Json::Object(o.into_iter().filter_map(|(n, x)| want.iter().find(|w| w.0 == n).map(|w| (n, pick(x, w.1)))).collect())
        }
        Json::Null => Json::Null,
        // Something that is there, and not read
        _ => Json::Bool(true),
    }
}

pub fn object(fields: Vec<(&str, Json)>) -> Json {
    Json::from_pairs(fields)
}

pub fn expect_object(v: &Json) -> Result<(), String> {
    if v.as_object().is_some() { Ok(()) } else { Err("must be an object".into()) }
}

pub fn field<T: FromJson>(v: &Json, name: &str) -> Result<T, String> {
    T::from_json(v.get(name).unwrap_or(&Json::Null)).map_err(|e| format!("{} {}", name, e))
}

// --- markup -------------------------------------------------------------------------------------------------------------

/// A value that can stand between tags: `{value}`. Text is escaped; `true`, `false` and `None` show nothing.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be shown in markup",
    label = "this can't stand between tags",
    note = "strings, numbers, char, Option and Vec of these, and Node can: use one of its fields, or format!()"
)]
pub trait ToNode {
    fn to_node(&self) -> Node;
    fn into_node(self) -> Node
    where
        Self: Sized,
    {
        self.to_node()
    }
}

/// A value an attribute can have.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be the value of an attribute",
    note = "strings, numbers, bool, char and Option of these can"
)]
pub trait ToAttr {
    fn to_attr(&self) -> AttrValue;
}

impl ToNode for Node {
    fn to_node(&self) -> Node {
        self.clone()
    }
    fn into_node(self) -> Node {
        self
    }
}
impl ToNode for str {
    fn to_node(&self) -> Node {
        Node::Text(self.to_string())
    }
}
impl ToNode for String {
    fn to_node(&self) -> Node {
        Node::Text(self.clone())
    }
    fn into_node(self) -> Node {
        Node::Text(self)
    }
}
impl ToNode for char {
    fn to_node(&self) -> Node {
        Node::Text(self.to_string())
    }
}
impl ToNode for bool {
    fn to_node(&self) -> Node {
        Node::Empty
    }
}
impl ToNode for () {
    fn to_node(&self) -> Node {
        Node::Empty
    }
}
impl<T: ToNode + ?Sized> ToNode for &T {
    fn to_node(&self) -> Node {
        (**self).to_node()
    }
}
impl<T: ToNode + ?Sized> ToNode for Box<T> {
    fn to_node(&self) -> Node {
        (**self).to_node()
    }
}
impl<T: ToNode + ToOwned + ?Sized> ToNode for std::borrow::Cow<'_, T> {
    fn to_node(&self) -> Node {
        (**self).to_node()
    }
}
impl<T: ToNode> ToNode for Option<T> {
    fn to_node(&self) -> Node {
        self.as_ref().map_or(Node::Empty, ToNode::to_node)
    }
    fn into_node(self) -> Node {
        self.map_or(Node::Empty, ToNode::into_node)
    }
}
impl<T: ToNode> ToNode for [T] {
    fn to_node(&self) -> Node {
        Node::Fragment(self.iter().map(ToNode::to_node).collect())
    }
}
impl<T: ToNode, const N: usize> ToNode for [T; N] {
    fn to_node(&self) -> Node {
        self.as_slice().to_node()
    }
}
impl<T: ToNode> ToNode for Vec<T> {
    fn to_node(&self) -> Node {
        self.as_slice().to_node()
    }
    fn into_node(self) -> Node {
        Node::Fragment(self.into_iter().map(ToNode::into_node).collect())
    }
}
impl ToNode for Json {
    fn to_node(&self) -> Node {
        match self {
            Json::Int(n) => Node::Text(n.to_string()),
            Json::Float(f) => Node::Text(f.to_string()),
            Json::Str(s) => Node::Text(s.clone()),
            Json::Array(a) => a.to_node(),
            Json::Object(o) => Node::Fragment(o.iter().map(|(_, v)| v.to_node()).collect()),
            _ => Node::Empty,
        }
    }
}

impl ToAttr for str {
    fn to_attr(&self) -> AttrValue {
        AttrValue::Str(self.to_string())
    }
}
impl ToAttr for String {
    fn to_attr(&self) -> AttrValue {
        AttrValue::Str(self.clone())
    }
}
impl ToAttr for char {
    fn to_attr(&self) -> AttrValue {
        AttrValue::Str(self.to_string())
    }
}
impl ToAttr for bool {
    fn to_attr(&self) -> AttrValue {
        AttrValue::Bool(*self)
    }
}
impl<T: ToAttr + ?Sized> ToAttr for &T {
    fn to_attr(&self) -> AttrValue {
        (**self).to_attr()
    }
}
impl<T: ToAttr + ToOwned + ?Sized> ToAttr for std::borrow::Cow<'_, T> {
    fn to_attr(&self) -> AttrValue {
        (**self).to_attr()
    }
}
impl<T: ToAttr> ToAttr for Option<T> {
    fn to_attr(&self) -> AttrValue {
        self.as_ref().map_or(AttrValue::Null, ToAttr::to_attr)
    }
}
impl ToAttr for Json {
    fn to_attr(&self) -> AttrValue {
        match self {
            Json::Null => AttrValue::Null,
            Json::Bool(b) => AttrValue::Bool(*b),
            Json::Int(n) => AttrValue::Str(n.to_string()),
            Json::Float(f) => AttrValue::Str(f.to_string()),
            Json::Str(s) => AttrValue::Str(s.clone()),
            // class={{ "on": open }}: the names whose value is true
            Json::Object(o) => AttrValue::Str(o.iter().filter(|(_, v)| shown(v)).map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(" ")),
            Json::Array(a) => AttrValue::Str(a.iter().filter_map(Json::as_str).collect::<Vec<_>>().join(" ")),
        }
    }
}

fn shown(v: &Json) -> bool {
    !matches!(v, Json::Null | Json::Bool(false)) && v.as_str() != Some("") && v.as_i64() != Some(0)
}

pub fn el(tag: &str, attrs: Vec<Attr>, children: Vec<Node>) -> Node {
    Node::el(tag, attrs, children)
}
pub fn fragment(children: Vec<Node>) -> Node {
    Node::Fragment(children)
}
pub fn text(s: &str) -> Node {
    Node::Text(s.to_string())
}
pub fn nothing() -> Node {
    Node::Empty
}
pub fn node<T: ToNode>(v: T) -> Node {
    v.into_node()
}
pub fn nodes<I: IntoIterator>(list: I) -> Node
where
    I::Item: ToNode,
{
    Node::Fragment(list.into_iter().map(ToNode::into_node).collect())
}
pub fn attr_str(name: &str, v: &str) -> Attr {
    Attr::str(name, v)
}
pub fn attr<T: ToAttr + ?Sized>(name: &str, v: &T) -> Attr {
    Attr { name: name.to_string(), value: v.to_attr() }
}

/// `style={{ "width": w }}` as CSS.
pub fn css(v: Json) -> String {
    let word = |v: &Json| match v.to_attr() {
        AttrValue::Str(s) => crate::core::css_escape(&s),
        AttrValue::Bool(true) => "1".into(),
        _ => String::new(),
    };
    let pairs = v.as_object().unwrap_or(&[]);
    pairs.iter().filter(|(_, v)| !matches!(v, Json::Null | Json::Bool(false))).map(|(k, v)| format!("{}:{}", crate::core::css_escape(k), word(v))).collect::<Vec<_>>().join(";")
}

/// A text the browser writes again: its marker, the text, and an end when more text follows (the browser's parser would
/// make one text of both).
pub fn text_slot(id: usize, last: bool, v: Node) -> Node {
    let mut all = vec![Node::Comment(format!("pe:t:{}", id)), v];
    if !last {
        all.push(Node::Comment("/".into()));
    }
    Node::Fragment(all)
}

/// Markup the browser renders again.
pub fn block(id: usize, v: Node) -> Node {
    Node::Fragment(vec![Node::Comment(format!("pe:b:{}", id)), v, Node::Comment(format!("/pe:b:{}", id))])
}

/// Markup with `permission="key"`.
pub fn allowed(key: &str, f: impl FnOnce() -> Node) -> Node {
    if is_allowed(key) { f() } else { Node::Empty }
}

pub fn s<T: AsRef<str> + ?Sized>(v: &T) -> &str {
    v.as_ref()
}
pub fn string<T: AsRef<str> + ?Sized>(v: &T) -> String {
    v.as_ref().to_string()
}

// --- islands ------------------------------------------------------------------------------------------------------------

/// The browser's side of a component.
pub struct Comp {
    pub name: &'static str,
    pub js: &'static str,
    pub helpers: &'static [&'static str],
    /// 1: blocks, 2: context, 4: server functions, 8: live, 16: call
    pub features: u8,
    /// The conditions its JavaScript reads
    pub asks: &'static [usize],
    /// Marks what the page needs, from the server's answers
    pub send: fn(&Island),
}

#[derive(Default)]
struct Sent {
    values: Vec<usize>,
    states: Vec<&'static str>,
    lives: Vec<&'static str>,
}

/// A component while the server renders it: the answers and values the browser may need.
pub struct Island {
    comp: &'static Comp,
    conds: RefCell<BTreeMap<usize, bool>>,
    failed: RefCell<BTreeSet<usize>>,
    values: RefCell<BTreeMap<usize, Option<Json>>>,
    states: RefCell<Vec<(&'static str, Json)>>,
    lives: RefCell<BTreeMap<&'static str, Json>>,
    sent: RefCell<Sent>,
}

/// The bit of `Comp::features` for a component with a value of `live()`.
pub(crate) const LIVE: u8 = 8;

/// After which event the page wants to hear of its live values. It is the newest one before the first component that has any
/// runs, for all of them: what happens while they are read comes after it, and is told.
fn live_from() -> u64 {
    let known = HERE.with(|h| h.borrow().live_from);
    known.unwrap_or_else(|| {
        let n = serve::hub().map_or(0, |hub| hub.newest_for_page());
        HERE.with(|h| h.borrow_mut().live_from = Some(n));
        n
    })
}

impl Island {
    /// (The first thing that a component does.)
    pub fn new(comp: &'static Comp) -> Self {
        if comp.features & LIVE != 0 {
            live_from();
        }
        Self {
            comp,
            conds: RefCell::default(),
            failed: RefCell::default(),
            values: RefCell::default(),
            states: RefCell::default(),
            lives: RefCell::default(),
            sent: RefCell::default(),
        }
    }

    /// Asks a condition, once.
    pub fn cond(&self, k: usize, f: impl FnOnce() -> bool) {
        if !self.conds.borrow().contains_key(&k) {
            let v = f();
            self.conds.borrow_mut().insert(k, v);
        }
    }

    /// A condition the component may never come to: what is behind one that panics is left out.
    pub fn try_cond(&self, k: usize, f: impl FnOnce() -> bool) {
        if !self.conds.borrow().contains_key(&k) {
            let v = place::ahead(f);
            if v.is_none() {
                self.failed.borrow_mut().insert(k);
            }
            self.conds.borrow_mut().insert(k, v.unwrap_or(false));
        }
    }

    /// The answer to a condition where the component asks it.
    pub fn at(&self, k: usize, f: impl FnOnce() -> bool) -> bool {
        if self.failed.borrow().contains(&k) {
            return f(); // (the component does come to it, so this is where it panics)
        }
        self.cond(k, f);
        self.conds.borrow()[&k]
    }

    pub fn is(&self, k: usize) -> bool {
        self.ite(k, || true, || false)
    }

    /// `yes` or `no`, by the answer. One that was never asked can't matter here.
    pub fn ite(&self, k: usize, yes: impl FnOnce() -> bool, no: impl FnOnce() -> bool) -> bool {
        let v = self.conds.borrow().get(&k).copied();
        match v {
            Some(true) => yes(),
            Some(false) => no(),
            None => {
                let (a, b) = (yes(), no());
                assert!(a == b, "<{}>: the server didn't ask condition {} before it was needed. Please report this", self.comp.name, k);
                a
            }
        }
    }

    pub fn value(&self, k: usize, f: impl FnOnce() -> Json) {
        if !self.values.borrow().contains_key(&k) {
            let v = f();
            self.values.borrow_mut().insert(k, Some(v));
        }
    }

    /// A value the component may never come to: one that panics is left out, and the browser says so if it needs it.
    pub fn try_value(&self, k: usize, f: impl FnOnce() -> Json) {
        if !self.values.borrow().contains_key(&k) {
            let v = place::ahead(f);
            self.values.borrow_mut().insert(k, v);
        }
    }

    pub fn state(&self, name: &'static str, f: impl FnOnce() -> Json) {
        self.states.borrow_mut().push((name, f()));
    }

    pub fn live(&self, name: &'static str, channel: &str, f: &str, args: Vec<Json>) {
        let v = object(vec![("channel", Json::from(channel)), ("rpc", Json::from(f)), ("args", Json::Array(args)), ("cursor", Json::Int(live_from() as i64))]);
        self.lives.borrow_mut().insert(name, v);
    }

    pub fn send_value(&self, k: usize) {
        self.sent.borrow_mut().values.push(k);
    }
    pub fn send_state(&self, name: &'static str) {
        self.sent.borrow_mut().states.push(name);
    }
    pub fn send_live(&self, name: &'static str) {
        self.sent.borrow_mut().lives.push(name);
    }

    /// The component's markup as an island, with what its browser code needs for this visitor.
    pub fn finish(&self, child: Node) -> Node {
        (self.comp.send)(self);
        let sent = self.sent.borrow();
        let mut props = Json::object();
        for k in self.comp.asks {
            if let Some(v) = self.conds.borrow().get(k) {
                props.insert(format!("c{}", k), Json::Bool(*v));
            }
        }
        for k in &sent.values {
            match self.values.borrow().get(k) {
                Some(Some(v)) => props.insert(format!("v{}", k), v.clone()),
                Some(None) => {}
                None => panic!("<{}>: the server didn't compute value {} before it was needed. Please report this", self.comp.name, k),
            }
        }
        let mut state = Json::object();
        for (name, v) in self.states.borrow().iter() {
            if sent.states.contains(name) {
                state.insert(*name, v.clone());
            }
        }
        let mut live = Json::object();
        for name in &sent.lives {
            if let Some(v) = self.lives.borrow().get(name) {
                live.insert(*name, v.clone());
            }
        }
        let id = HERE.with(|h| {
            let mut h = h.borrow_mut();
            h.ids += 1;
            if !h.islands.iter().any(|c| std::ptr::eq(*c, self.comp)) {
                h.islands.push(self.comp);
            }
            format!("{}{}", h.prefix, h.ids)
        });
        Node::Island {
            id,
            component: self.comp.name.to_string(),
            state,
            props,
            live: (!sent.lives.is_empty()).then_some(live),
            calls: None,
            child: Box::new(child),
        }
    }
}

// --- the page being rendered --------------------------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct Here {
    pub prefix: &'static str,
    ids: usize,
    pub islands: Vec<&'static Comp>,
    pub title: Option<String>,
    pub head: Vec<String>,
    pub redirect: Option<String>,
    pub path: String,
    pub query: BTreeMap<String, String>,
    pub grants: Grants,
    pub slot: Option<Node>,
    pub given: Option<Rc<Given>>,
    pub live_from: Option<u64>,
}

/// What the visitor of a page may do. The roles are asked when something of the page wants to know, once for all of it.
#[derive(Clone, Default)]
pub(crate) struct Grants(Option<Rc<(Permissions, String, OnceCell<Vec<String>>)>>);

impl Grants {
    pub fn of(roles: &Permissions, user: Option<&str>) -> Grants {
        Grants(user.map(|u| Rc::new((roles.clone(), u.to_string(), OnceCell::new()))))
    }
    pub fn list(&self) -> &[String] {
        self.0.as_deref().map_or(&[], |(roles, user, known)| known.get_or_init(|| roles.effective_permissions(user)))
    }
}

/// The contexts that the app's setup gives, for one request: each is asked once, so all components show the same.
pub(crate) struct Given {
    req: Request,
    known: RefCell<BTreeMap<String, Json>>,
}

impl Given {
    pub fn of(req: &Request) -> Option<Rc<Given>> {
        req.contexts.as_ref()?;
        Some(Rc::new(Given { req: req.clone(), known: RefCell::default() }))
    }
}

/// `let mut theme: String = context("theme");`: the first value is the one of the app's setup.
pub fn given_context<T: FromJson>(name: &str) -> T {
    let given = HERE.with(|h| h.borrow().given.clone());
    let Some((g, of)) = given.as_ref().and_then(|g| Some((g, g.req.contexts.as_ref()?.get(name)?))) else {
        panic!("context({0:?}) has no first value: give it one, context({0:?}, ...), or s.context({0:?}, |req| ...) in the app's setup", name);
    };
    if !of.0 {
        panic!("context({0:?}) is for the server only, as s.server_context({0:?}, ...) says: read it with req.context({0:?})", name);
    }
    let known = g.known.borrow().get(name).cloned();
    let v = known.unwrap_or_else(|| {
        let v = (of.1)(&g.req);
        crate::http::app::note_context(name, &v);
        g.known.borrow_mut().insert(name.to_string(), v.clone());
        v
    });
    T::from_json(&v).unwrap_or_else(|e| panic!("the context {:?} of the app's setup {}", name, e))
}

thread_local! {
    pub(crate) static HERE: RefCell<Here> = RefCell::default();
}

/// The page a component is part of: its title, what goes in its head, its address.
pub struct Page;

impl Page {
    pub fn title(t: impl Into<String>) {
        HERE.with(|h| h.borrow_mut().title = Some(t.into()));
    }
    /// More for the page's `<head>`: markup, `Page::head(<link rel="icon" href="/favicon.svg" />)`, or HTML as a string,
    /// which is trusted, so never put what someone typed in it.
    pub fn head(html: impl Into<Head>) {
        HERE.with(|h| h.borrow_mut().head.push(html.into().0));
    }
    /// Sends the visitor to another page of this site.
    pub fn redirect(to: impl Into<String>) {
        HERE.with(|h| h.borrow_mut().redirect = Some(to.into()));
    }
    pub fn path() -> String {
        HERE.with(|h| h.borrow().path.clone())
    }
    /// `?name=value` of the address, or `other`: a text, a number or a bool, as `other` is. What isn't one is `other` too.
    pub fn query<T, D: QueryOr<T>>(name: &str, other: D) -> T {
        HERE.with(|h| other.or(h.borrow().query.get(name).map(String::as_str)))
    }
}

/// What `Page::query` reads a value as, by what it gives when there is none.
#[diagnostic::on_unimplemented(message = "Page::query can't give a `{T}` when `{Self}` is the other value", note = "both are a text, a number or a bool")]
pub trait QueryOr<T> {
    fn or(self, v: Option<&str>) -> T;
}
impl QueryOr<String> for &str {
    fn or(self, v: Option<&str>) -> String {
        v.unwrap_or(self).to_string()
    }
}
impl QueryOr<String> for &String {
    fn or(self, v: Option<&str>) -> String {
        v.unwrap_or(self).to_string()
    }
}
impl QueryOr<String> for String {
    fn or(self, v: Option<&str>) -> String {
        v.map_or(self, str::to_string)
    }
}
impl QueryOr<bool> for bool {
    fn or(self, v: Option<&str>) -> bool {
        match v {
            Some("true" | "1") => true,
            Some("false" | "0") => false,
            _ => self,
        }
    }
}
// (the browser reads them by the same rules: see `query_js` in emit.rs)
macro_rules! query_whole {
    ($($t:ty),*) => {$(
        impl QueryOr<$t> for $t {
            fn or(self, v: Option<&str>) -> $t {
                let digits = |s: &&str| { let d = s.strip_prefix('-').unwrap_or(s); (1..=15).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()) };
                v.filter(digits).and_then(|s| s.parse().ok()).unwrap_or(self)
            }
        }
    )*};
}
query_whole!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);
macro_rules! query_float {
    ($($t:ty),*) => {$(
        impl QueryOr<$t> for $t {
            fn or(self, v: Option<&str>) -> $t {
                let plain = |s: &&str| { let (a, b) = s.strip_prefix('-').unwrap_or(s).split_once('.').unwrap_or((s.strip_prefix('-').unwrap_or(s), "0")); s.len() <= 40 && [a, b].iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) };
                v.filter(plain).and_then(|s| s.parse().ok()).unwrap_or(self)
            }
        }
    )*};
}
query_float!(f32, f64);

/// Whether the visitor has a permission ("tasks.edit").
pub fn is_allowed(key: &str) -> bool {
    let grants = HERE.with(|h| h.borrow().grants.clone());
    crate::auth::permissions::check_grants(grants.list(), key)
}

/// Where the layout has the page.
pub fn slot() -> Node {
    HERE.with(|h| h.borrow_mut().slot.take()).unwrap_or(Node::Empty)
}

// --- at hand in every component -----------------------------------------------------------------------------------------

/// `let mut n = state(0);`: a value that browser code changes, and the markup with it. The server has its first value.
pub fn state<T>(first: T) -> T {
    first
}
pub struct Head(String);

impl From<Node> for Head {
    fn from(n: Node) -> Head {
        Head(n.render())
    }
}
impl From<&str> for Head {
    fn from(s: &str) -> Head {
        Head(s.to_string())
    }
}
impl From<String> for Head {
    fn from(s: String) -> Head {
        Head(s)
    }
}

/// `let mut cart = context("cart", 0);`: a state that all islands of the page share.
pub fn context<T>(_name: &str, first: T) -> T {
    first
}
/// `let rows = live("tasks", load_tasks());`: loaded again in every browser after `publish("tasks")`.
pub fn live<T>(_channel: impl AsRef<str>, first: T) -> T {
    first
}

/// The first value of `data` in `call()`.
pub fn typed<T>(v: T) -> T {
    v
}
/// None of the type a function returns (never called).
pub fn none_of<T>(_: impl FnOnce() -> T) -> Option<T> {
    None
}
pub fn ok_of<T, E>(_: impl FnOnce() -> Result<T, E>) -> Option<T> {
    None
}
pub fn any<T>() -> T {
    unreachable!("only for its type")
}

/// `class={cx("card", { "open": open })}`
#[macro_export]
macro_rules! cx {
    ($($x:expr),* $(,)?) => {
        $crate::rt::class_names(&[$($crate::rt::to_json(&($x))),*])
    };
}
pub use crate::cx;

pub fn class_names(parts: &[Json]) -> String {
    let mut out: Vec<String> = Vec::new();
    for p in parts {
        if let AttrValue::Str(s) = p.to_attr() {
            if !s.trim().is_empty() {
                out.push(s.trim().to_string());
            }
        }
    }
    out.join(" ")
}

pub fn map<I: IntoIterator, R>(items: I, f: impl FnMut(I::Item) -> R) -> Vec<R> {
    items.into_iter().map(f).collect()
}
pub fn filter<I: IntoIterator>(items: I, f: impl FnMut(&I::Item) -> bool) -> Vec<I::Item> {
    items.into_iter().filter(f).collect()
}
pub fn max<T: PartialOrd>(a: T, b: T) -> T {
    if a > b { a } else { b }
}
pub fn min<T: PartialOrd>(a: T, b: T) -> T {
    if a < b { a } else { b }
}

pub trait Len {
    fn len_of(&self) -> usize;
}
impl Len for str {
    fn len_of(&self) -> usize {
        self.len()
    }
}
impl Len for String {
    fn len_of(&self) -> usize {
        self.len()
    }
}
impl<T> Len for [T] {
    fn len_of(&self) -> usize {
        self.len()
    }
}
impl<T> Len for Vec<T> {
    fn len_of(&self) -> usize {
        self.len()
    }
}
impl<T: Len + ?Sized> Len for &T {
    fn len_of(&self) -> usize {
        (**self).len_of()
    }
}
pub fn len<T: Len>(v: T) -> usize {
    v.len_of()
}

/// The whole number in a text, or 0.
pub fn parse_int(s: impl AsRef<str>) -> i64 {
    s.as_ref().trim().parse().unwrap_or(0)
}
/// The number in a text, or 0.
pub fn parse_float(s: impl AsRef<str>) -> f64 {
    s.as_ref().trim().parse().unwrap_or(0.0)
}

/// A number with commas and a fixed number of decimals: `number_format(1234.5, 2)` is "1,234.50".
pub fn number_format(n: impl Into<Number>, decimals: usize) -> String {
    let s = format!("{:.*}", decimals, n.into().0);
    let (sign, s) = s.strip_prefix('-').map_or(("", s.as_str()), |r| (if r.contains(|c| matches!(c, '1'..='9')) { "-" } else { "" }, r));
    let (whole, rest) = s.split_once('.').map_or((s, String::new()), |(a, b)| (a, format!(".{}", b)));
    let mut out = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{}{}{}", sign, out, rest)
}
pub struct Number(f64);
macro_rules! number {
    ($($t:ty),*) => {$( impl From<$t> for Number { fn from(n: $t) -> Self { Number(n as f64) } } )*};
}
number!(i32, i64, u32, u64, usize, f64);

pub fn ucfirst(s: impl AsRef<str>) -> String {
    let mut c = s.as_ref().chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
}
pub fn url_encode(s: impl AsRef<str>) -> String {
    s.as_ref().bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) { (b as char).to_string() } else { format!("%{:02X}", b) }).collect()
}

/// Tells every browser with `live(channel, ...)` to load again.
pub fn publish(channel: &str) {
    if let Some(hub) = serve::hub() {
        hub.publish(channel, Json::object());
    }
}

// --- what comes in, what goes out ---------------------------------------------------------------------------------------

/// An argument of a server function.
pub fn arg<T: FromJson>(args: &[Json], i: usize, name: &str) -> Result<T, RpcError> {
    T::from_json(args.get(i).unwrap_or(&Json::Null)).map_err(|e| RpcError::new(422, format!("{} {}", name, e)))
}
pub fn admin_arg<T: FromJson>(args: &Json, name: &str) -> Result<T, RpcError> {
    let v = args.get(name).cloned().unwrap_or(Json::Null);
    read_text_or_json(&v).map_err(|e| RpcError::new(422, format!("{} {}", name, e)))
}

/// What came as text may be a number or a bool.
fn read_text_or_json<T: FromJson>(v: &Json) -> Result<T, String> {
    let first = T::from_json(v);
    match (&first, v) {
        (Err(_), Json::Str(s)) => match Json::parse(s.trim()) {
            Ok(j @ (Json::Int(_) | Json::Float(_) | Json::Bool(_))) => T::from_json(&j).or(first),
            _ => first,
        },
        _ => first,
    }
}

fn bad_request(name: &str, e: &str) -> Response {
    Response::json(400, &object(vec![("error", Json::from(format!("{} {}", name, e)))]))
}

/// A part of the page's address. One that doesn't fit its type is an address with no page.
pub fn path_param<T: FromJson>(req: &Request, name: &str) -> Result<T, Response> {
    let v = req.params.get(name).map_or(Json::Null, |s| Json::from(s.as_str()));
    read_text_or_json(&v).map_err(|_| Response::text(404, "Not Found"))
}

/// A parameter of an endpoint: from its address, its query, its form or its JSON body.
pub fn request_value<T: FromJson>(req: &Request, name: &str) -> Result<T, Response> {
    let text = req.params.get(name).or_else(|| req.query.get(name)).or_else(|| req.form.get(name));
    let v = match text {
        Some(s) => Json::from(s.as_str()),
        // (a GET with that header and nothing in it has no values, and that's all)
        None if req.is_json() && !req.body.is_empty() => match req.json() {
            Ok(j) => return T::from_json(j.get(name).unwrap_or(&Json::Null)).map_err(|e| bad_request(name, &e)),
            Err(_) => return Err(Response::json_raw(400, r#"{"error":"The body isn't valid JSON"}"#)),
        },
        None => Json::Null,
    };
    read_text_or_json(&v).map_err(|e| bad_request(name, &e))
}

pub fn upload(req: &Request, name: &str) -> Result<crate::http::request::UploadedFile, Response> {
    req.files.iter().find(|f| f.field_name == name).cloned().ok_or_else(|| bad_request(name, "must be a file"))
}

pub fn reply<T: ToJson>(v: T) -> Result<Json, RpcError> {
    Ok(v.to_json())
}
#[track_caller]
pub fn reply_result<T: ToJson, E: Failure>(v: Result<T, E>) -> Result<Json, RpcError> {
    let here = Location::caller();
    v.map(|v| v.to_json()).map_err(|e| logged(e, "a server function", here).0)
}

/// The error for whoever asked. One that isn't meant for them goes into the log, with where it was made: the place of the
/// `RpcError`, or else (another type doesn't say) the function that gave it. That is `here`, a line of the Rust around it.
fn logged<E: Failure>(e: E, what: &str, here: &'static Location<'static>) -> (RpcError, Option<Place>) {
    let mut e = e.into_rpc();
    if e.user_facing {
        return (e, None);
    }
    let at = place::noted(&e.message).or_else(|| Place::at(here));
    let told = place::told(&e.message, at.as_ref());
    crate::http::rpc::log_error(&format!("{what} failed: "), &told);
    e.message = told;
    (e, at)
}

/// The error of a function the browser calls. A text is for the visitor; any other error is logged, and the visitor gets
/// "Internal Server Error".
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be the error of a function the browser calls",
    note = "use String or RpcError (what the visitor sees), or Box<dyn std::error::Error> (logged, not shown)"
)]
pub trait Failure {
    fn into_rpc(self) -> RpcError;
}
impl Failure for RpcError {
    fn into_rpc(self) -> RpcError {
        self
    }
}
impl Failure for String {
    fn into_rpc(self) -> RpcError {
        RpcError::new(422, self)
    }
}
impl Failure for &str {
    fn into_rpc(self) -> RpcError {
        RpcError::new(422, self)
    }
}
macro_rules! hidden {
    ($($t:ty),*) => {$(
        impl Failure for $t {
            fn into_rpc(self) -> RpcError {
                RpcError::internal(self.to_string())
            }
        }
    )*};
}
hidden!(Box<dyn std::error::Error>, Box<dyn std::error::Error + Send + Sync>, std::io::Error, std::num::ParseIntError, std::num::ParseFloatError, std::fmt::Error);

#[track_caller]
pub fn tried<T, E: Failure>(v: Result<T, E>) -> Result<T, Response> {
    let here = Location::caller();
    v.map_err(|e| {
        let (e, _) = logged(e, "an endpoint", here);
        INSIDE.with(|i| *i.borrow_mut() = (!e.user_facing).then(|| (e.message.clone(), None)));
        let shown = if e.user_facing { e.message } else { "Internal Server Error".into() };
        let mut body = object(vec![("error", Json::from(shown))]);
        if let Some(d) = e.data {
            body.insert("data", d);
        }
        Response::json(e.status, &body)
    })
}
thread_local! {
    /// What went wrong in the page, layout or endpoint that this thread has just called, and where, when its visitor isn't told
    static INSIDE: RefCell<Option<(String, Option<Place>)>> = const { RefCell::new(None) };
}

pub(crate) fn what_went_wrong_inside() -> Option<(String, Option<Place>)> {
    INSIDE.with(|i| i.borrow_mut().take())
}

#[track_caller]
pub fn page_result<E: Failure>(v: Result<Node, E>) -> Result<Node, Response> {
    let here = Location::caller();
    v.map_err(|e| {
        let (e, at) = logged(e, "a page", here);
        INSIDE.with(|i| *i.borrow_mut() = (!e.user_facing).then(|| (e.message.clone(), at)));
        let shown = if e.user_facing { e.message } else { "Internal Server Error".into() };
        Response::html(e.status, format!("<!doctype html><title>Error</title><h1>{}</h1>", crate::core::escape_html(&shown)))
    })
}
pub fn respond(r: Response) -> Response {
    r
}
pub fn respond_text(s: impl AsRef<str>) -> Response {
    Response::text(200, s.as_ref())
}
pub fn respond_empty(_: ()) -> Response {
    Response::new(204, Vec::new())
}
pub fn respond_json<T: ToJson>(v: T) -> Response {
    Response::json(200, &v.to_json())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a server function can take and give: each kind goes to the browser and comes back the same, and what isn't one is
    /// refused with its place.
    #[test]
    fn values_that_go_to_the_browser_and_back() {
        fn both<T: ToJson + FromJson + PartialEq + std::fmt::Debug>(v: T, json: &str) {
            let text = to_json(&v).to_json_string();
            assert_eq!(text, json);
            assert_eq!(T::from_json(&Json::parse(&text).unwrap()), Ok(v));
        }
        both('é', r#""é""#);
        both(Box::new(7i64), "7");
        both((1i64, "a".to_string()), r#"[1,"a"]"#);
        both((1u8, true, Some(0.5)), "[1,true,0.5]");
        both(vec![Some(1i64), None], "[1,null]");
        both(HashMap::from([("b".to_string(), 2i64), ("a".to_string(), 1)]), r#"{"a":1,"b":2}"#);
        both(BTreeMap::from([("a".to_string(), vec!['x'])]), r#"{"a":["x"]}"#);
        assert_eq!(to_json(&f64::NAN), Json::Null);
        assert_eq!((to_json(&&"a"), to_json(&std::borrow::Cow::Borrowed("b")), to_json(&Rc::new(3i64))), (Json::from("a"), Json::from("b"), Json::Int(3)));
        fn no<T: FromJson + std::fmt::Debug>(json: &str) -> String {
            T::from_json(&Json::parse(json).unwrap()).unwrap_err()
        }
        assert_eq!([no::<char>(r#""ab""#), no::<char>(r#""""#), no::<char>("7")], ["must be one character"; 3]);
        assert_eq!((no::<(i64, i64)>("[1]"), no::<(i64, i64, i64)>("7")), ("must be a list of 2".into(), "must be a list of 3".into()));
        assert_eq!((no::<Vec<i64>>(r#"[1,"x"]"#), no::<Vec<i64>>("{}")), ("item 2 must be a whole number".into(), "must be a list".into()));
        assert_eq!((no::<HashMap<String, bool>>(r#"{"on":7}"#), no::<BTreeMap<String, bool>>("[]")), ("on must be true or false".into(), "must be an object".into()));
        assert_eq!((no::<u8>("300"), no::<u8>("-1"), no::<i64>("1.5")), ("is a number out of range".into(), "is a number out of range".into(), "must be a whole number".into()));
    }

    /// JSON in markup: as text, and as an attribute.
    #[test]
    fn json_in_markup() {
        let shown = |j: &str| {
            let j = Json::parse(j).unwrap();
            (el("p", vec![attr("class", &j)], vec![]).render(), node(j).render())
        };
        for (json, attribute, text) in [
            ("null", "<p></p>", ""), ("7", r#"<p class="7"></p>"#, "7"), ("-2.5", r#"<p class="-2.5"></p>"#, "-2.5"), (r#""a<b""#, r#"<p class="a&lt;b"></p>"#, "a&lt;b"),
            (r#"["a","b"]"#, r#"<p class="a b"></p>"#, "ab"), (r#"{"on":true,"off":false,"none":null,"zero":0,"n":2}"#, r#"<p class="on n"></p>"#, "02"),
        ] {
            assert_eq!(shown(json), (attribute.to_string(), text.to_string()), "{json}");
        }
        assert_eq!(css(Json::parse(r#"{"width":"5px","left":3,"top":null,"bold":true}"#).unwrap()), "width:5px;left:3;bold:1");
    }

    #[test]
    fn values_of_the_address_have_types() {
        HERE.with(|h| h.borrow_mut().query = [("page", "3"), ("neg", "-2"), ("big", "300"), ("text", "x"), ("plus", "+5"), ("on", "true"), ("f", "-2.5"), ("exp", "1e3"), ("none", "")].map(|(k, v)| (k.to_string(), v.to_string())).into());
        let page: i64 = Page::query("page", 1);
        assert_eq!((page, Page::query("page", 1), Page::query("text", 7), Page::query("plus", 7), Page::query("none", 7), Page::query("missing", 7)), (3, 3, 7, 7, 7, 7));
        assert_eq!((Page::query("neg", 1u32), Page::query("big", 9u8), Page::query("neg", 1)), (1, 9, -2));
        assert_eq!((Page::query("f", 1.0), Page::query("exp", 1.0), Page::query("page", 1.0), Page::query("f", 4)), (-2.5, 1.0, 3.0, 4));
        assert_eq!((Page::query("on", false), Page::query("text", true), Page::query("text", "info"), Page::query("missing", "info")), (true, true, "x".to_string(), "info".to_string()));
        assert!(Page::query("missing", "") == "");
        end_test();
    }
    fn end_test() {
        HERE.with(|h| *h.borrow_mut() = Here::default());
    }

    #[test]
    fn picks_what_is_read() {
        let v = Json::parse(r#"[{"id":1,"hash":"x","tags":[{"n":"a","k":2},{"n":"b","k":3}],"boss":null}]"#).unwrap();
        assert_eq!(pick(v.clone(), "id*,tags(n*),boss(id*)").to_json_string(), r#"[{"id":1,"tags":[{"n":"a"},{"n":"b"}],"boss":null}]"#);
        assert_eq!(pick(v.clone(), "tags()").to_json_string(), r#"[{"tags":[{},{}]}]"#);
        assert_eq!(pick(v.clone(), "").to_json_string(), "[{}]");
        assert_eq!(pick(v.clone(), "*"), v);
    }

    /// A text is for the visitor. What is wrong inside is for the log and Studio's Profiler.
    #[test]
    fn errors_for_the_visitor_and_for_the_developer() {
        let app = crate::http::App::new();
        let kept = std::sync::Arc::new(std::sync::Mutex::new(None));
        let to = kept.clone();
        app.set_profiler_hook(std::sync::Arc::new(move |p| *to.lock().unwrap() = p.error));
        let inside = || std::io::Error::other("no disk");
        app.rpc.register_fn("text", |_, _| reply_result::<i64, _>(Err("Take another name".to_string())));
        app.rpc.register_fn("short", |_, _| reply_result::<i64, _>(Err("Too short")));
        app.rpc.register_fn("told", |_, _| reply_result::<i64, _>(Err(RpcError::new(409, "It is gone"))));
        app.rpc.register_fn("hidden", |_, _| reply_result::<i64, _>(Err(RpcError::internal("no disk"))));
        app.rpc.register_fn("io", move |_, _| reply_result::<i64, _>(Err(inside())));
        app.rpc.register_fn("boxed", move |_, _| reply_result::<i64, Box<dyn std::error::Error>>(Err(inside().into())));
        app.rpc.register_fn("fine", |_, _| reply_result::<i64, String>(Ok(3)));
        let mut t = crate::testing::AppTester::new(&app);
        for (name, status, visitor, developer) in [
            ("text", 422, "Take another name", None), ("short", 422, "Too short", None), ("told", 409, "It is gone", None), ("hidden", 500, "Internal Server Error", Some("no disk")), ("io", 500, "Internal Server Error", Some("no disk")),
            ("boxed", 500, "Internal Server Error", Some("no disk")), ("fine", 200, "3", None),
        ] {
            let r = t.rpc(name, vec![]);
            assert!(r.status() == status && r.text().contains(visitor) && !r.text().contains("no disk"), "{name}: {} {}", r.status(), r.text());
            assert_eq!(kept.lock().unwrap().take().as_deref(), developer, "{name}");
        }
    }
}
