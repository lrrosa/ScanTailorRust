//! Translations of the interface.
//!
//! The code writes its texts in English, and each one is the key of its translation in a
//! gettext catalog (`po/<language>.po`) built into the program. `tr!("Open Project…")` gives
//! the text in the language of the interface, or in English when it has no translation. Values
//! are filled in by name, as in `tr!("Saved {path}", path = p.display())`, since a translation
//! may put them in another order. `trc!` gives a context to an English text that a language
//! may translate in two ways (gettext's `msgctxt`), and `trn!` picks the form of a text for a
//! count, which fills in `{n}` (gettext's `msgid_plural`).
//!
//! To add a language, copy `po/scantailor-gui.pot` to `po/<code>.po`, translate it (Poedit and
//! the like edit these files), and add it to [`LANGUAGES`]. The tests check that each catalog
//! translates every text of the code, with the same `{names}`, in characters the fonts of the
//! interface have (egui's, and the fonts of the system for Chinese, Japanese and Korean: see
//! `fonts.rs`), and that the template is up to date.

use std::collections::HashMap;
use std::fmt::{Display, Write as _};
use std::ops::RangeInclusive;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A language of the interface.
pub struct Language {
    /// Its tag (BCP 47), as `--lang` takes it.
    pub code: &'static str,
    /// Its name in itself, as the menu shows it.
    pub name: &'static str,
    /// Its catalog; empty for English, the language of the code.
    po: &'static str,
    /// The form a count takes: the index of `msgstr[]`, as the `plural` expression in the
    /// header of the catalog.
    plural: fn(u64) -> usize,
    decimal_point: char,
}

pub const LANGUAGES: &[Language] = &[
    Language {
        code: "en",
        name: "English",
        po: "",
        plural: |n| usize::from(n != 1),
        decimal_point: '.',
    },
    Language {
        code: "bg",
        name: "Български",
        po: include_str!("../po/bg.po"),
        plural: |n| usize::from(n != 1),
        decimal_point: ',',
    },
    Language {
        code: "cs",
        name: "Čeština",
        po: include_str!("../po/cs.po"),
        plural: one_few_many,
        decimal_point: ',',
    },
    Language {
        code: "de",
        name: "Deutsch",
        po: include_str!("../po/de.po"),
        plural: |n| usize::from(n != 1),
        decimal_point: ',',
    },
    Language {
        code: "es",
        name: "Español",
        po: include_str!("../po/es.po"),
        plural: |n| usize::from(n != 1),
        decimal_point: ',',
    },
    Language {
        code: "fr",
        name: "Français",
        po: include_str!("../po/fr.po"),
        plural: |n| usize::from(n > 1),
        decimal_point: ',',
    },
    Language {
        code: "hr",
        name: "Hrvatski",
        po: include_str!("../po/hr.po"),
        plural: by_last_digits,
        decimal_point: ',',
    },
    Language {
        code: "it",
        name: "Italiano",
        po: include_str!("../po/it.po"),
        plural: |n| usize::from(n != 1),
        decimal_point: ',',
    },
    Language {
        code: "ja",
        name: "日本語",
        po: include_str!("../po/ja.po"),
        // One form for every count, as in Korean and Chinese.
        plural: |_| 0,
        decimal_point: '.',
    },
    Language {
        code: "ko",
        name: "한국어",
        po: include_str!("../po/ko.po"),
        plural: |_| 0,
        decimal_point: '.',
    },
    Language {
        code: "pl",
        name: "Polski",
        po: include_str!("../po/pl.po"),
        // One for 1 alone; a few for 2–4, 22–24…; many for the rest, 12–14 and 21 included.
        plural: |n| {
            if n == 1 {
                0
            } else if (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100)) {
                1
            } else {
                2
            }
        },
        decimal_point: ',',
    },
    Language {
        code: "pt-BR",
        name: "Português (Brasil)",
        po: include_str!("../po/pt_BR.po"),
        plural: |n| usize::from(n > 1),
        decimal_point: ',',
    },
    Language {
        code: "ru",
        name: "Русский",
        po: include_str!("../po/ru.po"),
        plural: by_last_digits,
        decimal_point: ',',
    },
    Language {
        code: "sk",
        name: "Slovenčina",
        po: include_str!("../po/sk.po"),
        plural: one_few_many,
        decimal_point: ',',
    },
    Language {
        code: "uk",
        name: "Українська",
        po: include_str!("../po/uk.po"),
        plural: by_last_digits,
        decimal_point: ',',
    },
    Language {
        code: "zh-CN",
        name: "简体中文",
        po: include_str!("../po/zh_CN.po"),
        plural: |_| 0,
        decimal_point: '.',
    },
    Language {
        code: "zh-TW",
        name: "繁體中文",
        po: include_str!("../po/zh_TW.po"),
        plural: |_| 0,
        decimal_point: '.',
    },
];

