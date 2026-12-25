use std::path::Path;

pub fn link_fixture(target: impl AsRef<Path>, link: impl AsRef<Path>, symbolic: bool) {
    let mut command = std::process::Command::new("ln");
    if symbolic {
        command.arg("-s");
    }
    assert!(command
        .arg(target.as_ref())
        .arg(link.as_ref())
        .status()
        .unwrap()
        .success());
}
