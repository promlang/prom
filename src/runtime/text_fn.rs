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
            _ => TextFn::Unknown,
        }
    }
}