/// The plural forms of Russian, Ukrainian and Croatian: one for 1, 21, 31…; a few for 2–4,
/// 22–24…; many for the rest, 11–14 included.
fn by_last_digits(n: u64) -> usize {
    if n % 10 == 1 && n % 100 != 11 {
        0
    } else if (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100)) {
        1
    } else {
        2
    }
}

/// The plural forms of Czech and Slovak: one for 1, a few for 2–4, many for the rest.
fn one_few_many(n: u64) -> usize {
    match n {
        1 => 0,
        2..=4 => 1,
        _ => 2,
    }
}

const COUNT: usize = LANGUAGES.len();
/// The catalogs, read when first used.
static CATALOGS: [OnceLock<Catalog>; COUNT] = [const { OnceLock::new() }; COUNT];
/// The language of the interface: an index of `LANGUAGES`.
static CURRENT: AtomicUsize = AtomicUsize::new(0);

/// The language of the interface.
pub fn current() -> &'static Language {
    &LANGUAGES[CURRENT.load(Ordering::Relaxed)]
}

pub fn set_language(lang: &Language) {
    if let Some(i) = LANGUAGES.iter().position(|l| l.code == lang.code) {
        CURRENT.store(i, Ordering::Relaxed);
    }
}

/// The language for a tag such as `pt-BR` or `pt_BR.UTF-8`: the same one, or else one of the
/// same language from another country. Chinese goes by its script (see `chinese`).
pub fn find(tag: &str) -> Option<&'static Language> {
    let tag = tag
        .split(['.', '@'])
        .next()
        .unwrap_or_default()
        .replace('_', "-")
        .to_ascii_lowercase();
    let primary = |t: &str| t.split('-').next().unwrap_or_default().to_string();
    if tag.is_empty() {
        return None;
    }
    let tag = chinese(&tag).map_or(tag, str::to_owned);
    LANGUAGES
        .iter()
        .find(|l| l.code.eq_ignore_ascii_case(&tag))
        .or_else(|| {
            LANGUAGES
                .iter()
                .find(|l| primary(&l.code.to_ascii_lowercase()) == primary(&tag))
        })
}

/// The Chinese of a tag (lower case, with `-`): `zh-tw` for the traditional characters, those of
/// the script `Hant` and of Taiwan, Hong Kong and Macau, else `zh-cn` for the simplified ones
/// (`zh`, `zh-Hans`, Singapore…). `None` when the tag is not Chinese.
fn chinese(tag: &str) -> Option<&'static str> {
    let mut parts = tag.split('-');
    if parts.next() != Some("zh") {
        return None;
    }
    let parts: Vec<&str> = parts.collect();
    let script = |s: &[&str]| parts.iter().any(|p| s.contains(p));
    let traditional = !script(&["hans", "chs"]) && script(&["hant", "cht", "tw", "hk", "mo"]);
    Some(if traditional { "zh-tw" } else { "zh-cn" })
}

/// The language the system prefers among ours, or English.
pub fn system() -> &'static Language {
    static SYSTEM: OnceLock<&'static Language> = OnceLock::new();
    SYSTEM.get_or_init(|| {
        sys_locale::get_locales()
            .find_map(|tag| find(&tag))
            .unwrap_or(&LANGUAGES[0])
    })
}

// ---- texts -------------------------------------------------------------------------------------

/// The translation of `id` in the language of the interface, or `id`.
pub fn text(context: &'static str, id: &'static str) -> &'static str {
    translation(context, id, None).unwrap_or(id)
}

/// The form of a text for the count `n`.
pub fn plural(one: &'static str, other: &'static str, n: u64) -> &'static str {
    translation("", one, Some(n)).unwrap_or(if n == 1 { one } else { other })
}

fn translation(context: &str, id: &str, n: Option<u64>) -> Option<&'static str> {
    translation_in(CURRENT.load(Ordering::Relaxed), context, id, n)
}

/// The translation of `id` in `LANGUAGES[i]`: its form for the count `n`, if given.
fn translation_in(i: usize, context: &str, id: &str, n: Option<u64>) -> Option<&'static str> {
    let lang = &LANGUAGES[i];
    if lang.po.is_empty() {
        return None;
    }
    let catalog: &'static Catalog = CATALOGS[i].get_or_init(|| Catalog::load(lang));
    let form = catalog.forms(context, id)?.get(n.map_or(0, lang.plural))?;
    (!form.is_empty()).then_some(form.as_str())
}

/// `template` with each `{name}` replaced by its value; names without one are left as they are.
pub fn fill(template: &str, values: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}').map(|c| open + c) else {
            break;
        };
        out.push_str(&rest[..open]);
        let name = &rest[open + 1..close];
        match values.iter().find(|(n, _)| *n == name) {
            Some((_, value)) => {
                let _ = write!(out, "{value}");
            }
            None => out.push_str(&rest[open..=close]),
        }
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    out
}

