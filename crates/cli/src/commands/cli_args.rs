use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlobalFlags {
    pub json: bool,
}

pub fn strip_json_flag(args: &[String]) -> (bool, Vec<String>) {
    let mut json = false;
    let mut rest = Vec::with_capacity(args.len());
    for arg in args {
        if arg == "--json" {
            json = true;
        } else {
            rest.push(arg.clone());
        }
    }
    (json, rest)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitArgs {
    pub dir: PathBuf,
    pub work_id: Option<String>,
    pub preset: String,
    pub example: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DoctorArgs {
    pub machine_home: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptInspectArgs {
    pub script: PathBuf,
    pub work: Option<PathBuf>,
    pub cast_json: Option<String>,
}
