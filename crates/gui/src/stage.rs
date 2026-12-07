//! The six stages of ScanTailor, as the GUI presents them.

use serde::{Deserialize, Serialize};

use crate::i18n::tr;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Stage {
    #[default]
    Orientation,
    Split,
    Deskew,
    Content,
    Margins,
    Output,
}

impl Stage {
    pub const ALL: [Stage; 6] = [
        Stage::Orientation,
        Stage::Split,
        Stage::Deskew,
        Stage::Content,
        Stage::Margins,
        Stage::Output,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Stage::Orientation => tr!("Fix Orientation"),
            Stage::Split => tr!("Split Pages"),
            Stage::Deskew => tr!("Deskew"),
            Stage::Content => tr!("Select Content"),
            Stage::Margins => tr!("Margins"),
            Stage::Output => tr!("Output"),
        }
    }

    /// The title in English, whose words `parse` takes in any language.
    fn english_title(self) -> &'static str {
        match self {
            Stage::Orientation => "Fix Orientation",
            Stage::Split => "Split Pages",
            Stage::Deskew => "Deskew",
            Stage::Content => "Select Content",
            Stage::Margins => "Margins",
            Stage::Output => "Output",
        }
    }

    pub fn number(self) -> usize {
        Self::ALL.iter().position(|&s| s == self).unwrap_or(0) + 1
    }

    /// The first two stages work on whole images, the others on pages.
    pub fn per_image(self) -> bool {
        matches!(self, Stage::Orientation | Stage::Split)
    }

    /// `1` to `6`, or a name such as `deskew`.
    pub fn parse(s: &str) -> Option<Stage> {
        let s = s.trim().to_ascii_lowercase();
        if let Ok(n) = s.parse::<usize>() {
            return Self::ALL.get(n.checked_sub(1)?).copied();
        }
        Self::ALL.into_iter().find(|st| {
            let t = st.english_title().to_ascii_lowercase();
            t == s || t.split(' ').any(|w| w == s)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_stages() {
        assert_eq!(Stage::parse("3"), Some(Stage::Deskew));
        assert_eq!(Stage::parse("content"), Some(Stage::Content));
        assert_eq!(Stage::parse("Split Pages"), Some(Stage::Split));
        assert_eq!(Stage::parse("0"), None);
        assert_eq!(Stage::parse("7"), None);
        for s in Stage::ALL {
            assert_eq!(Stage::parse(&s.number().to_string()), Some(s));
        }
    }
}
