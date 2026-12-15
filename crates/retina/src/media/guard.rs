//! Panics inside third-party decoders (Symphonia and the Rust video decoders) are damage in
//! the input, not bugs to print: [`catch`] turns one into an error message and keeps it off
//! stderr. The hook always returns so Rust's global panic-hook read lock is never held past
//! the panic; C-API decoders that cannot unwind (rav1d) are isolated in a worker subprocess
//! instead of parking a thread inside the hook.

use std::cell::{Cell, RefCell};

thread_local! {
    /// Depth of [`catch`] calls on this thread: their panics are not printed.
    static QUIET: Cell<u32> = const { Cell::new(0) };
    /// The message of the last panic caught quietly on this thread.
    static LAST: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub(crate) fn describe(info: &std::panic::PanicHookInfo<'_>) -> String {
    let what = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic".into());
    // The file name only: the full path would print the build machine's directories.
    let at = info.location().map(|l| format!(" ({}:{})", l.file().rsplit(['/', '\\']).next().unwrap_or(""), l.line())).unwrap_or_default();
    format!("{what}{at}")
}

/// Chain the panic hook, once per process.
fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if QUIET.try_with(|q| q.get() > 0).unwrap_or(false) {
                let _ = LAST.try_with(|l| *l.borrow_mut() = Some(describe(info)));
                return;
            }
            prev(info);
        }));
    });
}

/// Run `f`; a panic inside it comes back as `Err(message)` and prints nothing.
pub fn catch<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    install();
    LAST.with(|l| l.borrow_mut().take());
    QUIET.with(|q| q.set(q.get() + 1));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    QUIET.with(|q| q.set(q.get() - 1));
    r.map_err(|p| {
        LAST.with(|l| l.borrow_mut().take())
            .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
            .or_else(|| p.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".into())
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn catch_returns_the_message_and_keeps_working() {
        let r: Result<(), String> = super::catch(|| panic!("boom {}", 7));
        assert!(r.unwrap_err().starts_with("boom 7"));
        assert_eq!(super::catch(|| 5).unwrap(), 5);
        // The panic-hook lock must never remain held after a caught panic.
        let h = std::panic::take_hook();
        std::panic::set_hook(h);
    }
}
