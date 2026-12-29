//! The language of Tmee's own words. The code has them in English; a catalog for each other
//! language (`locales/<id>.json`) gives every English sentence in that language. A sentence a
//! catalog does not have stays English.
//!
//! Every crate that says something to the user takes its words from here. They are marked where
//! they are written, so a test can tell which ones a catalog misses:
//! `tr("Save")` for a sentence, `trf!("{name} settings", name = name)` for one with parts that
//! are only known at run time, and `t!("…")` for a constant that is passed to `tr` elsewhere.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

/// A language Tmee speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    English,
    ChineseSimplified,
}

impl Language {
    pub const ALL: [Language; 2] = [Language::English, Language::ChineseSimplified];

    /// BCP 47, as settings keep it.
    pub fn id(self) -> &'static str {
        match self {
            Language::English => "en",
            Language::ChineseSimplified => "zh-Hans",
        }
    }

    pub fn from_id(id: &str) -> Option<Language> {
        Language::ALL.into_iter().find(|l| l.id() == id)
    }

    /// The language by its own name.
    pub fn name(self) -> &'static str {
        match self {
            Language::English => "English",
            Language::ChineseSimplified => "简体中文",
        }
    }

    /// What Tmee speaks to a reader of `preferred` (BCP 47, like `zh-Hans-CN`): English, Chinese
    /// where it is written in simplified characters, and nothing else.
    fn spoken_to(preferred: &str) -> Option<Language> {
        let mut parts = preferred.split(['-', '_']);
        let language = parts.next()?.to_ascii_lowercase();
        match language.as_str() {
            "en" => Some(Language::English),
            "zh" => {
                let traditional = parts.any(|p| matches!(p.to_ascii_lowercase().as_str(), "hant" | "tw" | "hk" | "mo"));
                (!traditional).then_some(Language::ChineseSimplified)
            }
            _ => None,
        }
    }

    /// The language for someone whose macOS prefers the languages `preferred`, the dearest
    /// first: the first of them that Tmee speaks, else English.
    pub fn for_system<S: AsRef<str>>(preferred: &[S]) -> Language {
        preferred.iter().find_map(|p| Language::spoken_to(p.as_ref())).unwrap_or(Language::English)
    }

    /// The language Tmee starts in: the one the user chose (`saved`, an `id`), else the one for
    /// their macOS.
    pub fn choose<S: AsRef<str>>(saved: Option<&str>, preferred: &[S]) -> Language {
        saved.and_then(Language::from_id).unwrap_or_else(|| Language::for_system(preferred))
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Makes `language` the one `tr` answers in, from now on and for every thread.
pub fn set_language(language: Language) {
    CURRENT.store(language as u8, Ordering::Release);
}

/// The language `tr` answers in.
pub fn language() -> Language {
    Language::ALL.into_iter().find(|l| *l as u8 == CURRENT.load(Ordering::Acquire)).unwrap_or(Language::English)
}

type Catalog = HashMap<&'static str, &'static str>;

/// The catalog as its file has it: English, and the same in the other language.
pub fn entries(language: Language) -> Vec<(String, String)> {
    let json = match language {
        Language::English => return Vec::new(),
        Language::ChineseSimplified => include_str!("../locales/zh-Hans.json"),
    };
    // Checked by the tests: a catalog that cannot be read would leave the app in English.
    let map: HashMap<String, String> = serde_json::from_str(json).unwrap_or_default();
    map.into_iter().collect()
}

fn catalog(language: Language) -> Option<&'static Catalog> {
    static CHINESE: OnceLock<Catalog> = OnceLock::new();
    match language {
        Language::English => None,
        // Read once and kept for the life of the app.
        Language::ChineseSimplified => Some(CHINESE.get_or_init(|| {
            entries(language).into_iter().map(|(english, theirs)| (&*String::leak(english), &*String::leak(theirs))).collect()
        })),
    }
}

/// `english` in `language`; `None` where it is English, or the catalog does not have it.
pub fn translate(language: Language, english: &str) -> Option<&'static str> {
    catalog(language)?.get(english).copied()
}

