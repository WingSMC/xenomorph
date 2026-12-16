//! Refresh the checked-in TextMate fallback without reformatting the grammar.
use std::fs;
use std::path::Path;

use xenomorph_common::semantic::BUILTIN_TYPES;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../extensions/vscode/syntaxes/xenomorph.tmLanguage.json");
    let source = fs::read_to_string(&path)?;
    let grammar: serde_json::Value = serde_json::from_str(&source)?;
    let old = grammar["repository"]["type-references"]["patterns"]
        .as_array()
        .and_then(|rules| {
            rules
                .iter()
                .find(|rule| rule["name"] == "support.type.primitive.xenomorph")
        })
        .and_then(|rule| rule["match"].as_str())
        .ok_or("Missing TextMate builtin type rule")?;
    let names = BUILTIN_TYPES
        .iter()
        .map(|ty| ty.name)
        .collect::<Vec<_>>()
        .join("|");
    let pattern = format!(r"\b({names})\b");
    if old != pattern {
        let needle = serde_json::to_string(old)?;
        if source.matches(&needle).count() != 1 {
            return Err("Expected one TextMate builtin type pattern".into());
        }
        fs::write(
            path,
            source.replace(&needle, &serde_json::to_string(&pattern)?),
        )?;
    }
    Ok(())
}
