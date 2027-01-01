//! What a PDF says of itself: its title and author, in its information dictionary, and the
//! language of its text, in its catalog.

use anyhow::{Result, ensure};

use crate::ocr::tesseract::split_languages;

/// `s` as a text string of a PDF: as it is in parentheses, or in UTF-16 when it has other
/// characters than those of ASCII.
pub(crate) fn text_string(s: &str) -> String {
    if s.bytes().all(|b| (0x20..0x7F).contains(&b)) {
        let escaped = s.replace('\\', "\\\\").replace('(', "\\(");
        return format!("({})", escaped.replace(')', "\\)"));
    }
    let units: String = s.encode_utf16().map(|u| format!("{u:04X}")).collect();
    format!("<FEFF{units}>")
}

/// A title or an author as it goes in a PDF: on one line, without spaces around it; nothing when
/// that leaves nothing.
pub(crate) fn one_line(s: &str) -> Option<String> {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    (!s.is_empty()).then_some(s)
}

/// The languages Tesseract reads that have a shorter code, with it.
const SHORTER_CODES: &str = "afr af amh am ara ar asm as aze az bel be ben bn bod bo bos bs bre br \
    bul bg cat ca ces cs cos co cym cy dan da deu de div dv dzo dz ell el eng en epo eo est et \
    eus eu fao fo fas fa fin fi fra fr frk de fry fy gla gd gle ga glg gl guj gu hat ht heb he \
    hin hi hrv hr hun hu hye hy iku iu ind id isl is ita it jav jv jpn ja kan kn kat ka kaz kk \
    khm km kir ky kor ko lao lo lat la lav lv lit lt ltz lb mal ml mar mr mkd mk mlt mt mon mn \
    mri mi msa ms mya my nep ne nld nl nor no oci oc ori or pan pa pol pl por pt pus ps que qu \
    ron ro rus ru san sa sin si slk sk slv sl snd sd spa es sqi sq srp sr sun su swa sw swe sv \
    tam ta tat tt tel te tgk tg tha th tir ti ton to tur tr uig ug ukr uk urd ur uzb uz vie vi \
    yid yi yor yo";

/// The language `s` as a PDF names it (BCP 47): `pt-BR` for `pt-BR` or `pt_BR`, and `pt` for
/// `por`, the name that Tesseract has for it.
pub fn language_tag(s: &str) -> Result<String> {
    let s = s.trim().replace('_', "-");
    let mut parts = s.split('-');
    let first = parts.next().unwrap_or_default().to_ascii_lowercase();
    let letters = |p: &str| p.bytes().all(|b| b.is_ascii_alphanumeric());
    ensure!(
        (2..=3).contains(&first.len())
            && first.bytes().all(|b| b.is_ascii_alphabetic())
            && s.split('-')
                .all(|p| (1..=8).contains(&p.len()) && letters(p)),
        "{s:?} is not a language: write it as in pt-BR, en or ja"
    );
    let codes: Vec<&str> = SHORTER_CODES.split_whitespace().collect();
    let first = match first.as_str() {
        "chi" => "zh",
        f => codes.chunks(2).find(|c| c[0] == f).map_or(f, |c| c[1]),
    };
    let mut tag = first.to_string();
    for part in parts {
        let part = match part.to_ascii_lowercase().as_str() {
            // The scripts in Tesseract's names, and its older forms of a language.
            "sim" => "Hans".into(),
            "tra" => "Hant".into(),
            "vert" | "old" => continue,
            // Scripts have four letters, countries two.
            p if p.len() == 4 => p[..1].to_ascii_uppercase() + &p[1..],
            p if p.len() == 2 => p.to_ascii_uppercase(),
            p => p.to_string(),
        };
        tag = format!("{tag}-{part}");
    }
    Ok(tag)
}

/// The language of a PDF whose text was read in `ocr_languages`: the first of them.
pub fn language_of_text(ocr_languages: &str) -> Option<String> {
    let first = split_languages(ocr_languages)
        .into_iter()
        .find(|l| !matches!(*l, "osd" | "equ") && !l.contains('/'))?;
    language_tag(first).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings() {
        assert_eq!(
            text_string("The (old) c:\\book"),
            "(The \\(old\\) c:\\\\book)"
        );
        assert_eq!(text_string("Manual Técnico"), {
            let units: Vec<String> = "Manual Técnico"
                .encode_utf16()
                .map(|u| format!("{u:04X}"))
                .collect();
            format!("<FEFF{}>", units.concat())
        });
        assert_eq!(text_string("本"), "<FEFF672C>");
        assert_eq!(one_line("  A\n title "), Some("A title".into()));
        assert_eq!(one_line(" \n"), None);
    }

    #[test]
    fn languages() {
        for (from, to) in [
            ("pt-BR", "pt-BR"),
            ("pt_br", "pt-BR"),
            ("por", "pt"),
            ("PT", "pt"),
            ("chi_sim", "zh-Hans"),
            ("chi_tra_vert", "zh-Hant"),
            ("srp_latn", "sr-Latn"),
            ("ita_old", "it"),
            ("grc", "grc"),
            ("en-GB-oed", "en-GB-oed"),
            (" ja ", "ja"),
        ] {
            assert_eq!(language_tag(from).unwrap(), to, "{from}");
        }
        for wrong in [
            "",
            "português",
            "English",
            "p",
            "pt BR",
            "pt--BR",
            "pt-",
            "123",
        ] {
            assert!(language_tag(wrong).is_err(), "{wrong}");
        }
        assert_eq!(language_of_text("osd+por+eng").as_deref(), Some("pt"));
        assert_eq!(language_of_text("script/Latin"), None);
        assert_eq!(language_of_text("").as_deref(), None);
        // Every code is there once, with its shorter form.
        let codes: Vec<&str> = SHORTER_CODES.split_whitespace().collect();
        assert!(codes.chunks(2).all(|c| c[0].len() == 3 && c[1].len() == 2));
        let mut long: Vec<&str> = codes.iter().step_by(2).copied().collect();
        long.dedup();
        assert_eq!(long.len() * 2, codes.len());
        assert!(long.is_sorted());
    }
}
