//! The fonts of the interface.
//!
//! The fonts built into egui cover Latin, Greek and Cyrillic, but not Chinese, Japanese or
//! Korean, which the name of a file or folder may have in any language of the interface. Fonts
//! for those are too big to build into the program (Noto Sans CJK has more than 16 MB), so they
//! come from the system: when no font of egui has a character, egui asks
//! `egui_system_font_provider`, which finds a font for it with the font fallback of the system
//! (DirectWrite, Core Text or fontconfig), maps its file into memory and adds it after egui's
//! fonts. The fonts of the system are listed on a thread from the start; no font file is opened
//! until a text needs a character egui lacks, and then only the one that has it.
//!
//! Chinese, Japanese and Korean share ideographs but draw many of them differently (Han
//! unification), so each has its own fonts. Those of the language of the interface are chosen
//! when it is one of the three, else those of the first of them among the languages of the
//! system. Where there is no font for a character, it shows as a box, as before.

use std::sync::Arc;

use eframe::egui;
use egui_system_font_provider::SystemFontProvider;

/// The fonts of the system that the interface falls back on.
pub struct SystemFonts {
    /// The language they are chosen for (a BCP 47 tag), or `None` for the default of the system.
    locale: Option<String>,
}

impl SystemFonts {
    /// Makes `ctx` look among the fonts of the system for the characters its own fonts lack,
    /// choosing them for the language of the interface `lang` (its code).
    pub fn install(ctx: &egui::Context, lang: &str) -> Self {
        let locale = font_locale(lang, &sys_locale::get_locales().collect::<Vec<_>>());
        set_provider(ctx, locale.as_deref());
        Self { locale }
    }

    /// After the language of the interface changed to `lang`: chooses the fonts again if it
    /// prefers other ones.
    pub fn follow(&mut self, ctx: &egui::Context, lang: &str) {
        let locale = font_locale(lang, &sys_locale::get_locales().collect::<Vec<_>>());
        if locale != self.locale {
            set_provider(ctx, locale.as_deref());
            self.locale = locale;
        }
    }
}

/// Replaces the font provider of `ctx`, and with it the fonts it found.
fn set_provider(ctx: &egui::Context, locale: Option<&str>) {
    log::debug!("System fonts for the language {locale:?}");
    let provider = SystemFontProvider::new().with_locale(locale);
    ctx.set_font_providers(vec![Arc::new(provider)]);
}

/// The language to choose the fonts of the system for: the language of the interface when it is
/// Chinese, Japanese or Korean, else the first of these among the languages of the system (in
/// order of preference), else the first language of the system (the choice of
/// `egui_system_font_provider` when it is given none).
fn font_locale(interface: &str, system: &[String]) -> Option<String> {
    let system: Vec<String> = system.iter().filter_map(|tag| bcp47(tag)).collect();
    std::iter::once(interface)
        .chain(system.iter().map(String::as_str))
        .find(|tag| is_cjk(tag))
        .or(system.first().map(String::as_str))
        .map(str::to_owned)
}

/// `ja-JP` for `ja_JP.UTF-8`; `None` for the locales `C` and `POSIX`, which name no language.
fn bcp47(tag: &str) -> Option<String> {
    let tag = tag.split(['.', '@']).next()?.replace('_', "-");
    let language = tag.split('-').next()?;
    (language.len() >= 2 && !language.eq_ignore_ascii_case("posix")).then_some(tag)
}

/// Whether the language of a tag is Chinese, Japanese or Korean.
fn is_cjk(tag: &str) -> bool {
    let language = tag.split(['-', '_']).next().unwrap_or_default();
    ["zh", "ja", "ko"]
        .iter()
        .any(|l| language.eq_ignore_ascii_case(l))
}

/// Whether the interface leaves `c` to the fonts of the system: the ideographs, kana, hangul and
/// bopomofo of Chinese, Japanese and Korean, with their punctuation and full-width forms. Every
/// other character must be in the fonts built into the program (a test checks the texts of the
/// interface). Ideographs beyond the first plane of Unicode are left out: many systems lack them.
#[cfg(test)]
pub fn from_system(c: char) -> bool {
    matches!(c,
        '\u{1100}'..='\u{11FF}' // Hangul Jamo
        | '\u{2E80}'..='\u{2FDF}' // CJK and Kangxi radicals
        | '\u{2FF0}'..='\u{2FFF}' // Ideographic description characters
        | '\u{3000}'..='\u{4DBF}' // CJK punctuation, kana, bopomofo, hangul jamo, CJK extension A…
        | '\u{4E00}'..='\u{9FFF}' // CJK unified ideographs
        | '\u{A960}'..='\u{A97F}' // Hangul Jamo Extended-A
        | '\u{AC00}'..='\u{D7FF}' // Hangul syllables, Hangul Jamo Extended-B
        | '\u{F900}'..='\u{FAFF}' // CJK compatibility ideographs
        | '\u{FE10}'..='\u{FE1F}' // Vertical forms
        | '\u{FE30}'..='\u{FE4F}' // CJK compatibility forms
        | '\u{FF00}'..='\u{FFEF}' // Half-width and full-width forms
    )
}

