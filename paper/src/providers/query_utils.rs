//! What a caller typed, as the providers' query languages read it.
//!
//! A query is either plain words, or an expression: one with an operator
//! between its terms, a `"quoted phrase"`, a `field:value` or a `wildcard*`
//! in it. An expression goes to a provider as it is written. Plain words ask for the papers that hold every
//! one of them, wherever they stand ([`every_word`]). Sent as one phrase, as
//! they once were, a topic is in hardly any paper: arXiv listed nothing for
//! 24 topics out of 24 and Europe PMC for 23 (2026-12-23). Asking for any of
//! the words fills the list, with more that is beside the point: of the best
//! 24 abstracts 13 were on the topic, with every word 15 (2026-12-24).

use crate::error::PaperError;

/// The operators the providers understand, all of them in capitals.
pub const OPERATORS: [&str; 4] = ["AND", "OR", "NOT", "ANDNOT"];

/// The words Lucene's English analyzer keeps out of an index
/// (`EnglishAnalyzer.ENGLISH_STOP_WORDS_SET`). arXiv finds next to nothing
/// for a query that asks for one of them, and Europe PMC reads a small `or`
/// as the operator.
const NOT_INDEXED: [&str; 33] = [
    "a", "an", "and", "are", "as", "at", "be", "but", "by", "for", "if", "in", "into", "is", "it",
    "no", "not", "of", "on", "or", "such", "that", "the", "their", "then", "there", "these",
    "they", "this", "to", "was", "will", "with",
];

/// What only makes a question of a query. A paper need not hold it to answer:
/// "how do large language models plan" found 112 papers at arXiv, and 5,719
/// without the first two words (2026-12-24).
const OF_A_QUESTION: [&str; 22] = [
    "what", "how", "why", "which", "who", "whom", "whose", "when", "where", "do", "does", "did",
    "can", "could", "should", "would", "may", "might", "has", "have", "had", "than",
];

/// Whether `query` is plain words and not an expression.
pub fn is_plain(query: &str) -> bool {
    !query.contains(['"', '*'])
        && !query
            .split_whitespace()
            .any(|word| OPERATORS.contains(&word) || names_a_field(word))
}

/// Whether a word asks one field for a value, as `AUTH:Smith` does. `BERT:`
/// at the end of a title's first half does not, nor does `3:1`.
fn names_a_field(word: &str) -> bool {
    word.trim_start_matches(['(', '+', '-'])
        .split_once(':')
        .is_some_and(|(field, value)| {
            !field.is_empty()
                && !value.is_empty()
                && field.chars().all(|c| c.is_ascii_alphabetic() || c == '_')
        })
}

/// Whether `c` parts one word from the next, as a space and punctuation do.
/// What is neither belongs to its word: an accent or a vowel sign that is a
/// character of its own, the joiner inside a Hindi or a Persian word.
fn parts_words(c: char) -> bool {
    match c {
        '-' | '\'' | '’' | '.' | '_' | '\u{200c}' | '\u{200d}' => false,
        '\0'..='\u{bf}'
        | '×'
        | '÷'
        | '\u{2000}'..='\u{2bff}'
        | '\u{3000}'..='\u{303f}'
        | '\u{ff00}'..='\u{ff20}' => !c.is_alphanumeric(),
        _ => c.is_whitespace(),
    }
}

/// The words of `text`. Whatever a query language would read as syntax (a
/// bracket, a colon, a wildcard, a slash) only parts one from the next.
fn words(text: &str) -> Vec<&str> {
    text.split(parts_words)
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
        .filter(|word| !word.is_empty())
        .collect()
}

/// Whether a word says something of what a query is about.
fn is_telling(word: &str) -> bool {
    let word = word.to_lowercase();
    !NOT_INDEXED.contains(&word.as_str()) && !OF_A_QUESTION.contains(&word.as_str())
}

