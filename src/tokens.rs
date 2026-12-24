//! `prom tokens`: the tokens of a file as JSON Lines, as the lexer written in
//! prom gives them (spec/tokens.md; keep the two in sync).

/// The tokens the lexer written in prom gives (`tokens` of what
/// `lexer.lexed_of` or `parser.read_of` gives, records of `kind`, `text`,
/// `line` and `col`), one JSON object per line, keys in the fixed order
/// `kind`, `text`, `line`, `col`, each line ending in `\n`.
pub fn json_lines_of(lexed: &crate::value::Value) -> Result<String, String> {
    use crate::value::Value;
    let Value::Record(r) = lexed else {
        return Err(format!("not a record: {lexed}"));
    };
    let Some(Value::List(items)) = r.get("tokens") else {
        return Err("no list of tokens".to_string());
    };
    let mut out = String::new();
    for t in items.iter() {
        let Value::Record(t) = t else {
            return Err(format!("a token that is not a record: {t}"));
        };
        let text = |k: &str| match t.get(k) {
            Some(Value::Text(s)) => Ok(s.to_string()),
            _ => Err(format!("a token without `{k}`")),
        };
        let int = |k: &str| match t.get(k) {
            Some(Value::Int(n)) => Ok(*n),
            _ => Err(format!("a token without `{k}`")),
        };
        out.push_str(&format!(
            "{{\"kind\":\"{}\",\"text\":{},\"line\":{},\"col\":{}}}\n",
            text("kind")?,
            serde_json::Value::String(text("text")?),
            int("line")?,
            int("col")?,
        ));
    }
    Ok(out)
}
