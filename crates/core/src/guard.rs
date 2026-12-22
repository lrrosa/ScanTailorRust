//! Failures of the program itself as errors: one in the work on a page costs that page, and not
//! the others of the batch.

use std::panic::{AssertUnwindSafe, catch_unwind};

use anyhow::{Result, anyhow};

/// Runs `work`, giving an error that starts with `note` when it panics.
pub(crate) fn guard<T>(note: &str, work: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|panic| {
        let text = panic
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned());
        Err(match text {
            Some(text) => anyhow!("{note}: {text}"),
            None => anyhow!("{note}"),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_is_an_error() {
        assert_eq!(guard("note", || Ok(1)).unwrap(), 1);
        let e = guard("note", || -> Result<()> { Err(anyhow!("an error")) });
        assert_eq!(e.unwrap_err().to_string(), "an error");
        let e = guard("note", || -> Result<()> {
            panic!("a panic of {}", "the test")
        });
        assert_eq!(e.unwrap_err().to_string(), "note: a panic of the test");
        let e = guard("note", || -> Result<()> { panic!("another of the test") });
        assert_eq!(e.unwrap_err().to_string(), "note: another of the test");
    }
}