/// A plain query as an expression for the papers that hold every one of the
/// words that tell what it is about; the papers that say the whole of it word
/// for word are found by that too, so one asked for by its title stands
/// first. `phrase` and `word` say a term in the provider's own language. A
/// query without any word is refused.
pub fn every_word(
    query: &str,
    phrase: impl Fn(&str) -> String,
    word: impl Fn(&str) -> String,
) -> Result<String, PaperError> {
    let said = words(query);
    let mut telling: Vec<&str> = said
        .iter()
        .copied()
        .filter(|word| is_telling(word))
        .collect();
    if telling.is_empty() {
        telling.clone_from(&said);
    }
    match telling.as_slice() {
        [] => Err(PaperError::InvalidInput(format!(
            "there is no word to search for in {query:?}"
        ))),
        [one] if said.len() == 1 => Ok(word(one)),
        several => {
            let all: Vec<String> = several.iter().map(|one| word(one)).collect();
            Ok(format!(
                "{} OR ({})",
                phrase(&said.join(" ")),
                all.join(" AND ")
            ))
        }
    }
}

/// `text` made safe to sit between the double quotes of a Lucene phrase
/// (`TITLE:"…"`, `doi:"…"`): a `"` in the text would otherwise close the
/// phrase and turn the rest of the user's words into query syntax.
pub fn escape_phrase(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_plain_and_an_operator_or_a_quote_makes_an_expression() {
        for plain in [
            "CRISPR",
            "autistic female",
            "sleep and memory",
            "cats or dogs",
            "BERT: pre-training of deep transformers",
            "a ratio of 3:1",
        ] {
            assert!(is_plain(plain), "{plain}");
        }
        for expression in [
            "neural AND networks",
            "autism OR ASD",
            "transformer NOT vision",
            "transformer ANDNOT vision",
            "\"autistic female\"",
            "\"deep learning\" attention",
            "PMCID:PMC7096777",
            "(AUTH:Smith) sleep",
            "autis* therapy",
        ] {
            assert!(!is_plain(expression), "{expression}");
        }
    }

    fn asked(query: &str) -> String {
        every_word(query, |said| format!("<{said}>"), str::to_string).unwrap()
    }

    #[test]
    fn every_word_that_tells_what_it_is_about_is_asked_for() {
        assert_eq!(
            asked("The effects of sleep deprivation on memory"),
            "<The effects of sleep deprivation on memory> OR \
             (effects AND sleep AND deprivation AND memory)"
        );
        assert_eq!(
            asked("How do cats recognize a voice?"),
            "<How do cats recognize a voice> OR (cats AND recognize AND voice)"
        );
        // A small `or` would be an operator.
        assert_eq!(asked("cats or dogs"), "<cats or dogs> OR (cats AND dogs)");
        assert_eq!(asked("CRISPR"), "CRISPR");
        assert_eq!(asked("the brain"), "<the brain> OR (brain)");
        // Nothing else in it: these words are all there is to ask for.
        assert_eq!(asked("to be"), "<to be> OR (to AND be)");
    }

    #[test]
    fn what_a_query_language_reads_as_syntax_only_parts_words() {
        assert_eq!(
            words("BERT: pre-training (deep) transformers?"),
            ["BERT", "pre-training", "deep", "transformers"]
        );
        assert_eq!(
            words("omega-3 [EPA/DHA] ~depression* ^2 -trial"),
            ["omega-3", "EPA", "DHA", "depression", "2", "trial"]
        );
        assert_eq!(
            words("Alzheimer's TNF-α GPT-4.1."),
            ["Alzheimer's", "TNF-α", "GPT-4.1"]
        );
        // An accent, a vowel sign and a joiner that are characters of their own.
        assert_eq!(words("Mu\u{308}ller, 2×3"), ["Mu\u{308}ller", "2", "3"]);
        assert_eq!(words("प्रकाश संश्लेषण"), ["प्रकाश", "संश्लेषण"]);
        assert_eq!(words("光合作用、植物"), ["光合作用", "植物"]);
    }

    #[test]
    fn a_query_without_a_word_is_refused() {
        let refused = every_word(" (?) ", str::to_string, str::to_string);
        assert!(
            matches!(refused, Err(PaperError::InvalidInput(_))),
            "{refused:?}"
        );
    }

    #[test]
    fn escape_phrase_keeps_a_quote_inside_the_phrase() {
        assert_eq!(escape_phrase(r#"say "hi" \ bye"#), r#"say \"hi\" \\ bye"#);
    }
}
