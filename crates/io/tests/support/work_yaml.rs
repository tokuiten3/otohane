pub fn work_yaml(tracks: &str, script: &str, edit: &str) -> String {
    format!(
        "schema: otohane.work.v1\nwork_id: W\noutput: out\ntracks:\n{tracks}script: '{script}'\naudio: {{edit: '{edit}'}}\n"
    )
}
