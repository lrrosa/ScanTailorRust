//! Projection profiles and content spans (`SlicedHistogram`, `ContentSpanFinder`, `Span`).

/// Half-open interval `[begin, end)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub begin: i32,
    pub end: i32,
}

impl Span {
    pub const fn new(begin: i32, end: i32) -> Self {
        Self { begin, end }
    }

    /// The gap between two spans (`Span(span1, span2)` in the original).
    pub fn between(a: &Span, b: &Span) -> Self {
        Self::new(a.end, b.begin)
    }

    pub fn width(&self) -> i32 {
        self.end - self.begin
    }

    pub fn center(&self) -> f64 {
        0.5 * (self.begin + self.end) as f64
    }
}

/// Finds runs of non-zero histogram values. Gaps narrower than `min_whitespace_width` don't
/// break a run; runs narrower than `min_content_width` are dropped.
#[derive(Clone, Copy, Debug)]
pub struct ContentSpanFinder {
    pub min_content_width: i32,
    pub min_whitespace_width: i32,
}

impl Default for ContentSpanFinder {
    fn default() -> Self {
        Self {
            min_content_width: 1,
            min_whitespace_width: 1,
        }
    }
}

impl ContentSpanFinder {
    pub fn find(&self, hist: &[u32]) -> Vec<Span> {
        let n = hist.len() as i32;
        let mut spans = Vec::new();
        let mut i = 0i32;
        let mut content_end = -self.min_whitespace_width;
        let mut content_begin = content_end;
        loop {
            while i < n && hist[i as usize] == 0 {
                i += 1;
            }
            if i - content_end >= self.min_whitespace_width {
                if content_end - content_begin >= self.min_content_width {
                    spans.push(Span::new(content_begin, content_end));
                }
                content_begin = i;
            }
            if i == n {
                break;
            }
            while i < n && hist[i as usize] != 0 {
                i += 1;
            }
            content_end = i;
        }
        if content_end - content_begin >= self.min_content_width {
            spans.push(Span::new(content_begin, content_end));
        }
        spans
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_small_gaps_and_drops_thin_content() {
        let hist = [0, 1, 1, 0, 1, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 1, 1, 0];
        let f = ContentSpanFinder {
            min_content_width: 2,
            min_whitespace_width: 3,
        };
        assert_eq!(f.find(&hist), vec![Span::new(1, 6), Span::new(16, 19)]);
    }
}