/// The text in the language of the interface, its `{name}`s filled in with the values given as
/// `name = value`.
macro_rules! tr {
    ($text:literal $(,)?) => {
        $crate::i18n::text("", $text)
    };
    ($text:literal, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::i18n::fill(
            $crate::i18n::text("", $text),
            &[$((stringify!($name), &$value as &dyn ::std::fmt::Display)),+],
        )
    };
}

/// As [`tr!`], for an English text with a context: what tells it apart from the same English
/// text with another meaning.
macro_rules! trc {
    ($context:literal, $text:literal $(,)?) => {
        $crate::i18n::text($context, $text)
    };
    ($context:literal, $text:literal, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::i18n::fill(
            $crate::i18n::text($context, $text),
            &[$((stringify!($name), &$value as &dyn ::std::fmt::Display)),+],
        )
    };
}

/// The form of a text for the count `n`, which fills in its `{n}`; other values as in [`tr!`].
macro_rules! trn {
    ($one:literal, $other:literal, $n:expr $(, $name:ident = $value:expr)* $(,)?) => {{
        let n = $n;
        $crate::i18n::fill(
            $crate::i18n::plural($one, $other, n as u64),
            &[
                ("n", &n as &dyn ::std::fmt::Display)
                $(, (stringify!($name), &$value as &dyn ::std::fmt::Display))*
            ],
        )
    }};
}

pub(crate) use {tr, trc, trn};

// ---- numbers -----------------------------------------------------------------------------------

/// `x` with `places` decimals, written in the way of the language.
pub fn decimal(x: f64, places: usize) -> String {
    localized(format!("{x:.places$}"), current().decimal_point)
}

/// As [`decimal`], with a sign.
pub fn signed(x: f64, places: usize) -> String {
    localized(format!("{x:+.places$}"), current().decimal_point)
}

/// The number formatter of egui (`Style::number_formatter`), in the way of the language.
pub fn format_number(x: f64, decimals: RangeInclusive<usize>) -> String {
    localized(
        eframe::egui::emath::format_with_decimals_in_range(x, decimals),
        current().decimal_point,
    )
}

/// Reads a number typed with either decimal separator, for the `custom_parser` of the
/// `DragValue`s with decimals.
pub fn parse_number(text: &str) -> Option<f64> {
    let text: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '−' => '-',
            ',' => '.',
            c => c,
        })
        .collect();
    text.parse().ok()
}

fn localized(number: String, point: char) -> String {
    if point == '.' {
        number
    } else {
        number.replace('.', point.encode_utf8(&mut [0; 4]))
    }
}

// ---- catalogs ----------------------------------------------------------------------------------

#[derive(Default)]
struct Catalog {
    /// The translations by context (empty for none) and English text: one text, or one for
    /// each form of a count.
    messages: HashMap<String, HashMap<String, Vec<String>>>,
}

impl Catalog {
    fn load(lang: &Language) -> Self {
        match parse_po(lang.po) {
            Ok(entries) => Self::new(entries),
            Err(e) => {
                log::error!("cannot read the {} translation: {e}", lang.code);
                Self::default()
            }
        }
    }

    fn new(entries: Vec<Entry>) -> Self {
        let mut messages: HashMap<String, HashMap<String, Vec<String>>> = HashMap::new();
        for e in entries {
            if e.id.is_empty() || e.fuzzy || e.forms.iter().all(String::is_empty) {
                continue;
            }
            messages.entry(e.context).or_default().insert(e.id, e.forms);
        }
        Self { messages }
    }

    fn forms(&self, context: &str, id: &str) -> Option<&[String]> {
        self.messages.get(context)?.get(id).map(Vec::as_slice)
    }
}

/// An entry of a catalog. The header is the entry with an empty id.
#[derive(Clone, Debug, Default, PartialEq)]
struct Entry {
    /// The context (`msgctxt`); empty for none.
    context: String,
    id: String,
    plural_id: Option<String>,
    /// The translation (`msgstr`), or one for each form of a count (`msgstr[i]`); empty when
    /// not translated.
    forms: Vec<String>,
    /// Marked as needing a review: not used.
    fuzzy: bool,
}

