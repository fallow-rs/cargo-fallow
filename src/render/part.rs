//! Per-check human body and SARIF rendering for [`crate::part::Part`].

use serde_json::Value;

use crate::part::{Body, Part};
use crate::render;

/// The human body of one check part without its gate block.
pub fn human_body(part: &Part) -> String {
    match &part.body {
        Body::Parse => String::new(),
        Body::Legacy(legacy) => without_gates(&legacy.human).to_owned(),
    }
}

/// The SARIF log of one check part.
pub fn sarif(part: &Part) -> Value {
    match &part.body {
        Body::Parse => render::parse_sarif(&part.section.gates),
        Body::Legacy(legacy) => legacy.sarif.clone(),
    }
}

/// The text of a check without its gate block. The block starts at the last
/// line `Gates:` and goes to the end.
fn without_gates(text: &str) -> &str {
    match text.rfind("Gates:") {
        Some(start) if text[..start].is_empty() || text[..start].ends_with('\n') => &text[..start],
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_block_goes_and_the_body_stays() {
        assert_eq!(without_gates("a\nb\n\nGates:\n  x: pass\n"), "a\nb\n\n");
        assert_eq!(without_gates("Gates:\n  x: pass"), "");
        assert_eq!(without_gates("no block"), "no block");
        assert_eq!(without_gates("text Gates: inline"), "text Gates: inline");
    }
}
