//! The built-ins that only look at their values, as the engines name them
//! once when a flow is lowered rather than by their name at every call.

/// The built-ins that only look at their values (spec §5.10).
#[derive(Clone, Copy, Debug)]
pub(super) enum TextFn {
    Length,
    Characters,
    Trim,
    Lower,
    Upper,
    Lines,
    StartsWith,
    EndsWith,
    Contains,
    Split,
    Join,
    TextOf,
    NumberOf,
    IntegerOf,
    IsLetter,
    IsNumeric,
    IsMark,
    Normalize,
    Decompose,
    CharacterOf,
    /// Character codes and positions (spec/system.md §3).
    CharacterCode,
    CharacterCodes,
    Position,
    /// Integers as bits (spec/system.md §4): `bit and`, `shifted left by`,
    /// `wrapping plus`, ...; `bit not`; `as unsigned text`; `as hex`.
    Bits(super::tir::IntOp),
    BitNot,
    UnsignedText,
    Hex,
    Unknown,
}

impl TextFn {
    pub(super) fn of(name: &str) -> TextFn {
        match name {
            "length" => TextFn::Length,
            "characters" => TextFn::Characters,
            "trim" => TextFn::Trim,
            "lower" => TextFn::Lower,
            "upper" => TextFn::Upper,
            "lines" => TextFn::Lines,
            "starts_with" => TextFn::StartsWith,
            "ends_with" => TextFn::EndsWith,
            "contains" => TextFn::Contains,
            "split" => TextFn::Split,
            "join" => TextFn::Join,
            "text_of" => TextFn::TextOf,
            "number_of" => TextFn::NumberOf,
            "integer_of" => TextFn::IntegerOf,
            "is_letter" => TextFn::IsLetter,
            "is_numeric" => TextFn::IsNumeric,
            "is_mark" => TextFn::IsMark,
            "normalize" => TextFn::Normalize,
            "decompose" => TextFn::Decompose,
            "character_of" => TextFn::CharacterOf,
            "character code of" => TextFn::CharacterCode,
            "character codes of" => TextFn::CharacterCodes,
            "position of" => TextFn::Position,
            "bit not" => TextFn::BitNot,
            "as unsigned text" => TextFn::UnsignedText,
            "as hex" => TextFn::Hex,
            _ => match super::tir::IntOp::of_bits(name) {
                Some(op) => TextFn::Bits(op),
                None => TextFn::Unknown,
            },
        }
    }
}
