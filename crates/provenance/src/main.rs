#![forbid(unsafe_code)]

use std::{env, io, path::Path};

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    let result = match arguments.as_slice() {
        [] => hash_sources(),
        [operation, checkout, commit] if operation == "verify-checkout" => {
            checkout::verify(Path::new(checkout), commit.to_str().unwrap_or_default())
        }
        _ => {
            eprintln!("usage: otohane-provenance [verify-checkout <checkout> <commit>]");
            return 2;
        }
    };
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

fn hash_sources() -> io::Result<()> {
    let root = env::current_dir()?;
    println!("{}", otohane_provenance::Sources::collect(&root)?.sha256()?);
    Ok(())
}

mod checkout {
    use std::{io, path::Path};

    pub(super) fn verify(root: &Path, commit: &str) -> io::Result<()> {
        if commit.len() != 40
            || !commit
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "verify-checkout requires a full lowercase SHA-1",
            ));
        }
        otohane_provenance::checkout::require_clean(root, commit)
    }
}
