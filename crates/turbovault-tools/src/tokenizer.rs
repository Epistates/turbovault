//! How text becomes words, for the search index and the similarity engine.
//!
//! Tantivy's default tokenizer splits on anything that is not a letter or a
//! digit and then drops every word of 40 bytes or more. A Chinese or Japanese
//! clause, written without spaces, came out as one long word that no query
//! matched (and that was usually dropped), and so did a Git commit hash,
//! which is exactly 40 characters.
//!
//! [`NoteTokenizer`] splits the same way with two differences. Each character
//! of a script written without spaces between words is a word of its own, so
//! a query for 図書館 becomes the phrase 図 書 館 and matches wherever those
//! characters stand together. And it drops nothing: a word is indexed
//! whatever its length, up to the 65,530 bytes tantivy itself allows a term.
//!
//! Two analyzers are built on it. [`words`] lower-cases, and is what the
//! exact fields and the similarity engine use. [`stems`] also reduces each
//! word to its English stem, for the one field that lets `plans` find `plan`.

use std::iter::Peekable;
use std::str::CharIndices;

use tantivy::tokenizer::{
    Language, LowerCaser, Stemmer, TextAnalyzer, Token, TokenStream, Tokenizer,
};

/// The name the index's schema knows [`words`] by.
pub(crate) const WORDS: &str = "tv_words";

/// The name the index's schema knows [`stems`] by.
pub(crate) const STEMS: &str = "tv_stems";

/// Splits text into runs of letters and digits, and gives each character of
/// a script written without spaces a word of its own.
#[derive(Clone, Default)]
pub(crate) struct NoteTokenizer {
    token: Token,
}

/// The words of one text, from [`NoteTokenizer`].
pub(crate) struct NoteTokenStream<'a> {
    text: &'a str,
    chars: Peekable<CharIndices<'a>>,
    token: &'a mut Token,
}

impl Tokenizer for NoteTokenizer {
    type TokenStream<'a> = NoteTokenStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> NoteTokenStream<'a> {
        self.token.reset();
        NoteTokenStream {
            text,
            chars: text.char_indices().peekable(),
            token: &mut self.token,
        }
    }
}

impl TokenStream for NoteTokenStream<'_> {
    fn advance(&mut self) -> bool {
        self.token.text.clear();
        self.token.position = self.token.position.wrapping_add(1);
        while let Some((start, first)) = self.chars.next() {
            if !first.is_alphanumeric() {
                continue;
            }
            let mut end = start + first.len_utf8();
            if !is_unspaced(first) {
                while let Some(&(at, next)) = self.chars.peek() {
                    if !next.is_alphanumeric() || is_unspaced(next) {
                        break;
                    }
                    end = at + next.len_utf8();
                    self.chars.next();
                }
            }
            self.token.offset_from = start;
            self.token.offset_to = end;
            self.token.text.push_str(&self.text[start..end]);
            return true;
        }
        false
    }

    fn token(&self) -> &Token {
        self.token
    }

    fn token_mut(&mut self) -> &mut Token {
        self.token
    }
}

/// Whether `c` belongs to a script written without spaces between words:
/// Chinese characters, Japanese kana, Korean hangul and Bopomofo.
///
/// Hangul is here although Korean puts spaces between phrases, because a
/// phrase is a word with its particles attached: 도서관에서 is "at the
/// library", and a search for 도서관 should find it.
fn is_unspaced(c: char) -> bool {
    matches!(c,
        '\u{1100}'..='\u{11FF}'       // Hangul jamo
        | '\u{2E80}'..='\u{2FDF}'     // CJK and Kangxi radicals
        | '\u{3040}'..='\u{30FF}'     // Hiragana and katakana
        | '\u{3100}'..='\u{318F}'     // Bopomofo, hangul compatibility jamo
        | '\u{31A0}'..='\u{31BF}'     // Bopomofo extended
        | '\u{31F0}'..='\u{31FF}'     // Katakana phonetic extensions
        | '\u{3400}'..='\u{4DBF}'     // CJK extension A
        | '\u{4E00}'..='\u{9FFF}'     // CJK unified ideographs
        | '\u{A960}'..='\u{A97F}'     // Hangul jamo extended A
        | '\u{AC00}'..='\u{D7FF}'     // Hangul syllables, jamo extended B
        | '\u{F900}'..='\u{FAFF}'     // CJK compatibility ideographs
        | '\u{FF66}'..='\u{FF9F}'     // Halfwidth katakana
        | '\u{20000}'..='\u{3FFFF}'   // CJK extensions B and later
    )
}

