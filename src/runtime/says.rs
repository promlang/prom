//! What a run says when it stops with an error (spec/errors.md, "When a
//! run stops"). Every engine takes the text from here: both virtual
//! machines, native code (through the kernel function it calls to fail,
//! never from text in the generated code) and the playground, so they
//! cannot say different things. A built-in is named the way a program
//! writes it, by its phrase (`a mod b`, `sorted`, `as text`, spec/core.md
//! §5.8), never by its name inside prom (`rem`, `sort`, `text_of`); the
//! checker names them with the same words ([`phrase_words`]).
//!
//! Only the paths that fail call these, so a run that goes well never
//! does: each is kept out of line.

use crate::ops::BinOp;

/// The words of a built-in's phrase, as messages name it: `count of`,
/// `sorted`, `mod`, `as text`. A name that is not a built-in's (`has`,
/// `-`, `for each ... from`) is given back as it is.
pub fn phrase_words(name: &str) -> &str {
    match name {
        "count" => "count of",
        "sum" => "sum of",
        "length" => "length of",
        "characters" => "characters of",
        "part" => "characters a to b of",
        "starts_with" => "starts with",
        "ends_with" => "ends with",
        "lines" => "lines of",
        "split" => "split by",
        "join" => "joined with",
        "trim" => "trimmed",
        "lower" => "lowercased",
        "upper" => "uppercased",
        "text_of" => "as text",
        "number_of" => "as number",
        "integer_of" => "as integer",
        "first" => "first of",
        "last" => "last of",
        "read_file" => "read file",
        "is_letter" => "is a letter",
        "is_numeric" => "is a digit",
        "is_mark" => "is a mark",
        "normalize" => "normalized",
        "decompose" => "decomposed",
        "character_of" => "character of",
        "keys" => "keys of",
        "value_or" => "otherwise",
        "sort" => "sorted",
        "rem" => "mod",
        "byte of" => "byte i of",
        "bytes of" => "bytes a to b of",
        other => other,
    }
}

/// A kind of value (`Value::kind`) as a sentence says it: `a number`,
/// `text`, `a list`.
pub fn a_kind(kind: &str) -> &str {
    match kind {
        "integer" => "a whole number",
        "number" => "a number",
        "missing" => "a missing value",
        "list" => "a list",
        "record" => "a record",
        "answer" => "an answer",
        "table" => "a table",
        "bytes" => "bytes",
        other => other,
    }
}

/// `` `count of` works on a list, text or a table, but this is a number ``.
#[cold]
#[inline(never)]
pub fn works_on(name: &str, what: &str, kind: &str) -> String {
    format!(
        "`{}` works on {what}, but this is {}",
        phrase_words(name),
        a_kind(kind)
    )
}

/// A built-in given something other than text.
#[cold]
#[inline(never)]
pub fn needs_text(name: &str, kind: &str) -> String {
    works_on(name, "text", kind)
}

/// A built-in given something other than a whole number where it takes one
/// (the positions of `characters a to b of`, both sides of `div`).
#[cold]
#[inline(never)]
pub fn needs_whole_number(name: &str, kind: &str) -> String {
    format!(
        "`{}` needs a whole number here, but this is {}",
        phrase_words(name),
        a_kind(kind)
    )
}

/// `a div b`, `a mod b` (`name` is `div` or `rem`) or `a / b` (`name` is
/// `/`) with `b` zero.
#[cold]
#[inline(never)]
pub fn divide_by_zero(name: &str) -> String {
    let op = phrase_words(name);
    format!("`a {op} b`: can't divide by zero (the number after `{op}` is 0)")
}

/// Whole-number arithmetic past the whole numbers.
pub const TOO_LARGE: &str = "the number is too large: whole numbers go from \
     -9223372036854775808 to 9223372036854775807";

/// A value the checker found is there, missing when the run reaches it:
/// a fault of prom, not of the program.
pub const THERE: &str =
    "a value that should be there is missing; this is a fault in prom, please report it";

/// Flows that ran each other more than `max` levels deep.
#[cold]
#[inline(never)]
pub fn too_deep(max: usize) -> String {
    format!(
        "flows ran each other more than {max} levels deep; \
         check that each flow that runs itself has a case that finishes without running itself again"
    )
}

/// A `when` with no `otherwise:` given a value none of its branches has.
#[cold]
#[inline(never)]
pub fn no_when(v: &dyn std::fmt::Display) -> String {
    format!("`when` has no branch for `{v}`, and no `otherwise:`")
}

