pub fn work_yaml(tracks: &str, script: &str, edit: &str) -> String {
    format!(
        "work_id: W\noutput: out\ntracks:\n{tracks}script: '{script}'\naudio: {{edit: '{edit}'}}\n"
    )
}
