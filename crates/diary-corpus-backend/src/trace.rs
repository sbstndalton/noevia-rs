//! The order of the calls that decide what survives a crash (directory creations, syncs, the
//! rename), recorded per thread in test builds so tests can assert it; nothing in a normal build.

#[cfg(test)]
thread_local! {
    static EVENTS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Record one step. The text is built only in test builds.
#[cfg(test)]
pub(crate) fn note(event: impl FnOnce() -> String) {
    EVENTS.with(|events| events.borrow_mut().push(event()));
}

#[cfg(not(test))]
#[inline]
pub(crate) fn note(_event: impl FnOnce() -> String) {}

/// The steps recorded on this thread since the last call.
#[cfg(test)]
pub(crate) fn take() -> Vec<String> {
    EVENTS.with(|events| std::mem::take(&mut *events.borrow_mut()))
}

/// A path as a step names it.
pub(crate) fn show(path: &[u8]) -> String {
    String::from_utf8_lossy(path).into_owned()
}
