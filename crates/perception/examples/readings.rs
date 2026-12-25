use otohane_io::script::{LineKind, Script};
use otohane_perception::g2p::{hiragana, morphemes};
use std::{io, path::PathBuf};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or_else(|| io::Error::other("expected script path"))?,
    );
    let script = Script::load(&path)?;
    for line in script.lines {
        if let LineKind::Dialogue(text) | LineKind::Performance(text) = line.kind {
            let text = script
                .readings
                .get(&line.id)
                .map_or(text.as_str(), |r| r.0.as_str());
            println!(
                "{}",
                serde_json::json!({"id":line.id,"text":text,"reading":hiragana(text)?,"words":morphemes(text)?})
            );
        }
    }
    Ok(())
}