/// Words as written, lower-cased.
pub(crate) fn words() -> TextAnalyzer {
    TextAnalyzer::builder(NoteTokenizer::default())
        .filter(LowerCaser)
        .build()
}

/// Words lower-cased and reduced to their English stems, so `megawatt-hours`
/// and `megawatt-hour` index the same two terms.
///
/// The stemmer only strips English endings. A word in another language
/// either passes through unchanged or loses an ending that looks English,
/// and it does so the same way in a note and in a query, so the two still
/// meet. Characters outside the Latin alphabet are left alone.
pub(crate) fn stems() -> TextAnalyzer {
    TextAnalyzer::builder(NoteTokenizer::default())
        .filter(LowerCaser)
        .filter(Stemmer::new(Language::English))
        .build()
}

/// The terms `analyzer` makes of `text`, in order.
pub(crate) fn terms(analyzer: &mut TextAnalyzer, text: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut stream = analyzer.token_stream(text);
    while stream.advance() {
        terms.push(stream.token().text.clone());
    }
    terms
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(text: &str) -> Vec<String> {
        terms(&mut words(), text)
    }

    #[test]
    fn words_split_on_anything_that_is_not_a_letter_or_digit() {
        assert_eq!(
            split("Don't e-mail alice@example.com, see K8s_notes!"),
            [
                "don", "t", "e", "mail", "alice", "example", "com", "see", "k8s", "notes"
            ]
        );
    }

    /// Tantivy's default tokenizer drops a word of 40 bytes or more, which
    /// is a Git commit hash.
    #[test]
    fn a_long_word_is_kept_whole() {
        let sha = "3f786850e387550fdab836ed7e6dc881de23001b";
        assert_eq!(
            split(&format!("commit {sha} landed")),
            ["commit", sha, "landed"]
        );
        let long = "x".repeat(5000);
        assert_eq!(split(&long), [long]);
    }

    #[test]
    fn each_character_of_an_unspaced_script_is_a_word() {
        assert_eq!(split("図書館で本"), ["図", "書", "館", "で", "本"]);
        assert_eq!(split("学习中文"), ["学", "习", "中", "文"]);
        assert_eq!(split("도서관에서"), ["도", "서", "관", "에", "서"]);
        assert_eq!(split("コーヒー"), ["コ", "ー", "ヒ", "ー"]);
    }

    #[test]
    fn mixed_scripts_split_where_the_script_changes() {
        assert_eq!(
            split("Rustで書いた tool2を使う"),
            ["rust", "で", "書", "い", "た", "tool2", "を", "使", "う"]
        );
    }

    /// Positions count words, so the characters of 図書館 are adjacent and a
    /// phrase query can require them together.
    #[test]
    fn positions_and_offsets_follow_the_words() {
        let mut analyzer = words();
        let text = "a 図書 b";
        let mut stream = analyzer.token_stream(text);
        let mut seen = Vec::new();
        while stream.advance() {
            let token = stream.token();
            seen.push((token.position, &text[token.offset_from..token.offset_to]));
        }
        assert_eq!(seen, [(0, "a"), (1, "図"), (2, "書"), (3, "b")]);
    }

    #[test]
    fn stems_reduce_english_endings_and_leave_other_scripts_alone() {
        let mut analyzer = stems();
        assert_eq!(
            terms(&mut analyzer, "megawatt-hours"),
            terms(&mut analyzer, "Megawatt-Hour")
        );
        assert_eq!(terms(&mut analyzer, "planning plans"), ["plan", "plan"]);
        assert_eq!(terms(&mut analyzer, "図書館"), ["図", "書", "館"]);
        assert_eq!(terms(&mut analyzer, "größe"), ["größe"]);
    }
}
