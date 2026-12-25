pub use otohane_perception::g2p::VERSION;
use std::io;

pub fn hiragana(texts: &[&str]) -> io::Result<Vec<String>> {
    texts
        .iter()
        .map(|s| otohane_perception::g2p::hiragana(s).map_err(io::Error::other))
        .collect()
}
