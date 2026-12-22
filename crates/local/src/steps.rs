//! Named steps of what the crate does to files, where a test can act: stop there as a crash does
//! (a panic: the crate runs no clean-up in destructors), fail there as a full disk does, or do
//! what another program could do at that very moment. In a shipped program [`step`] does nothing.

use crate::error::Error;

#[cfg(any(test, feature = "testing"))]
type Hook = Box<dyn FnMut(&'static str) -> Result<(), std::io::Error>>;

#[cfg(any(test, feature = "testing"))]
thread_local! {
    static HOOK: std::cell::RefCell<Option<Hook>> = const { std::cell::RefCell::new(None) };
}

/// Calls `hook` before every step this thread takes, with the step's name. An error it gives makes
/// the step fail with it.
#[cfg(any(test, feature = "testing"))]
pub fn on_step(hook: impl FnMut(&'static str) -> Result<(), std::io::Error> + 'static) {
    HOOK.set(Some(Box::new(hook)));
}

/// Forgets the hook.
#[cfg(any(test, feature = "testing"))]
pub fn no_hook() {
    HOOK.set(None);
}

/// About to do `what`.
#[cfg(any(test, feature = "testing"))]
pub(crate) fn step(what: &'static str) -> Result<(), Error> {
    // Taken out while it runs, so what the hook itself does with this crate calls no hook.
    let Some(mut hook) = HOOK.take() else {
        return Ok(());
    };
    let result = hook(what);
    HOOK.with_borrow_mut(|current| {
        if current.is_none() {
            *current = Some(hook);
        }
    });
    result.map_err(|error| Error::io(what, error))
}

#[cfg(not(any(test, feature = "testing")))]
#[inline]
#[allow(
    clippy::unnecessary_wraps,
    reason = "the same shape as the one tests use"
)]
pub(crate) fn step(_what: &'static str) -> Result<(), Error> {
    Ok(())
}