/// `set t[k] to x` with `x` missing.
#[cold]
#[inline(never)]
/// `key` as [`crate::typed::TKey::shown`] shows it: a text in quotes, an
/// integer as it is.
pub fn missing_in_table(table: &str, key: &str) -> String {
    format!("can't keep `missing` in table `{table}` (key {key}); use `remove` to take a key out")
}

/// `first of` or `last of` (`name` is `first` or `last`) an empty list.
#[cold]
#[inline(never)]
pub fn empty_list(name: &str) -> String {
    format!(
        "`{}`: the list is empty, so it has no {name} item",
        phrase_words(name)
    )
}

/// `item i of l` (or `l[i]`) where the list has `n` items and `i` is not
/// one of them.
#[cold]
#[inline(never)]
pub fn no_item(i: i64, n: usize) -> String {
    match n {
        0 => format!("there is no item {i}: the list is empty"),
        1 => format!("there is no item {i}: the list has 1 item"),
        _ => format!("there is no item {i}: the list has {n} items, numbered from 1 to {n}"),
    }
}

/// `item i of x` where `x` is not a list or `i` not a whole number.
pub const NOT_AN_ITEM: &str = "only lists have numbered items, and the number must be whole";

/// `t split by ""`.
pub const SPLIT_BY_EMPTY: &str = "`split by`: the separator is empty text (\"\"); \
     to cut text into single characters, use `characters of t`";

/// `character of code` where `code` is no character's number.
#[cold]
#[inline(never)]
pub fn not_a_character(code: i64) -> String {
    format!("`character of`: {code} is not the number of any Unicode character")
}

/// `character code of` given a text of `n` characters, not one.
#[cold]
#[inline(never)]
pub fn not_one_character(n: usize) -> String {
    match n {
        0 => "`character code of` needs one character, but the text is empty".to_string(),
        n => format!("`character code of` needs one character, but the text has {n}"),
    }
}

/// `a shifted left by n` (and right, and rotated; `name` is the phrase's
/// words) with `n` outside 0 to 63.
#[cold]
#[inline(never)]
pub fn shifted_by(name: &str, n: i64) -> String {
    format!("`a {name} n`: can't move the bits by {n} (the number after `by` must be 0 to 63)")
}

/// How many bytes there are, as the messages about bytes say it.
fn there_are(n: usize) -> String {
    match n {
        0 => "the bytes are empty".to_string(),
        1 => "there is 1 byte".to_string(),
        n => format!("there are {n} bytes, numbered from 1 to {n}"),
    }
}

/// `byte i of b` where `b` has `n` bytes and `i` is not one of them
/// (spec/system.md §5.3): as `item i of l` says it.
#[cold]
#[inline(never)]
pub fn no_byte(i: i64, n: usize) -> String {
    format!("there is no byte {i}: {}", there_are(n))
}

/// `<kind> at i of b` (or `set <kind> at i of b to n`, `what` its words)
/// where bytes `i` to `i + width - 1` are not all in `b`, of `n` bytes.
#[cold]
#[inline(never)]
pub fn bytes_not_there(what: &str, i: i64, width: usize, n: usize) -> String {
    let last = i.saturating_add(width as i64 - 1);
    format!(
        "`{what}`: there are no bytes {i} to {last}: {}",
        there_are(n)
    )
}

/// `unsigned 64 bit ... at i of b` (`what`) above the largest integer;
/// `signed` is the same kind, signed.
#[cold]
#[inline(never)]
pub fn unsigned_too_large(what: &str, signed: &str) -> String {
    format!(
        "`{what}`: the value is above the largest whole number (9223372036854775807); \
         read it as `{signed}` to keep its bits"
    )
}

/// `float ... at i of b` (`what`) whose bits are infinite or not a number.
#[cold]
#[inline(never)]
pub fn not_a_float(what: &str) -> String {
    format!("`{what}`: the bytes are not a number prom can hold (infinite, or not a number)")
}

/// `add <kind> n to buf` or `set <kind> at i of buf to n` with `n` outside
/// what the kind holds (`kind` its words, `holds` what it holds).
#[cold]
#[inline(never)]
pub fn does_not_fit(kind: &str, n: &dyn std::fmt::Display, holds: &str) -> String {
    format!("{n} does not fit in `{kind}`, which holds {holds}")
}

/// `l as bytes` where item `k` of `l` is `n`, not a byte.
#[cold]
#[inline(never)]
pub fn not_a_byte_item(k: usize, n: i64) -> String {
    format!("`as bytes`: item {k} of the list is {n}, not a byte (0 to 255)")
}

