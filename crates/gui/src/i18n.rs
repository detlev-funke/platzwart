//! Translations, the way Klangwelt does them: the texts in the code are
//! English and serve as keys; `locales/<group>/<language>.json` hold flat
//! objects `"English text": "translation"`. The language follows the
//! system; `PLATZWART_LANG=de` (or another code) overrides it. Without a
//! dictionary – a language not offered, or a text not translated yet –
//! everything is English.
//!
//! * `tr!("Open")` – a translated `&'static str`.
//! * `tr!("Copied {n} paths", n = paths.len())` – a `String` with the
//!   `{name}` placeholders filled.
//! * `trn!(count, "{n} file", "{n} files")` – singular or plural; `{n}` is
//!   set to the formatted count, more placeholders as with `tr!`. The key is
//!   the plural form; the other forms are entries `"{n} files|one"` and, for
//!   Polish, `"{n} files|few"` and `"{n} files|many"`.
//!
//! A test checks that every dictionary has every text of the code, with the
//! same placeholders, and nothing else.

use std::collections::HashMap;
use std::sync::OnceLock;

/// The languages offered (the same as Klangwelt's); English is the source.
pub const LANGUAGES: [&str; 7] = ["en", "de", "es", "fr", "it", "nl", "pl"];

macro_rules! tr {
    ($key:literal) => {
        $crate::i18n::tr($key)
    };
    ($key:literal, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::i18n::fill($crate::i18n::tr($key), &[$((stringify!($name), ($value).to_string())),+])
    };
}

macro_rules! trn {
    ($n:expr, $one:literal, $other:literal $(, $name:ident = $value:expr)* $(,)?) => {
        $crate::i18n::plural(($n) as u64, $one, $other, &[$((stringify!($name), ($value).to_string())),*])
    };
}

macro_rules! dictionary_files {
    ($lang:literal) => {
        [
            include_str!(concat!("../locales/app/", $lang, ".json")),
            include_str!(concat!("../locales/views/", $lang, ".json")),
            include_str!(concat!("../locales/dialogs/", $lang, ".json")),
            include_str!(concat!("../locales/ops/", $lang, ".json")),
        ]
    };
}

/// The dictionary files of a language.
fn sources(lang: &str) -> [&'static str; 4] {
    match lang {
        "de" => dictionary_files!("de"),
        "es" => dictionary_files!("es"),
        "fr" => dictionary_files!("fr"),
        "it" => dictionary_files!("it"),
        "nl" => dictionary_files!("nl"),
        "pl" => dictionary_files!("pl"),
        _ => ["{}"; 4],
    }
}

struct Dictionary {
    lang: &'static str,
    map: HashMap<&'static str, &'static str>,
}

static DICTIONARY: OnceLock<Dictionary> = OnceLock::new();

/// Chooses the language (once, at startup) and sets the number formats
/// and gpui-component's own texts to match.
pub fn init() {
    let lang = detect();
    DICTIONARY.get_or_init(|| Dictionary { lang, map: load(lang) });
    platzwart_core::format::set_language(lang);
    gpui_kit::component::set_locale(lang);
}

/// The language in use, e.g. `"de"`.
pub fn language() -> &'static str {
    DICTIONARY.get().map_or("en", |d| d.lang)
}

/// The translation of `key`, or `key` itself.
pub fn tr(key: &'static str) -> &'static str {
    DICTIONARY.get().and_then(|d| d.map.get(key).copied()).unwrap_or(key)
}

/// `template` with each `{name}` replaced by its value.
pub fn fill(template: &str, args: &[(&str, String)]) -> String {
    let mut text = template.to_string();
    for (name, value) in args {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

/// `{n} file` or `{n} files` (as the language wants it), filled.
pub fn plural(n: u64, one: &'static str, other: &'static str, args: &[(&str, String)]) -> String {
    let template = match plural_form(language(), n) {
        Form::One => form(other, "one").unwrap_or_else(|| if language() == "en" { one } else { tr(other) }),
        Form::Few => form(other, "few").unwrap_or_else(|| tr(other)),
        Form::Many => form(other, "many").unwrap_or_else(|| tr(other)),
        Form::Other => tr(other),
    };
    let mut all = vec![("n", platzwart_core::format::count(n))];
    all.extend(args.iter().cloned());
    fill(template, &all)
}

fn form(key: &str, form: &str) -> Option<&'static str> {
    DICTIONARY.get()?.map.get(format!("{key}|{form}").as_str()).copied()
}

#[derive(Debug, PartialEq, Eq)]
enum Form {
    One,
    Few,
    Many,
    Other,
}

fn plural_form(lang: &str, n: u64) -> Form {
    match lang {
        "fr" if n <= 1 => Form::One,
        "pl" if n == 1 => Form::One,
        "pl" if (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100)) => Form::Few,
        "pl" => Form::Many,
        _ if n == 1 => Form::One,
        _ => Form::Other,
    }
}

/// How dates with time are written (chrono format).
pub fn date_format() -> &'static str {
    match language() {
        "de" | "pl" => "%d.%m.%Y %H:%M",
        "fr" | "es" | "it" => "%d/%m/%Y %H:%M",
        "nl" => "%d-%m-%Y %H:%M",
        _ => "%Y-%m-%d %H:%M",
    }
}

