//! Locks that go on after a panic. What they guard is changed in single steps, so it is whole whenever somebody panicked,
//! and one request, job or task that did must not take the others with it.

use std::sync::PoisonError;

pub(crate) trait Held<T> {
    /// The guard, also when a thread panicked while it had it.
    fn held(self) -> T;
}

impl<T> Held<T> for Result<T, PoisonError<T>> {
    fn held(self) -> T {
        self.unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, RwLock};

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
    }
}
