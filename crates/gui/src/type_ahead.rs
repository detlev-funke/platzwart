//! Typing in a list (the files, the folder tree) jumps to the first entry
//! whose name starts with what was typed; letters typed quickly enough in a
//! row count as one word. The same letter again and again goes on to the
//! next entry with it.

use std::time::{Duration, Instant};

use gpui_kit::Keystroke;

/// The longest pause between two letters of one word.
pub const PAUSE: Duration = Duration::from_millis(1000);

/// The word typed so far.
#[derive(Default)]
pub struct TypeAhead {
    word: String,
    last: Option<Instant>,
}

impl TypeAhead {
    /// Whether a word is being typed (its last letter came a moment ago).
    pub fn in_progress(&self, now: Instant) -> bool {
        !self.word.is_empty() && self.last.is_some_and(|last| now.saturating_duration_since(last) < PAUSE)
    }

    /// `text` typed at `now`: the word it adds to (or begins).
    pub fn push(&mut self, text: &str, now: Instant) -> &str {
        if !self.in_progress(now) {
            self.word.clear();
        }
        self.word.push_str(text);
        self.last = Some(now);
        &self.word
    }

    /// No word any more: the next letter begins one.
    pub fn clear(&mut self) {
        self.word.clear();
        self.last = None;
    }
}

/// What a key typed, if it may go into a word: printable, without Ctrl,
/// Alt or ⌘. A space only within a word (`in_word`).
pub fn typed(keystroke: &Keystroke, in_word: bool) -> Option<&str> {
    let modifiers = keystroke.modifiers;
    if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
        return None;
    }
    let text = keystroke.key_char.as_deref()?;
    let first = text.chars().next()?;
    if first.is_control() || (first.is_whitespace() && !in_word) {
        return None;
    }
    Some(text)
}

/// Which of `names` (in the order they are shown) `word` picks, the entry
/// at `current` being the one selected: the first that starts with the word,
/// big and small letters alike. A word of one letter (or of one letter again
/// and again, that no name starts with) goes on from an entry with that
/// letter to the next one with it, round to the first.
pub fn pick<'a, I>(word: &str, names: I, current: Option<usize>) -> Option<usize>
where
    I: IntoIterator<Item = &'a str>,
    I::IntoIter: Clone,
{
    let word: Vec<char> = word.chars().flat_map(char::to_lowercase).collect();
    let first = *word.first()?;
    let names = names.into_iter();
    let whole = names.clone().position(|name| starts(name, &word));
    let one_letter = word.iter().all(|&c| c == first);
    if !one_letter || (word.len() > 1 && whole.is_some()) {
        return whole;
    }
    let letter = [first];
    let at_letter = current.filter(|&at| names.clone().nth(at).is_some_and(|name| starts(name, &letter)));
    match at_letter {
        Some(at) => {
            let after = names.clone().enumerate().skip(at + 1);
            let before = names.enumerate().take(at + 1);
            after.chain(before).find(|(_, name)| starts(name, &letter)).map(|(ix, _)| ix)
        }
        None => names.clone().position(|name| starts(name, &letter)),
    }
}

/// Whether `name` starts with `word` (in small letters), big and small alike.
fn starts(name: &str, word: &[char]) -> bool {
    let mut name = name.chars().flat_map(char::to_lowercase);
    word.iter().all(|&c| name.next() == Some(c))
}

#[cfg(test)]
mod tests {
    use super::{PAUSE, TypeAhead, pick, typed};
    use gpui_kit::{Keystroke, Modifiers};
    use std::time::{Duration, Instant};

    const NAMES: [&str; 7] = ["Bilder", "Dokumente", "downloads", "Musik", "Österreich", "Programme", "Projekte"];

    fn at(word: &str, current: Option<usize>) -> Option<&'static str> {
        pick(word, NAMES, current).map(|ix| NAMES[ix])
    }

    #[test]
    fn the_first_that_starts_so() {
        assert_eq!(at("d", None), Some("Dokumente"));
        assert_eq!(at("dow", None), Some("downloads"));
        assert_eq!(at("DOW", Some(0)), Some("downloads"));
        assert_eq!(at("pro", Some(6)), Some("Programme"), "the first, not the one selected");
        assert_eq!(at("proj", None), Some("Projekte"));
        assert_eq!(at("ös", None), Some("Österreich"));
        assert_eq!(at("x", Some(3)), None);
        assert_eq!(at("dox", Some(1)), None);
        assert_eq!(at("", None), None);
    }

    #[test]
    fn one_letter_again_goes_on() {
        // From an entry with the letter to the next with it, round again.
        assert_eq!(at("p", Some(3)), Some("Programme"));
        assert_eq!(at("p", Some(5)), Some("Projekte"));
        assert_eq!(at("p", Some(6)), Some("Programme"));
        assert_eq!(at("m", Some(3)), Some("Musik"), "the only one stays");
        // Typed quickly: "pp" (no name starts so) goes on as well.
        assert_eq!(at("pp", Some(5)), Some("Projekte"));
        assert_eq!(at("ppp", Some(6)), Some("Programme"));
        // But a name starting with the letters typed comes first.
        let names = ["Sommer", "ssh", "Steuer"];
        assert_eq!(pick("ss", names, Some(0)), Some(1));
        assert_eq!(pick("s", names, Some(1)), Some(2));
    }

    #[test]
    fn letters_quickly_in_a_row_are_one_word() {
        let start = Instant::now();
        let mut word = TypeAhead::default();
        assert!(!word.in_progress(start));
        assert_eq!(word.push("d", start), "d");
        assert!(word.in_progress(start + PAUSE / 2));
        assert_eq!(word.push("o", start + PAUSE / 2), "do");
        assert_eq!(word.push("w", start + PAUSE), "dow", "the pause counts from the last letter");
        // A longer pause: a new word.
        let later = start + PAUSE * 3;
        assert!(!word.in_progress(later));
        assert_eq!(word.push("m", later), "m");
        word.clear();
        assert!(!word.in_progress(later));
        assert_eq!(word.push("p", later + Duration::from_millis(1)), "p");
    }

    #[test]
    fn what_goes_into_a_word() {
        let key = |key: &str, key_char: Option<&str>, modifiers: Modifiers| Keystroke {
            modifiers,
            key: key.into(),
            key_char: key_char.map(Into::into),
        };
        let plain = Modifiers::default();
        let shift = Modifiers { shift: true, ..Default::default() };
        let control = Modifiers { control: true, ..Default::default() };
        assert_eq!(typed(&key("a", Some("a"), plain), false), Some("a"));
        assert_eq!(typed(&key("a", Some("A"), shift), false), Some("A"));
        assert_eq!(typed(&key("ö", Some("ö"), plain), false), Some("ö"));
        assert_eq!(typed(&key("a", None, control), false), None);
        assert_eq!(typed(&key("a", Some("a"), control), false), None);
        assert_eq!(typed(&key("space", Some(" "), plain), false), None, "a space begins no word");
        assert_eq!(typed(&key("space", Some(" "), plain), true), Some(" "));
        assert_eq!(typed(&key("enter", None, plain), true), None);
        assert_eq!(typed(&key("tab", Some("\t"), plain), true), None);
    }
}