/// `english` in the app's language.
pub fn tr(english: &'static str) -> &'static str {
    translate(language(), english).unwrap_or(english)
}

/// Like `tr`, for a sentence that comes from elsewhere at run time (an error another part of
/// Tmee wrote): in the app's language if the catalog has that very sentence.
pub fn tr_text(english: &str) -> String {
    translate(language(), english).unwrap_or(english).to_owned()
}

/// `template` with each `{name}` replaced by its value. A name without a value stays as it is.
pub fn fill(template: &str, values: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let named = after.find('}').and_then(|close| values.iter().find(|(name, _)| *name == &after[..close]).map(|(_, value)| (close, value)));
        match named {
            Some((close, value)) => {
                out.push_str(&value.to_string());
                rest = &after[close + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `english` in the app's language, with its `{name}` parts filled. Use `trf!`.
pub fn tr_with(english: &'static str, values: &[(&str, &dyn Display)]) -> String {
    fill(tr(english), values)
}

/// A sentence with parts that are known at run time, in the app's language:
/// `trf!("{n} meetings", n = count)`. A catalog may put the parts in another order.
#[macro_export]
macro_rules! trf {
    ($english:literal $(, $name:ident = $value:expr)* $(,)?) => {
        $crate::tr_with($english, &[$((stringify!($name), &$value as &dyn ::std::fmt::Display)),*])
    };
}

/// Marks a sentence that is passed to `tr` elsewhere (a constant), so that catalogs have it.
#[macro_export]
macro_rules! t {
    ($english:literal) => {
        $english
    };
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use super::*;

    #[test]
    fn the_system_language_decides_between_english_and_simplified_chinese() {
        for chinese in ["zh-Hans", "zh-Hans-CN", "zh-CN", "zh_CN", "zh-SG", "zh", "ZH-hans-cn"] {
            assert_eq!(Language::for_system(&[chinese]), Language::ChineseSimplified, "{chinese}");
        }
        for other in ["en-US", "en", "zh-Hant", "zh-Hant-TW", "zh-TW", "zh-HK", "zh-MO", "zh-Hant-CN", "ja-JP", "de", "", "zhx"] {
            assert_eq!(Language::for_system(&[other]), Language::English, "{other}");
        }
        // The first language Tmee speaks, as macOS chooses an app's language.
        assert_eq!(Language::for_system(&["fr-FR", "zh-Hans-CN", "en-US"]), Language::ChineseSimplified);
        assert_eq!(Language::for_system(&["en-GB", "zh-Hans-CN"]), Language::English);
        assert_eq!(Language::for_system(&["zh-Hant-TW", "ja-JP"]), Language::English);
        assert_eq!(Language::for_system(&["zh-Hant-TW", "zh-Hans-CN"]), Language::ChineseSimplified);
        assert_eq!(Language::for_system::<&str>(&[]), Language::English);
    }

    #[test]
    fn a_chosen_language_wins_over_the_system() {
        assert_eq!(Language::choose(Some("en"), &["zh-Hans-CN"]), Language::English);
        assert_eq!(Language::choose(Some("zh-Hans"), &["en-US"]), Language::ChineseSimplified);
        assert_eq!(Language::choose(None, &["zh-Hans-CN"]), Language::ChineseSimplified);
        // A language of a newer Tmee that this one does not speak.
        assert_eq!(Language::choose(Some("ja"), &["zh-Hans-CN"]), Language::ChineseSimplified);
    }

    #[test]
    fn a_language_is_found_by_its_id() {
        for l in Language::ALL {
            assert_eq!(Language::from_id(l.id()), Some(l));
        }
        assert_eq!(Language::from_id("zh"), None);
        assert_eq!((Language::ChineseSimplified.id(), Language::ChineseSimplified.name()), ("zh-Hans", "简体中文"));
    }

    #[test]
    fn parts_are_filled_by_name_in_any_order() {
        let (n, name) = (3, "Kunden");
        assert_eq!(fill("{n} meetings in “{name}”", &[("n", &n), ("name", &name)]), "3 meetings in “Kunden”");
        assert_eq!(fill("“{name}”里有 {n} 场会议", &[("n", &n), ("name", &name)]), "“Kunden”里有 3 场会议");
        assert_eq!(fill("{n}{n}", &[("n", &n)]), "33");
        // What has no value is left alone, and so is a brace that opens nothing.
        assert_eq!(fill("{other} and {n", &[("n", &n)]), "{other} and {n");
        assert_eq!(fill("a { b } {n}", &[("n", &n)]), "a { b } 3");
        assert_eq!(fill("", &[]), "");
        // A value is not read as a template again.
        assert_eq!(fill("{name}", &[("name", &"{n}"), ("n", &n)]), "{n}");
    }

    #[test]
    fn a_sentence_without_a_translation_stays_english() {
        assert_eq!(translate(Language::English, "Save"), None);
        assert_eq!(translate(Language::ChineseSimplified, "This sentence is in no catalog."), None);
        // Tests run in English.
        assert_eq!(language(), Language::English);
        assert_eq!(tr("This sentence is in no catalog."), "This sentence is in no catalog.");
        assert_eq!(trf!("{n} of this is in no catalog", n = 2), "2 of this is in no catalog");
        assert_eq!(tr_text("Neither is this one."), "Neither is this one.");
    }

    /// The string literal that starts at `src` (after its opening quote): what it says, or `None`
    /// if it does not end.
    fn literal(src: &str) -> Option<String> {
        let mut out = String::new();
        let mut chars = src.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => return Some(out),
                '\\' => match chars.next()? {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'u' => {
                        let hex: String = chars.by_ref().skip(1).take_while(|c| *c != '}').collect();
                        out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                    }
                    // A line that goes on: the line break and the next line's indent are not said.
                    '\n' => {
                        let rest = chars.as_str().trim_start();
                        chars = rest.chars();
                    }
                    other => out.push(other),
                },
                other => out.push(other),
            }
        }
        None
    }

    /// Every sentence the code marks for translation, with the files that have it.
    fn marked() -> BTreeMap<String, BTreeSet<String>> {
        fn files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    files(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        // Every crate of the workspace.
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_owned();
        let mut all = Vec::new();
        for krate in std::fs::read_dir(&src).unwrap() {
            let code = krate.unwrap().path().join("src");
            if code.is_dir() {
                files(&code, &mut all);
            }
        }
        let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for path in all {
            // This file's own examples are no words of the app.
            if path.starts_with(Path::new(env!("CARGO_MANIFEST_DIR"))) {
                continue;
            }
            // What a comment says is no word of the app.
            let code = std::fs::read_to_string(&path).unwrap();
            let text: String = code.lines().filter(|line| !line.trim_start().starts_with("//")).flat_map(|line| [line, "\n"]).collect();
            let name = path.strip_prefix(&src).unwrap().display().to_string();
            for mark in ["tr(", "trf!(", "t!(", "tr_with("] {
                for (at, _) in text.match_indices(mark) {
                    // `attr("…")` is no `tr("…")`.
                    if text[..at].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                        continue;
                    }
                    // A long sentence is on a line of its own; `tr(label)` marks nothing.
                    let Some(sentence) = text[at + mark.len()..].trim_start().strip_prefix('"') else { continue };
                    let said = literal(sentence).unwrap_or_else(|| panic!("{name}: a marked sentence does not end"));
                    found.entry(said).or_default().insert(name.clone());
                }
            }
        }
        found
    }

    /// The `{name}` parts of a sentence.
    fn parts(text: &str) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            rest = &rest[open + 1..];
            if let Some(close) = rest.find('}')
                && !rest[..close].is_empty()
                && rest[..close].chars().all(|c| c.is_alphanumeric() || c == '_')
            {
                found.insert(rest[..close].to_owned());
            }
        }
        found
    }

    #[test]
    fn the_scanner_reads_what_the_code_says() {
        assert_eq!(literal("Save\") rest").as_deref(), Some("Save"));
        assert_eq!(literal("Run \\\"x\\\" \\\\ now\\n\")").as_deref(), Some("Run \"x\" \\ now\n"));
        assert_eq!(literal("one \\\n            two\")").as_deref(), Some("one two"));
        assert_eq!(literal("\\u{2318}R\"").as_deref(), Some("⌘R"));
        assert_eq!(literal("never ends"), None);
        assert_eq!(parts("{n} meetings in “{name}” { } {}"), BTreeSet::from(["n".to_owned(), "name".to_owned()]));
    }

    #[test]
    fn every_catalog_has_every_sentence_of_the_app_and_no_other() {
        let marked = marked();
        for language in Language::ALL.into_iter().filter(|l| *l != Language::English) {
            let json = match language {
                Language::English => unreachable!(),
                Language::ChineseSimplified => include_str!("../locales/zh-Hans.json"),
            };
            let read: Result<BTreeMap<String, String>, _> = serde_json::from_str(json);
            let catalog = read.unwrap_or_else(|e| panic!("{}.json cannot be read: {e}", language.id()));
            assert_eq!(entries(language).len(), catalog.len());

            let missing: Vec<_> = marked.iter().filter(|(said, _)| !catalog.contains_key(*said)).map(|(said, files)| format!("{said:?} ({})", files.iter().next().unwrap())).collect();
            assert!(missing.is_empty(), "{}.json misses {} sentences:\n{}", language.id(), missing.len(), missing.join("\n"));
            let unused: Vec<_> = catalog.keys().filter(|said| !marked.contains_key(*said)).collect();
            assert!(unused.is_empty(), "{}.json has sentences the app does not say: {unused:#?}", language.id());

            for (english, theirs) in &catalog {
                assert!(!theirs.trim().is_empty(), "{english:?} is empty in {}", language.id());
                assert_eq!(parts(english), parts(theirs), "the parts of {english:?} in {}", language.id());
                assert_eq!(translate(language, english), Some(theirs.as_str()));
            }
        }
    }
}