/// The languages by their own names, for choosing.
pub const LANGUAGE_NAMES: [(&str, &str); 7] = [
    ("en", "English"),
    ("de", "Deutsch"),
    ("es", "Español"),
    ("fr", "Français"),
    ("it", "Italiano"),
    ("nl", "Nederlands"),
    ("pl", "Polski"),
];

/// The language chosen in the settings, `None`: the system's. Read when
/// the app starts, so a change applies from the next start.
pub fn chosen() -> Option<&'static str> {
    let text = if cfg!(test) { None } else { language_file().and_then(|f| std::fs::read_to_string(f).ok()) }?;
    let code = text.trim().to_lowercase();
    LANGUAGES.into_iter().find(|l| *l == code)
}

pub fn set_chosen(language: Option<&str>) {
    let Some(file) = language_file().filter(|_| !cfg!(test)) else { return };
    match language {
        Some(code) => {
            if let Some(dir) = file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(file, format!("{code}\n"));
        }
        None => {
            let _ = std::fs::remove_file(file);
        }
    }
}

fn language_file() -> Option<std::path::PathBuf> {
    platzwart_core::browse::config_dir().map(|d| d.join("sprache.txt"))
}

/// The system's language, as far as Platzwart has it (else English).
pub fn system_language() -> &'static str {
    supported(&sys_locale::get_locale().unwrap_or_default())
}

fn supported(locale: &str) -> &'static str {
    let code = locale.split(['-', '_']).next().unwrap_or_default().to_lowercase();
    LANGUAGES.into_iter().find(|l| *l == code).unwrap_or("en")
}

/// `PLATZWART_LANG`, else the language chosen, else the system's.
fn detect() -> &'static str {
    match std::env::var("PLATZWART_LANG") {
        Ok(wanted) => supported(&wanted),
        Err(_) => chosen().unwrap_or_else(system_language),
    }
}