/// Whether `ctx` has fonts for Chinese, Japanese and Korean: those of the system, where it has
/// them, as Windows and macOS do (and Linux with Noto Sans CJK, for example).
#[cfg(test)]
pub fn has_cjk(ctx: &egui::Context) -> bool {
    let font = egui::FontId::proportional(14.0);
    "日あ한"
        .chars()
        .all(|c| ctx.fonts_mut(|f| f.has_glyph(&font, c)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names of files and folders in Chinese, Japanese and Korean.
    const NAMES: [&str; 5] = [
        "日本語のファイル名.tif",
        "扫描的书/第一章",
        "掃描的書籍（第二冊）",
        "한국어 스캔 폴더",
        "「全角」、。・ー〜",
    ];

    #[test]
    fn chooses_the_language_of_the_fonts() {
        let locale = |interface: &str, system: &[&str]| {
            let system: Vec<String> = system.iter().map(|t| t.to_string()).collect();
            font_locale(interface, &system)
        };
        // The interface when it is Chinese, Japanese or Korean.
        assert_eq!(locale("ja", &["zh-CN"]).as_deref(), Some("ja"));
        assert_eq!(locale("zh-TW", &[]).as_deref(), Some("zh-TW"));
        assert_eq!(locale("ko", &["en-US"]).as_deref(), Some("ko"));
        // Else the first of them the system prefers, or the first language of the system.
        let system = ["pt-BR", "ja_JP.UTF-8", "zh-CN"];
        assert_eq!(locale("en", &system).as_deref(), Some("ja-JP"));
        assert_eq!(locale("pt-BR", &["de-DE", "en"]).as_deref(), Some("de-DE"));
        assert_eq!(locale("en", &["C", "POSIX"]), None);
        assert_eq!(locale("en", &[]), None);
    }

    #[test]
    fn leaves_cjk_to_the_system() {
        for c in NAMES.concat().chars().filter(|c| !c.is_ascii()) {
            assert!(from_system(c), "U+{:04X}", c as u32);
        }
        // Escaped, those egui lacks: the test of the texts of the interface reads the code.
        let others = ['\u{2192}', '\u{2160}', '\u{4DC0}', '\u{A000}', '\u{1F600}'];
        for c in "ãçéßøЖжΩω€“”…·×°Å".chars().chain(others) {
            assert!(!from_system(c), "U+{:04X}", c as u32);
        }
    }

    /// Whether every system of the kind has fonts for Chinese, Japanese and Korean, as Windows
    /// and macOS do; others may have none, or fonts for some of them only, or one for all three.
    const ALWAYS_CJK: bool = cfg!(any(windows, target_os = "macos"));

    fn no_cjk_fonts() {
        if ALWAYS_CJK {
            panic!("no font of the system for Chinese, Japanese and Korean");
        }
        eprintln!("skipped: no font of the system for Chinese, Japanese and Korean");
    }

    /// egui has no fonts for Chinese, Japanese or Korean; the system does.
    #[test]
    fn cjk_from_the_fonts_of_the_system() {
        let font = egui::FontId::proportional(14.0);
        let mono = egui::FontId::monospace(14.0);
        let ctx = egui::Context::default();
        assert!(!ctx.fonts_mut(|f| f.has_glyph(&font, '日')));

        let ctx = egui::Context::default();
        SystemFonts::install(&ctx, "en");
        if !has_cjk(&ctx) {
            return no_cjk_fonts();
        }
        let mut missing = Vec::new();
        for name in NAMES {
            for c in name.chars() {
                if !ctx.fonts_mut(|f| f.has_glyph(&font, c) && f.has_glyph(&mono, c)) {
                    missing.push(format!("U+{:04X} in {name:?}", c as u32));
                }
            }
        }
        if !missing.is_empty() {
            let missing = missing.join(", ");
            if ALWAYS_CJK {
                panic!("no glyph for {missing}");
            }
            eprintln!("no glyph for {missing}");
        }
    }

    /// The same ideograph comes from a Japanese font in Japanese and a Chinese one in Chinese.
    #[test]
    fn han_unification() {
        let font = egui::FontId::proportional(14.0);
        let font_for = |lang: &str, c: char| {
            let ctx = egui::Context::default();
            SystemFonts::install(&ctx, lang);
            ctx.fonts_mut(|f| {
                f.has_glyph(&font, c)
                    .then(|| f.discovered_fonts().last().map(|i| i.name.clone()))
                    .flatten()
            })
        };
        let (Some(ja), Some(zh), Some(ko)) = (
            font_for("ja", '直'),
            font_for("zh-CN", '直'),
            font_for("ko", '한'),
        ) else {
            return no_cjk_fonts();
        };
        eprintln!("ja: {ja}, zh-CN: {zh}, ko: {ko}");
        if ALWAYS_CJK {
            assert_ne!(ja, zh);
        }
    }

    #[test]
    fn follows_the_language() {
        let ctx = egui::Context::default();
        let mut fonts = SystemFonts::install(&ctx, "ja");
        assert_eq!(fonts.locale.as_deref(), Some("ja"));
        fonts.follow(&ctx, "zh-TW");
        assert_eq!(fonts.locale.as_deref(), Some("zh-TW"));
    }
}
