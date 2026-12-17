//! Formulas over conditions, as ordered binary decision diagrams: two that mean the same are the same number.
//!
//! A variable is a condition of a component. One that reads no state is decided by the server (its answer is known when
//! the page is sent); one on state can be either. `project` leaves out those on state: what the server must have
//! answered for the formula to be true in some state.

use std::collections::HashMap;

/// A formula: an index in `Bdd`. `FALSE` and `TRUE` are always the same.
pub type F = usize;
pub const FALSE: F = 0;
pub const TRUE: F = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Node {
    var: usize,
    lo: F,
    hi: F,
}

#[derive(Debug, Default)]
pub struct Bdd {
    nodes: Vec<Node>,
    unique: HashMap<Node, F>,
    memo: HashMap<(F, F, F), F>,
    /// For each variable, whether the server decides it
    pub server: Vec<bool>,
}

/// Past this many nodes a component's conditions are too many to follow.
pub const MAX_NODES: usize = 200_000;

impl Bdd {
    pub fn new() -> Self {
        let end = Node { var: usize::MAX, lo: 0, hi: 0 };
        Self { nodes: vec![end, end], ..Default::default() }
    }

    pub fn too_big(&self) -> bool {
        self.nodes.len() > MAX_NODES
    }

    pub fn var(&mut self, server: bool) -> usize {
        self.server.push(server);
        self.server.len() - 1
    }

    pub fn lit(&mut self, var: usize) -> F {
        self.node(var, FALSE, TRUE)
    }

    fn node(&mut self, var: usize, lo: F, hi: F) -> F {
        if lo == hi {
            return lo;
        }
        let n = Node { var, lo, hi };
        if let Some(f) = self.unique.get(&n) {
            return *f;
        }
        self.nodes.push(n);
        self.unique.insert(n, self.nodes.len() - 1);
        self.nodes.len() - 1
    }

    pub fn ite(&mut self, c: F, t: F, e: F) -> F {
        if c == TRUE || t == e {
            return t;
        }
        if c == FALSE {
            return e;
        }
        if t == TRUE && e == FALSE {
            return c;
        }
        if let Some(f) = self.memo.get(&(c, t, e)) {
            return *f;
        }
        if self.too_big() {
            return TRUE; // (reported as an error: see `too_big`)
        }
        let v = self.nodes[c].var.min(self.nodes[t].var).min(self.nodes[e].var);
        let cut = |s: &Self, f: F| if s.nodes[f].var == v { (s.nodes[f].lo, s.nodes[f].hi) } else { (f, f) };
        let ((c0, c1), (t0, t1), (e0, e1)) = (cut(self, c), cut(self, t), cut(self, e));
        let lo = self.ite(c0, t0, e0);
        let hi = self.ite(c1, t1, e1);
        let f = self.node(v, lo, hi);
        self.memo.insert((c, t, e), f);
        f
    }

    pub fn and(&mut self, a: F, b: F) -> F {
        self.ite(a, b, FALSE)
    }

    pub fn or(&mut self, a: F, b: F) -> F {
        self.ite(a, TRUE, b)
    }

    pub fn not(&mut self, a: F) -> F {
        self.ite(a, FALSE, TRUE)
    }

    /// The formula with every condition on state left out: true where some state makes it true.
    pub fn project(&mut self, f: F) -> F {
        fn go(b: &mut Bdd, f: F, seen: &mut HashMap<F, F>) -> F {
            if f <= TRUE {
                return f;
            }
            if let Some(r) = seen.get(&f) {
                return *r;
            }
            let n = b.nodes[f];
            let lo = go(b, n.lo, seen);
            let hi = go(b, n.hi, seen);
            let r = if b.server[n.var] {
                let v = b.lit(n.var);
                b.ite(v, hi, lo)
            } else {
                b.or(lo, hi)
            };
            seen.insert(f, r);
            r
        }
        go(self, f, &mut HashMap::new())
    }

    pub fn vars(&self, f: F) -> Vec<usize> {
        let mut out = Vec::new();
        let mut todo = vec![f];
        let mut seen = std::collections::HashSet::new();
        while let Some(f) = todo.pop() {
            if f <= TRUE || !seen.insert(f) {
                continue;
            }
            let n = self.nodes[f];
            if !out.contains(&n.var) {
                out.push(n.var);
            }
            todo.push(n.lo);
            todo.push(n.hi);
        }
        out.sort_unstable();
        out
    }

    /// The formula as code: `ite(var, yes, no)` for a variable, `yes`/`no` at the ends.
    pub fn write(&self, f: F, ite: &dyn Fn(usize, String, String) -> String) -> String {
        match f {
            FALSE => "false".into(),
            TRUE => "true".into(),
            _ => {
                let n = self.nodes[f];
                ite(n.var, self.write(n.hi, ite), self.write(n.lo, ite))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_condition_has_one_answer() {
        let mut b = Bdd::new();
        let (open, admin) = (b.var(false), b.var(true));
        let (open, admin) = (b.lit(open), b.lit(admin));
        // if open && !admin { denied } else if open { secret }
        let not_admin = b.not(admin);
        let denied = b.and(open, not_admin);
        let rest = b.not(denied);
        let secret = b.and(rest, open);
        assert_eq!(b.project(secret), admin);
        assert_eq!(b.project(open), TRUE);
        let closed = b.not(open);
        assert_eq!(b.and(open, closed), FALSE);
    }
}
