//! The memory that images take. A damaged file may give its image any size, and so may a wrong
//! resolution or a content box give a page; a program that asks for more memory than there is
//! stops on the spot, with all the pages it was working on. The size of an image is checked
//! before its pixels are decoded or made.

use anyhow::{Result, bail};

/// The most bytes that the pixels of an image may take, decoded. An A0 sheet in color at 600 DPI
/// takes 1.7 GB: a file that asks for more than this is taken for a damaged one.
pub(crate) const MAX_IMAGE_BYTES: u64 = 4 << 30;

/// Checks that an image of `width x height` pixels can be decoded: that its pixels, of `bytes`
/// bytes each, take at most [`MAX_IMAGE_BYTES`], and that there is memory for `working` bytes per
/// pixel, which are what is in memory at the same time while it is read.
pub(crate) fn check_image(width: u64, height: u64, bytes: u64, working: u64) -> Result<()> {
    check(
        "an image",
        (width, height),
        bytes,
        working,
        "the file may be damaged",
    )
}

/// [`check_image`] for `what`, an image the program makes; `why` is what may be wrong when it is
/// too large.
pub(crate) fn check(
    what: &str,
    (width, height): (u64, u64),
    bytes: u64,
    working: u64,
    why: &str,
) -> Result<()> {
    let pixels = width.saturating_mul(height);
    let size = pixels.saturating_mul(bytes);
    if size > MAX_IMAGE_BYTES {
        bail!(
            "{what} of {width}x{height} pixels is too large ({}): {why}",
            gigabytes(size)
        );
    }
    let needed = pixels.saturating_mul(working.max(bytes));
    if !is_available(needed) {
        bail!(
            "not enough memory for {what} of {width}x{height} pixels ({})",
            gigabytes(needed)
        );
    }
    Ok(())
}

/// Checks that there is memory for a file of `bytes` bytes, which an archive says it holds.
pub(crate) fn check_size(bytes: u64) -> Result<()> {
    if bytes > MAX_IMAGE_BYTES {
        bail!(
            "a file of {} is too large for an image: the archive may be damaged",
            gigabytes(bytes)
        );
    }
    if !is_available(bytes) {
        bail!("not enough memory for a file of {}", gigabytes(bytes));
    }
    Ok(())
}

pub(crate) fn gigabytes(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

/// Whether the system gives this much memory now.
pub(crate) fn is_available(bytes: u64) -> bool {
    /// There is always this much, or there is nothing to be done.
    const SMALL: u64 = 16 << 20;
    if bytes <= SMALL {
        return true;
    }
    usize::try_from(bytes).is_ok_and(|n| {
        let mut v: Vec<u8> = Vec::new();
        let given = v.try_reserve_exact(n).is_ok();
        // Or the compiler may leave the allocation out.
        std::hint::black_box(&v);
        given
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_that_only_damaged_files_have() {
        // A page, and an A0 sheet at 600 DPI.
        check_image(4960, 7016, 3, 4).unwrap();
        check_image(19_866, 28_087, 3, 3).unwrap();
        let error = |w, h, b| check_image(w, h, b, b).unwrap_err().to_string();
        assert_eq!(
            error(203, 151_584_919, 3),
            "an image of 203x151584919 pixels is too large (92.3 GB): the file may be damaged"
        );
        assert!(error(u64::MAX, 2, 1).contains("too large"));
        assert!(error(65_536, 65_537, 1).contains("too large"));
        assert_eq!(
            check("a page", (100_000, 100_000), 1, 18, "why")
                .unwrap_err()
                .to_string(),
            "a page of 100000x100000 pixels is too large (10.0 GB): why"
        );
        check_size(40 << 20).unwrap();
        assert_eq!(
            check_size(u64::MAX).unwrap_err().to_string(),
            "a file of 18446744073.7 GB is too large for an image: the archive may be damaged"
        );
    }

    /// More than the address space holds is not available, and asking for it is no crash.
    #[test]
    fn more_memory_than_there_is() {
        assert!(is_available(100 << 20));
        assert!(!is_available(u64::MAX / 2));
        assert!(!is_available(1 << 60));
    }
}