/// A system operation (`read file p`, written out) refused or failed, and
/// why (spec/system.md §6.1).
#[cold]
#[inline(never)]
pub fn system(operation: &str, why: &str) -> String {
    format!("`{operation}`: {why}")
}

/// `l sorted by f` where an item of `l` is not a record.
#[cold]
#[inline(never)]
pub fn sort_needs_records(kind: &str) -> String {
    format!(
        "`sorted by` works on a list of records, but one item is {}",
        a_kind(kind)
    )
}

/// `l sorted` (or `sorted by`) meeting something that is not text or a
/// number to order by.
#[cold]
#[inline(never)]
pub fn sort_what(kind: &str) -> String {
    format!(
        "`sorted` puts text or numbers in order, but one item is {}",
        a_kind(kind)
    )
}

/// `l sorted` with text and numbers in one list.
pub const SORT_MIXED: &str = "`sorted` can't put text and numbers in one order";

/// `a is more than b` (and `<`, `<=`, `>=`) on values that are not numbers.
#[cold]
#[inline(never)]
pub fn cannot_compare(a: &str, b: &str) -> String {
    format!(
        "can't compare {} with {}: only numbers are more or less than each other",
        a_kind(a),
        a_kind(b)
    )
}

/// `a + b`, `a - b`, `a * b` or `a / b` on values it cannot work with.
#[cold]
#[inline(never)]
pub fn cannot_count(op: BinOp, a: &str, b: &str) -> String {
    let (x, y) = (a_kind(a), a_kind(b));
    match op {
        BinOp::Add if a == "text" || b == "text" => format!(
            "can't add {x} and {y}; to put a number in text, turn it into text first, \
             like `\"Total: \" + n as text`"
        ),
        BinOp::Add => format!("can't add {x} and {y}"),
        BinOp::Sub => format!("can't take {y} away from {x}"),
        BinOp::Mul => format!("can't multiply {x} by {y}"),
        _ => format!("can't divide {x} by {y}"),
    }
}

/// `name of x` (or `x.name`) where `x` is `missing`.
#[cold]
#[inline(never)]
pub fn field_of_missing(name: &str) -> String {
    format!(
        "can't read the field `{name}`: the value is missing; check it with `is not missing` first"
    )
}

/// `name of x` where `x`, of kind `kind`, is not a record.
#[cold]
#[inline(never)]
pub fn no_field(kind: &str, name: &str) -> String {
    format!("{} has no field `{name}`", a_kind(kind))
}

/// A field of option `option` of a choice with fields read on a value of
/// another option.
#[cold]
#[inline(never)]
pub fn not_that_option(field: &str, option: &str) -> String {
    format!("can't read the field `{field}`: the value is not `{option}`")
}

/// A field read on an answer of a choice without fields.
#[cold]
#[inline(never)]
#[cfg(not(target_arch = "wasm32"))]
pub fn field_of_answer(field: &str) -> String {
    format!("can't read the field `{field}` of an answer")
}

/// An `if`, `repeat while`, `not`, `and` or `or` on a value that is not
/// yes/no.
#[cold]
#[inline(never)]
pub fn not_yes_no(kind: &str) -> String {
    format!("a condition must be yes/no, but this is {}", a_kind(kind))
}

/// `sum of` or `sorted by` (`name` is `sum` or `sort`) without a field
/// name: only the old call form can write that.
#[cfg(not(target_arch = "wasm32"))]
pub fn needs_field_name(name: &str) -> &'static str {
    match name {
        "sum" => "`sum of` takes a field name, like `sum of amount in lines`",
        _ => "`sorted by` takes a field name, like `orders sorted by total`",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_ins_are_named_by_their_phrase() {
        assert_eq!(
            divide_by_zero("rem"),
            "`a mod b`: can't divide by zero (the number after `mod` is 0)"
        );
        assert_eq!(
            divide_by_zero("div"),
            "`a div b`: can't divide by zero (the number after `div` is 0)"
        );
        assert_eq!(
            works_on("sort", "a list", "integer"),
            "`sorted` works on a list, but this is a whole number"
        );
        assert_eq!(
            needs_text("text_of", "list"),
            "`as text` works on text, but this is a list"
        );
        assert_eq!(
            empty_list("first"),
            "`first of`: the list is empty, so it has no first item"
        );
        assert_eq!(no_item(4, 0), "there is no item 4: the list is empty");
        assert_eq!(no_item(0, 1), "there is no item 0: the list has 1 item");
        assert_eq!(
            no_item(4, 3),
            "there is no item 4: the list has 3 items, numbered from 1 to 3"
        );
    }
}
