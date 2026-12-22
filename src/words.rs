//! Words of the language that more than the parser needs: the phrases
//! the built-ins are written with, and the words that continue a value
//! (`prom fmt`, the warnings on old calls). Kept apart from the Rust parser
//! so that removing it (PROM-123) leaves them (spec/typed.md §6.60).

/// The built-ins, each with the phrase it is written with (spec/core.md
/// §5.8): what the warning on an old call `name(...)` (W0120) suggests.
/// The parser reads each phrase as a call of the built-in, so nothing after
/// it knows how the call was written.
pub const BUILTIN_PHRASES: &[(&str, &str)] = &[
    ("count", "`count of x`"),
    ("sum", "`sum of field in list`"),
    ("length", "`length of t`"),
    ("characters", "`characters of t`"),
    (
        "part",
        "`characters a to b of t`, or on a list `items a to b of list`",
    ),
    ("starts_with", "`t starts with p`"),
    ("ends_with", "`t ends with p`"),
    ("contains", "`t contains p`"),
    ("split", "`t split by s`"),
    ("lines", "`lines of t`"),
    ("join", "`list joined with s`"),
    ("trim", "`t trimmed`"),
    ("lower", "`t lowercased`"),
    ("upper", "`t uppercased`"),
    ("text_of", "`x as text`"),
    ("number_of", "`t as number`"),
    ("integer_of", "`t as integer`"),
    ("item", "`list[i]`"),
    ("first", "`first of list`"),
    ("last", "`last of list`"),
    ("read_file", "`read file path`"),
    ("is_letter", "`c is a letter`"),
    ("is_numeric", "`c is a digit`"),
    ("is_mark", "`c is a mark`"),
    ("normalize", "`t normalized`"),
    ("decompose", "`t decomposed`"),
    ("character_of", "`character of n`"),
    ("keys", "`keys of t`"),
    ("value_or", "`x otherwise d`"),
    ("sort", "`list sorted`, or `list sorted by field`"),
    ("div", "`a div b`"),
    ("rem", "`a mod b`"),
];

/// The phrase a built-in is written with, if `name` is one.
pub fn builtin_phrase(name: &str) -> Option<&'static str> {
    BUILTIN_PHRASES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, p)| *p)
}

/// Words that go on a value already read (`x as text`, `l sorted`, `a div
/// b`, `t starts with p`, ...), or that end one (`to`, `of`, `in`, ...).
/// Right after `characters`, `items` or `read file`, such a word means
/// those are names, not the start of a phrase.
pub fn continues_a_value(w: &str) -> bool {
    matches!(
        w,
        "of" | "to"
            | "in"
            | "by"
            | "with"
            | "as"
            | "has"
            | "from"
            | "then"
            | "using"
            | "about"
            | "while"
            | "trimmed"
            | "sorted"
            | "split"
            | "joined"
            | "lowercased"
            | "uppercased"
            | "normalized"
            | "decomposed"
            | "div"
            | "mod"
            | "starts"
            | "ends"
            | "contains"
    )
}
