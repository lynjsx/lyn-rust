//! What the conditions of a component say about the values behind them.
//!
//! While the code that browsers run is written (`emit.rs`), each value it reads is noted with the formula under which
//! it is read: the conditions on the way there. A condition that reads no state is one the server decides. When the
//! page is sent, a value goes with it only if, with the server's answers, some state leads to it.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use super::bdd::{Bdd, F, FALSE, TRUE};

/// What is known of a local's value.
#[derive(Debug, Clone)]
pub enum Sym {
    Bool(F),
    /// An Option: when it is Some
    Opt(F),
    Ite(F, Rc<Sym>, Rc<Sym>),
    Int(i64),
    Str(String),
    /// A value only the server has: the Rust of it
    Server(String),
    /// Anything that depends on state alone
    State,
    /// Depends on what the server decided, in a way that isn't followed
    Mixed,
}

/// What browser code reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum What {
    Value(usize),
    State(usize),
    Local(usize),
}

#[derive(Debug, Clone)]
pub struct Read {
    pub what: What,
    pub when: F,
    /// The local whose value reads it; none for markup, handlers and page titles
    pub owner: Option<usize>,
    pub pos: usize,
}

#[derive(Debug)]
pub struct VarInfo {
    /// The server can't say what a formula with it means for this visitor
    pub vague: Option<usize>,
}

#[derive(Default)]
pub struct Facts {
    pub bdd: Bdd,
    pub vars: Vec<VarInfo>,
    keys: HashMap<String, usize>,
    pub reads: Vec<Read>,
    nonce: usize,
}

impl Facts {
    pub fn new() -> Self {
        Self { bdd: Bdd::new(), ..Default::default() }
    }

    pub fn fresh(&mut self) -> usize {
        self.nonce += 1;
        self.nonce
    }

    /// The condition with this key: the same one asked twice has one answer.
    pub fn atom(&mut self, key: String, server: bool, vague: Option<usize>) -> usize {
        if let Some(v) = self.keys.get(&key) {
            return *v;
        }
        let v = self.bdd.var(server);
        self.vars.push(VarInfo { vague });
        self.keys.insert(key, v);
        v
    }

    /// Whether a value depends on what the server decided.
    pub fn mixed(&self, s: &Sym) -> bool {
        match s {
            Sym::Bool(f) | Sym::Opt(f) => self.asks_server(*f),
            Sym::Ite(f, a, b) => self.asks_server(*f) || self.mixed(a) || self.mixed(b),
            Sym::Mixed => true,
            _ => false,
        }
    }

    pub fn asks_server(&self, f: F) -> bool {
        self.bdd.vars(f).iter().any(|v| self.bdd.server[*v] || self.vars[*v].vague.is_some())
    }

    /// For each local, when it is read at all: the formulas of its readers, and of theirs.
    pub fn demand(&mut self, locals: usize) -> Vec<F> {
        let mut d = vec![FALSE; locals];
        loop {
            let mut again = false;
            for i in 0..self.reads.len() {
                let Read { what: What::Local(l), when, owner, .. } = self.reads[i] else { continue };
                let f = match owner {
                    Some(o) => self.bdd.and(when, d[o]),
                    None => when,
                };
                let f = self.bdd.or(d[l], f);
                if f != d[l] {
                    d[l] = f;
                    again = true;
                }
            }
            if !again || self.bdd.too_big() {
                return d;
            }
        }
    }

    /// For each value and state that is read, when: and the reads that the server can't decide.
    pub fn sent(&mut self, demand: &[F]) -> (HashMap<What, F>, BTreeSet<(usize, usize)>) {
        let mut out: HashMap<What, F> = HashMap::new();
        let mut vague = BTreeSet::new();
        for i in 0..self.reads.len() {
            let Read { what, when, owner, pos } = self.reads[i];
            if matches!(what, What::Local(_)) {
                continue;
            }
            let f = match owner {
                Some(o) => self.bdd.and(when, demand[o]),
                None => when,
            };
            // (a condition on state that can't matter for what is sent isn't in the formula any more)
            for v in self.bdd.vars(f) {
                if let Some(at) = self.vars[v].vague {
                    vague.insert((at, pos));
                }
            }
            let f = self.bdd.project(f);
            let was = out.get(&what).copied().unwrap_or(FALSE);
            let f = self.bdd.or(was, f);
            out.insert(what, f);
        }
        (out, vague)
    }

    /// When an Option has a value.
    pub fn some(&mut self, s: &Sym) -> Option<F> {
        match s {
            Sym::Opt(f) => Some(*f),
            Sym::Ite(c, a, b) => {
                let (a, b) = (self.some(&a.clone())?, self.some(&b.clone())?);
                Some(self.bdd.ite(*c, a, b))
            }
            _ => None,
        }
    }

    pub fn truth(&mut self, s: &Sym) -> Option<F> {
        match s {
            Sym::Bool(f) => Some(*f),
            Sym::Ite(c, a, b) => {
                let (a, b) = (self.truth(&a.clone())?, self.truth(&b.clone())?);
                Some(self.bdd.ite(*c, a, b))
            }
            _ => None,
        }
    }

    pub fn join(&mut self, c: F, a: &Rc<Sym>, b: &Rc<Sym>) -> Rc<Sym> {
        if Rc::ptr_eq(a, b) || c == TRUE {
            return a.clone();
        }
        if c == FALSE {
            return b.clone();
        }
        match (&**a, &**b) {
            (Sym::Bool(x), Sym::Bool(y)) => Rc::new(Sym::Bool(self.bdd.ite(c, *x, *y))),
            (Sym::Opt(x), Sym::Opt(y)) => Rc::new(Sym::Opt(self.bdd.ite(c, *x, *y))),
            (Sym::State, Sym::State) if !self.asks_server(c) => a.clone(),
            _ => Rc::new(Sym::Ite(c, a.clone(), b.clone())),
        }
    }
}