/// Reads a catalog (a gettext PO file).
fn parse_po(text: &str) -> Result<Vec<Entry>, String> {
    // The keywords with their texts, the continuation lines joined, and the fuzzy flags.
    let mut items: Vec<(usize, &str, String)> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let (n, line) = (i + 1, line.trim());
        if let Some(flags) = line.strip_prefix("#,") {
            if flags.split(',').any(|f| f.trim() == "fuzzy") {
                items.push((n, "fuzzy", String::new()));
            }
        } else if line.is_empty() || line.starts_with('#') {
            // Comments, and the obsolete entries (`#~`).
        } else if line.starts_with('"') {
            let s = unquote(line).map_err(|e| format!("line {n}: {e}"))?;
            match items.last_mut() {
                Some((_, keyword, text)) if *keyword != "fuzzy" => text.push_str(&s),
                _ => return Err(format!("line {n}: a text out of place")),
            }
        } else {
            let (keyword, rest) = line
                .split_once(char::is_whitespace)
                .ok_or_else(|| format!("line {n}: a keyword without a text"))?;
            let s = unquote(rest.trim()).map_err(|e| format!("line {n}: {e}"))?;
            items.push((n, keyword, s));
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    enum At {
        Start,
        Context,
        Id,
        Plural,
        Str,
    }
    let mut entries = Vec::new();
    let mut entry = Entry::default();
    let mut at = At::Start;
    let mut fuzzy = false;
    for (n, keyword, s) in items {
        // A msgctxt starts an entry, and so does a msgid that does not follow one.
        let starts = match keyword {
            "fuzzy" => {
                fuzzy = true;
                continue;
            }
            "msgctxt" => true,
            "msgid" => at != At::Context,
            _ => false,
        };
        if starts {
            match at {
                At::Start => {}
                At::Str => entries.push(std::mem::take(&mut entry)),
                _ => return Err(format!("line {n}: the entry before has no msgstr")),
            }
            entry.fuzzy = std::mem::take(&mut fuzzy);
        }
        at = match (keyword, at) {
            ("msgctxt", _) => {
                entry.context = s;
                At::Context
            }
            ("msgid", _) => {
                entry.id = s;
                At::Id
            }
            ("msgid_plural", At::Id) => {
                entry.plural_id = Some(s);
                At::Plural
            }
            ("msgstr", At::Id) => {
                entry.forms = vec![s];
                At::Str
            }
            (k, At::Plural | At::Str)
                if entry.plural_id.is_some() && k == format!("msgstr[{}]", entry.forms.len()) =>
            {
                entry.forms.push(s);
                At::Str
            }
            (k, _) => return Err(format!("line {n}: {k} out of place")),
        };
    }
    match at {
        At::Start => {}
        At::Str => entries.push(entry),
        _ => return Err("the last entry has no msgstr".into()),
    }
    Ok(entries)
}

/// The value of a quoted text of a catalog.
fn unquote(s: &str) -> Result<String, String> {
    let inner = s
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or("expected a text in quotes")?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push(match chars.next() {
                Some('n') => '\n',
                Some('t') => '\t',
                Some('r') => '\r',
                Some('"') => '"',
                Some('\\') => '\\',
                other => return Err(format!("unknown escape \\{}", other.unwrap_or(' '))),
            }),
            '"' => return Err("a quote inside the text".into()),
            c => out.push(c),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    use eframe::egui;

    use super::*;
    use crate::fonts;

    const TEMPLATE: &str = "po/scantailor-gui.pot";
    const TEMPLATE_HEADER: &str = r#"# Template of the translations of the ScanTailor desktop application.
# This file is distributed under the same license as ScanTailor (GPL-3.0-or-later).
# A test writes it from the code: SCANTAILOR_UPDATE_POT=1 cargo test -p scantailor-gui template
#
#, fuzzy
msgid ""
msgstr ""
"Project-Id-Version: scantailor-gui\n"
"Language: \n"
"MIME-Version: 1.0\n"
"Content-Type: text/plain; charset=UTF-8\n"
"Content-Transfer-Encoding: 8bit\n"
"Plural-Forms: nplurals=INTEGER; plural=EXPRESSION;\n"
"#;

    /// A text the code asks to translate.
    #[derive(Debug)]
    struct Text {
        context: String,
        id: String,
        plural: Option<String>,
        /// The files it is in.
        files: Vec<String>,
    }

    /// The source files: their names and contents.
    fn sources() -> Vec<(String, String)> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "rs"))
            .collect();
        paths.sort();
        paths
            .into_iter()
            .map(|p| {
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                (
                    name,
                    std::fs::read_to_string(&p).unwrap().replace("\r\n", "\n"),
                )
            })
            .collect()
    }

    /// The value of the string literal at the start of `s` (after spaces), and what follows.
    fn literal(s: &str) -> Option<(String, &str)> {
        let body = s.trim_start().strip_prefix('"')?;
        let mut out = String::new();
        let mut chars = body.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => return Some((out, &body[i + 1..])),
                '\\' => match chars.next()?.1 {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    '0' => out.push('\0'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    '\'' => out.push('\''),
                    'u' => {
                        let hex: String = chars
                            .by_ref()
                            .map(|(_, c)| c)
                            .skip(1)
                            .take_while(|&c| c != '}')
                            .collect();
                        out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                    }
                    '\n' => {
                        // A line continuation: the line break and the indentation are left out.
                        while chars.peek().is_some_and(|(_, c)| c.is_whitespace()) {
                            chars.next();
                        }
                    }
                    _ => return None,
                },
                c => out.push(c),
            }
        }
        None
    }

    /// The first two literals of the arguments of a macro.
    fn two_literals(args: &str) -> Option<(String, String)> {
        let (a, rest) = literal(args)?;
        let (b, _) = literal(rest.trim_start().strip_prefix(',')?)?;
        Some((a, b))
    }

    /// The texts of `tr!`, `trc!` and `trn!` in the code, in the order they come in.
    fn texts_in_code() -> Vec<Text> {
        let mut texts: Vec<Text> = Vec::new();
        for (file, source) in sources() {
            if file == "i18n.rs" {
                continue;
            }
            // Comments may name the macros.
            let code = source
                .lines()
                .map(|l| {
                    if l.trim_start().starts_with("//") {
                        ""
                    } else {
                        l
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            for (at, _) in code.match_indices("tr") {
                if code[..at]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
                {
                    continue;
                }
                let call = &code[at..];
                let texts_of_call = if let Some(args) = call.strip_prefix("tr!(") {
                    literal(args).map(|(id, _)| (String::new(), id, None))
                } else if let Some(args) = call.strip_prefix("trc!(") {
                    two_literals(args).map(|(context, id)| (context, id, None))
                } else if let Some(args) = call.strip_prefix("trn!(") {
                    two_literals(args).map(|(one, other)| (String::new(), one, Some(other)))
                } else {
                    continue;
                };
                let line = code[..at].lines().count();
                let Some((context, id, plural)) = texts_of_call else {
                    panic!("{file}:{line}: the macro takes literal texts");
                };
                match texts
                    .iter_mut()
                    .find(|t| t.context == context && t.id == id)
                {
                    Some(t) => {
                        assert_eq!(
                            t.plural, plural,
                            "{file}:{line}: {id:?} is used with two plurals"
                        );
                        if !t.files.contains(&file) {
                            t.files.push(file.clone());
                        }
                    }
                    None => texts.push(Text {
                        context,
                        id,
                        plural,
                        files: vec![file.clone()],
                    }),
                }
            }
        }
        texts
    }

    /// A text in quotes, as in a catalog.
    fn quote(s: &str) -> String {
        let mut out = String::from("\"");
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    /// A keyword with its text, split after each line break as the gettext tools write it.
    fn field(keyword: &str, s: &str) -> String {
        let lines: Vec<&str> = s.split_inclusive('\n').collect();
        if lines.len() <= 1 {
            return format!("{keyword} {}\n", quote(s));
        }
        let mut out = format!("{keyword} \"\"\n");
        for l in lines {
            out.push_str(&quote(l));
            out.push('\n');
        }
        out
    }

    fn template(texts: &[Text]) -> String {
        let mut out = String::from(TEMPLATE_HEADER);
        for t in texts {
            out.push_str(&format!("\n#: {}\n", t.files.join(" ")));
            if !t.context.is_empty() {
                out.push_str(&field("msgctxt", &t.context));
            }
            out.push_str(&field("msgid", &t.id));
            match &t.plural {
                Some(p) => {
                    out.push_str(&field("msgid_plural", p));
                    out.push_str("msgstr[0] \"\"\nmsgstr[1] \"\"\n");
                }
                None => out.push_str("msgstr \"\"\n"),
            }
        }
        out
    }

    /// The `{names}` of a text.
    fn names(s: &str) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        let mut rest = s;
        while let Some(open) = rest.find('{') {
            rest = &rest[open + 1..];
            if let Some(close) = rest.find('}') {
                let name = &rest[..close];
                if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    names.insert(name.to_string());
                }
                rest = &rest[close + 1..];
            }
        }
        names
    }

    /// The number of forms of a count, from the header of a catalog.
    fn nplurals(header: &str) -> Option<usize> {
        let forms = header
            .lines()
            .find_map(|l| l.strip_prefix("Plural-Forms:"))?;
        forms
            .split(';')
            .find_map(|p| p.trim().strip_prefix("nplurals="))?
            .trim()
            .parse()
            .ok()
    }

    #[test]
    fn reads_catalogs() {
        let po = r#"# A comment
msgid ""
msgstr ""
"Plural-Forms: nplurals=2; plural=(n > 1);\n"

#: app.rs
msgid "Open"
msgstr "Abrir"

#, fuzzy
msgid "Old"
msgstr "Velho"

msgctxt "layout"
msgid "Automatic"
msgstr "Automático"

msgid "{n} page"
msgid_plural "{n} pages"
msgstr[0] "{n} página"
msgstr[1] "{n} páginas"

msgid ""
"Two\n"
"lines \"quoted\""
msgstr "Duas\nlinhas"

#~ msgid "Gone"
#~ msgstr "Ido"
"#;
        let entries = parse_po(po).unwrap();
        assert_eq!(entries.len(), 6);
        assert_eq!(nplurals(&entries[0].forms[0]), Some(2));
        assert_eq!(entries[1].forms, ["Abrir"]);
        assert!(entries[2].fuzzy && !entries[1].fuzzy && !entries[3].fuzzy);
        assert_eq!(entries[3].context, "layout");
        assert_eq!(entries[4].plural_id.as_deref(), Some("{n} pages"));
        assert_eq!(entries[4].forms, ["{n} página", "{n} páginas"]);
        assert_eq!(entries[5].id, "Two\nlines \"quoted\"");
        let catalog = Catalog::new(entries);
        assert_eq!(catalog.forms("", "Open"), Some(&["Abrir".to_string()][..]));
        assert_eq!(catalog.forms("", "Old"), None);
        assert_eq!(catalog.forms("", "Automatic"), None);
        assert!(catalog.forms("layout", "Automatic").is_some());

        assert!(parse_po("msgid \"a\"\n").is_err());
        assert!(parse_po("msgstr \"a\"\n").is_err());
        assert!(parse_po("msgid \"a\"\nmsgstr[0] \"b\"\n").is_err());
        assert!(parse_po("msgid \"a\nmsgstr \"b\"\n").is_err());
    }

    #[test]
    fn looks_up_translations() {
        let pt = LANGUAGES.iter().position(|l| l.code == "pt-BR").unwrap();
        let t = |context, id, n| translation_in(pt, context, id, n);
        assert_eq!(t("", "Open Project…", None), Some("Abrir projeto…"));
        assert_eq!(t("layout", "Automatic", None), Some("Automático"));
        assert_eq!(t("", "Automatic", None), Some("Automática"));
        assert_eq!(t("", "{n} page", Some(0)), Some("{n} página"));
        assert_eq!(t("", "{n} page", Some(1)), Some("{n} página"));
        assert_eq!(t("", "{n} page", Some(2)), Some("{n} páginas"));
        assert_eq!(t("", "not a text of the interface", None), None);
        // English is the language of the code.
        assert_eq!(translation_in(0, "", "Open Project…", None), None);
    }

    #[test]
    fn polish_plurals() {
        let pl = LANGUAGES.iter().position(|l| l.code == "pl").unwrap();
        let page = |n| translation_in(pl, "", "{n} page", Some(n)).unwrap();
        for (n, form) in [
            (0, "{n} stron"),
            (1, "{n} strona"),
            (2, "{n} strony"),
            (4, "{n} strony"),
            (5, "{n} stron"),
            (12, "{n} stron"),
            (21, "{n} stron"),
            (22, "{n} strony"),
            (101, "{n} stron"),
            (112, "{n} stron"),
            (122, "{n} strony"),
        ] {
            assert_eq!(page(n), form, "n = {n}");
        }
    }

    #[test]
    fn russian_plurals() {
        let ru = LANGUAGES.iter().position(|l| l.code == "ru").unwrap();
        let page = |n| translation_in(ru, "", "{n} page", Some(n)).unwrap();
        for (n, form) in [
            (0, "{n} страниц"),
            (1, "{n} страница"),
            (2, "{n} страницы"),
            (4, "{n} страницы"),
            (5, "{n} страниц"),
            (11, "{n} страниц"),
            (12, "{n} страниц"),
            (14, "{n} страниц"),
            (21, "{n} страница"),
            (22, "{n} страницы"),
            (25, "{n} страниц"),
            (101, "{n} страница"),
            (111, "{n} страниц"),
            (112, "{n} страниц"),
            (122, "{n} страницы"),
        ] {
            assert_eq!(page(n), form, "n = {n}");
        }
    }

    #[test]
    fn ukrainian_and_croatian_plurals_go_as_russian_ones() {
        for (code, [one, few, many]) in [
            ("uk", ["{n} помилка:", "{n} помилки:", "{n} помилок:"]),
            ("hr", ["{n} pogreška:", "{n} pogreške:", "{n} pogrešaka:"]),
        ] {
            let i = LANGUAGES.iter().position(|l| l.code == code).unwrap();
            for (n, form) in [
                (0, many),
                (1, one),
                (2, few),
                (4, few),
                (5, many),
                (11, many),
                (14, many),
                (21, one),
                (22, few),
                (111, many),
                (122, few),
            ] {
                let errors = translation_in(i, "", "{n} error:", Some(n));
                assert_eq!(errors, Some(form), "{code}, n = {n}");
            }
        }
    }

    #[test]
    fn czech_and_slovak_plurals() {
        for (code, [one, few, many]) in [
            ("cs", ["{n} strana", "{n} strany", "{n} stran"]),
            ("sk", ["{n} strana", "{n} strany", "{n} strán"]),
        ] {
            let i = LANGUAGES.iter().position(|l| l.code == code).unwrap();
            // Only 2–4 take the second form: not 22–24, unlike in Polish and Russian.
            for (n, form) in [
                (0, many),
                (1, one),
                (2, few),
                (4, few),
                (5, many),
                (11, many),
                (21, many),
                (22, many),
                (101, many),
            ] {
                let pages = translation_in(i, "", "{n} page", Some(n));
                assert_eq!(pages, Some(form), "{code}, n = {n}");
            }
        }
    }

    #[test]
    fn bulgarian_plurals() {
        let bg = LANGUAGES.iter().position(|l| l.code == "bg").unwrap();
        let page = |n| translation_in(bg, "", "{n} page", Some(n)).unwrap();
        assert_eq!(page(1), "{n} страница");
        for n in [0, 2, 5, 11, 21, 101] {
            assert_eq!(page(n), "{n} страници", "n = {n}");
        }
    }

    #[test]
    fn one_form_in_chinese_japanese_and_korean() {
        for (code, form) in [
            ("ja", "{n}ページ"),
            ("ko", "{n}페이지"),
            ("zh-CN", "{n} 页"),
            ("zh-TW", "{n} 頁"),
        ] {
            let i = LANGUAGES.iter().position(|l| l.code == code).unwrap();
            for n in [0, 1, 2, 5, 21, 101] {
                let page = translation_in(i, "", "{n} page", Some(n));
                assert_eq!(page, Some(form), "{code}, n = {n}");
            }
            assert_eq!(LANGUAGES[i].decimal_point, '.');
        }
    }

    #[test]
    fn fills_in_values() {
        assert_eq!(
            fill("{done} of {total}", &[("total", &10), ("done", &3)]),
            "3 of 10"
        );
        assert_eq!(fill("{a} {unknown} {", &[("a", &"x")]), "x {unknown} {");
        assert_eq!(fill("“{name}”?", &[("name", &"Ü")]), "“Ü”?");
    }

    #[test]
    fn finds_languages() {
        let code = |tag: &str| find(tag).map(|l| l.code);
        assert_eq!(code("pt-BR"), Some("pt-BR"));
        assert_eq!(code("pt_BR.UTF-8"), Some("pt-BR"));
        assert_eq!(code("pt-PT"), Some("pt-BR"));
        assert_eq!(code("en-US"), Some("en"));
        assert_eq!(code("es-MX"), Some("es"));
        assert_eq!(code("de_AT.UTF-8"), Some("de"));
        assert_eq!(code("ru-RU"), Some("ru"));
        assert_eq!(code("fr-CA"), Some("fr"));
        assert_eq!(code("it_CH.UTF-8"), Some("it"));
        assert_eq!(code("pl-PL"), Some("pl"));
        assert_eq!(code("ja_JP.UTF-8"), Some("ja"));
        assert_eq!(code("ko-KR"), Some("ko"));
        assert_eq!(code("bg-BG"), Some("bg"));
        assert_eq!(code("cs_CZ.UTF-8"), Some("cs"));
        assert_eq!(code("hr-HR"), Some("hr"));
        assert_eq!(code("sk-SK"), Some("sk"));
        assert_eq!(code("uk_UA.UTF-8"), Some("uk"));
        // Chinese by its script: traditional in Taiwan, Hong Kong and Macau.
        for tag in [
            "zh",
            "zh-CN",
            "zh_CN.UTF-8",
            "zh-SG",
            "zh-Hans",
            "zh-Hans-HK",
        ] {
            assert_eq!(code(tag), Some("zh-CN"), "{tag}");
        }
        for tag in [
            "zh-TW",
            "zh_TW.UTF-8",
            "zh-HK",
            "zh-MO",
            "zh-Hant",
            "zh-Hant-TW",
        ] {
            assert_eq!(code(tag), Some("zh-TW"), "{tag}");
        }
        assert_eq!(code("C"), None);
        assert_eq!(code(""), None);
    }

    #[test]
    fn numbers() {
        assert_eq!(localized(format!("{:+.2}", 1.5), ','), "+1,50");
        assert_eq!(localized("12.5".into(), '.'), "12.5");
        assert_eq!(parse_number("1,5"), Some(1.5));
        assert_eq!(parse_number(" −2.25 "), Some(-2.25));
        assert_eq!(parse_number("1,5x"), None);
    }

    #[test]
    fn catalogs_translate_every_text() {
        let texts = texts_in_code();
        assert!(texts.len() > 100, "only {} texts found", texts.len());
        let mut problems = Vec::new();
        for lang in LANGUAGES.iter().filter(|l| !l.po.is_empty()) {
            let code = lang.code;
            let entries = parse_po(lang.po).unwrap_or_else(|e| panic!("{code}: {e}"));
            let header = entries.iter().find(|e| e.id.is_empty()).expect("a header");
            let forms = nplurals(&header.forms[0]).expect("Plural-Forms in the header");
            let used = (0..1000).map(lang.plural).max().unwrap_or(0) + 1;
            if forms != used {
                problems.push(format!(
                    "{code}: the header has {forms} forms of a count, the rule {used}"
                ));
            }
            for t in &texts {
                let Some(e) = entries
                    .iter()
                    .find(|e| e.context == t.context && e.id == t.id)
                else {
                    problems.push(format!("{code}: no entry for {:?}", t.id));
                    continue;
                };
                if e.fuzzy || e.forms.iter().any(String::is_empty) {
                    problems.push(format!("{code}: {:?} is not translated", t.id));
                    continue;
                }
                if e.plural_id != t.plural {
                    problems.push(format!(
                        "{code}: the plural of {:?} is {:?} in the code",
                        t.id, t.plural
                    ));
                }
                let count = if t.plural.is_some() { forms } else { 1 };
                if e.forms.len() != count {
                    problems.push(format!("{code}: {:?} needs {count} forms", t.id));
                }
                let mut allowed = names(&t.id);
                allowed.extend(t.plural.as_deref().map(names).unwrap_or_default());
                let mut needed = allowed.clone();
                if t.plural.is_some() {
                    // A form for one may say it in words.
                    needed.remove("n");
                }
                for f in &e.forms {
                    let got = names(f);
                    if !got.is_subset(&allowed) || !needed.is_subset(&got) {
                        problems.push(format!("{code}: {f:?} has other {{names}} than {:?}", t.id));
                    }
                }
            }
            for e in entries.iter().filter(|e| !e.id.is_empty()) {
                if !texts.iter().any(|t| t.context == e.context && t.id == e.id) {
                    problems.push(format!("{code}: {:?} is no longer in the code", e.id));
                }
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    #[test]
    fn template_is_current() {
        let texts = texts_in_code();
        let pot = template(&texts);
        assert!(parse_po(&pot).is_ok());
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(TEMPLATE);
        if std::env::var_os("SCANTAILOR_UPDATE_POT").is_some() {
            std::fs::write(&path, &pot).unwrap();
            return;
        }
        let current = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        assert!(
            current == pot,
            "{TEMPLATE} is not up to date: run \
             SCANTAILOR_UPDATE_POT=1 cargo test -p scantailor-gui template"
        );
    }

    /// The characters outside ASCII in the texts of the interface must be in the fonts built into
    /// the program (egui's), or be Chinese, Japanese or Korean, which come from the fonts of the
    /// system (`fonts.rs`): a missing one shows as a box. Where the system has fonts for these
    /// languages, as Windows and macOS do, they must have the characters too.
    #[test]
    fn texts_have_glyphs() {
        // egui's fonts, without those of the system.
        let ctx = egui::Context::default();
        let font = egui::FontId::proportional(14.0);
        let mut problems = Vec::new();
        // The characters left to the fonts of the system, by language: where each is.
        let mut from_system: BTreeMap<&str, BTreeMap<char, String>> = BTreeMap::new();
        let mut check = |lang: &'static str, what: &str, text: &str| {
            for c in text.chars().filter(|c| !c.is_ascii()) {
                if ctx.fonts_mut(|f| f.has_glyph(&font, c)) {
                    continue;
                }
                let place = format!("{what}: U+{:04X} in {text:?}", c as u32);
                if fonts::from_system(c) {
                    from_system
                        .entry(lang)
                        .or_default()
                        .entry(c)
                        .or_insert(place);
                } else {
                    problems.push(format!("{place} is in no font of the program"));
                }
            }
        };
        // The string literals of the code (roughly: what is between quotes).
        for (file, source) in sources() {
            for line in source.lines().filter(|l| !l.trim_start().starts_with("//")) {
                for s in line.split('"').skip(1).step_by(2) {
                    check("en", &file, s);
                }
            }
        }
        for lang in LANGUAGES {
            check(lang.code, lang.code, lang.name);
            for e in parse_po(lang.po).unwrap_or_default() {
                if e.id.is_empty() {
                    continue;
                }
                for f in &e.forms {
                    check(lang.code, lang.code, f);
                }
            }
        }
        // The fonts of the system, chosen as for each language.
        for (lang, chars) in from_system {
            let ctx = egui::Context::default();
            fonts::SystemFonts::install(&ctx, lang);
            if !fonts::has_cjk(&ctx) {
                eprintln!("{lang}: no font of the system for Chinese, Japanese and Korean");
                continue;
            }
            for (c, place) in chars {
                if !ctx.fonts_mut(|f| f.has_glyph(&font, c)) {
                    problems.push(format!("{place} is in no font of the system"));
                }
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }
}
