//! Locks that go on after a panic. What they guard is changed in single steps, so it is whole whenever somebody panicked,
//! and one request, job or task that did must not take the others with it.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

pub(crate) trait Held<T> {
    /// The guard, also when a thread panicked while it had it.
    fn held(self) -> T;
}

impl<T> Held<T> for Result<T, PoisonError<T>> {
    fn held(self) -> T {
        self.unwrap_or_else(PoisonError::into_inner)
    }
}

/// A copy of what is behind the lock, which is free again: whoever goes on with it may take long, or want to change it.
pub(crate) fn copy<T: Clone>(lock: &RwLock<T>) -> T {
    lock.read().held().clone()
}

/// Says something in the terminal that would come with every request, such as a database that is gone: once a minute.
pub(crate) fn say_now_and_then(message: &str) {
    static SAID: Mutex<BTreeMap<String, Instant>> = Mutex::new(BTreeMap::new());
    if is_news(&mut SAID.lock().held(), message, Instant::now()) {
        eprintln!("[lyn] {message}");
    }
}

fn is_news(said: &mut BTreeMap<String, Instant>, message: &str, now: Instant) -> bool {
    said.retain(|_, at| now.duration_since(*at) < Duration::from_secs(60));
    let new = !said.contains_key(message);
    if new {
        said.insert(message.to_string(), now);
    }
    new
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn the_same_line_once_a_minute() {
        let (mut said, start) = (BTreeMap::new(), Instant::now());
        let mut news = |m: &str, secs: u64| is_news(&mut said, m, start + Duration::from_secs(secs));
        assert_eq!([news("a", 0), news("a", 30), news("b", 30), news("a", 59), news("a", 61), news("b", 61), news("a", 100)], [true, false, true, false, true, false, false]);
    }

    #[test]
    fn a_panic_doesnt_keep_a_lock() {
        let (m, l) = (Mutex::new(1), RwLock::new(1));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (_m, _l) = (m.lock().held(), l.write().held());
            panic!("on purpose");
        }));
        assert!(m.is_poisoned() && l.is_poisoned());
        *m.lock().held() += 1;
        *l.write().held() += 1;
        assert_eq!((*m.lock().held(), *l.read().held()), (2, 2));
        // (what is copied isn't held any more, also where the value is used)
        let l = RwLock::new(Some(1));
        if let Some(n) = copy(&l) {
            *l.try_write().expect("it is still held") = Some(n + 1);
        }
        assert_eq!(copy(&l), Some(2));
    }
}