fn load(lang: &str) -> HashMap<&'static str, &'static str> {
    let mut map = HashMap::new();
    for source in sources(lang) {
        let entries: HashMap<String, String> = serde_json::from_str(source).unwrap_or_default();
        for (key, value) in entries {
            map.insert(&*Box::leak(key.into_boxed_str()), &*Box::leak(value.into_boxed_str()));
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::{Form, LANGUAGES, plural_form, sources, supported};

    #[test]
    fn locales_to_languages() {
        assert_eq!((supported("de-DE"), supported("pl_PL"), supported("ja-JP"), supported("")), ("de", "pl", "en", "en"));
    }
    use std::collections::{BTreeSet, HashMap};

    /// Every `tr!` and `trn!` text in the sources, with the dictionary keys
    /// it needs (`|one`, `|few`, `|many` for plurals).
    fn keys_in_code() -> (BTreeSet<String>, BTreeSet<String>) {
        let tr = regex::Regex::new(r#"\btr!\(\s*"((?:[^"\\]|\\.)*)""#).unwrap();
        let trn = regex::Regex::new(r#"\btrn!\([^"]*?"((?:[^"\\]|\\.)*)"\s*,\s*"((?:[^"\\]|\\.)*)""#).unwrap();
        let (mut keys, mut plurals) = (BTreeSet::new(), BTreeSet::new());
        for path in sources_in(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")) {
            if path.ends_with("i18n.rs") {
                continue;
            }
            // Without comments: an example like `tr!("Title")` in a doc
            // comment is not a text of the UI.
            let code: String = std::fs::read_to_string(&path)
                .unwrap()
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .map(|line| format!("{line}\n"))
                .collect();
            keys.extend(tr.captures_iter(&code).map(|c| unescape(&c[1])));
            plurals.extend(trn.captures_iter(&code).map(|c| unescape(&c[2])));
        }
        (keys, plurals)
    }

    /// Every `.rs` file in `dir` and the folders below it.
    fn sources_in(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut files = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.extend(sources_in(&path));
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
        files
    }

    fn unescape(s: &str) -> String {
        s.replace("\\\"", "\"").replace("\\n", "\n").replace("\\\\", "\\")
    }

    fn dictionary(lang: &str) -> HashMap<String, String> {
        let mut map = HashMap::new();
        for source in sources(lang) {
            let entries: HashMap<String, String> =
                serde_json::from_str(source).unwrap_or_else(|e| panic!("{lang}: invalid dictionary: {e}"));
            for (key, value) in entries {
                assert!(map.insert(key.clone(), value).is_none(), "{lang}: \"{key}\" twice");
            }
        }
        map
    }

    fn placeholders(text: &str) -> BTreeSet<String> {
        regex::Regex::new(r"\{[a-z_]+\}").unwrap().find_iter(text).map(|m| m.as_str().to_string()).collect()
    }

    /// The overview's texts with keys set off (`Ctrl+C`) keep them in every
    /// language, and as many buttons in quotes – in that language's quotes –
    /// as the English text has (see `overview::marked`).
    #[test]
    fn keys_and_buttons_survive_translation() {
        use crate::overview::marked;
        let overview = include_str!("overview.rs");
        let kinds = |text: &str| {
            let (plain, marks) = marked(text);
            let keys = marks.iter().filter(|(_, key)| *key).count();
            (keys, marks.len() - keys, plain.contains('`'))
        };
        let mut checked = 0;
        for lang in LANGUAGES.into_iter().filter(|l| *l != "en") {
            for (key, value) in dictionary(lang) {
                if !key.contains(['`', '“']) || !overview.contains(&format!("tr!(\"{key}\")")) {
                    continue;
                }
                checked += 1;
                let (wanted, found) = (kinds(&key), kinds(&value));
                assert!(!found.2, "{lang}: a backtick left over in \"{value}\"");
                assert_eq!(found, wanted, "{lang}: keys and buttons of \"{key}\" → \"{value}\"");
            }
        }
        // The filter must not let everything through unseen.
        assert!(checked > 6 * 30, "only {checked} texts checked");
    }

    #[test]
    fn every_dictionary_has_every_text() {
        let (keys, plurals) = keys_in_code();
        for lang in LANGUAGES.into_iter().filter(|l| *l != "en") {
            let dict = dictionary(lang);
            let mut wanted: BTreeSet<String> = keys.clone();
            for plural in &plurals {
                wanted.insert(plural.clone());
                wanted.insert(format!("{plural}|one"));
                if lang == "pl" {
                    wanted.insert(format!("{plural}|few"));
                    wanted.insert(format!("{plural}|many"));
                }
            }
            let missing: Vec<_> = wanted.iter().filter(|k| !dict.contains_key(*k)).collect();
            assert!(missing.is_empty(), "{lang}: missing translations: {missing:#?}");
            let stale: Vec<_> = dict.keys().filter(|k| !wanted.contains(*k)).collect();
            assert!(stale.is_empty(), "{lang}: translations for texts no longer in the code: {stale:#?}");
            for (key, value) in &dict {
                let base = key.split('|').next().unwrap_or(key);
                let (allowed, found) = (placeholders(base), placeholders(value));
                // A singular may leave out the count ("eine Datei").
                let mut required = allowed.clone();
                if key.ends_with("|one") {
                    required.remove("{n}");
                }
                assert!(
                    found.is_subset(&allowed) && required.is_subset(&found),
                    "{lang}: placeholders of \"{key}\" → \"{value}\""
                );
            }
        }
    }

    #[test]
    fn plural_forms() {
        assert_eq!(plural_form("en", 1), Form::One);
        assert_eq!(plural_form("en", 0), Form::Other);
        assert_eq!(plural_form("fr", 0), Form::One);
        assert_eq!(plural_form("pl", 3), Form::Few);
        assert_eq!(plural_form("pl", 13), Form::Many);
        assert_eq!(plural_form("pl", 22), Form::Few);
        assert_eq!(plural_form("pl", 5), Form::Many);
    }
}
