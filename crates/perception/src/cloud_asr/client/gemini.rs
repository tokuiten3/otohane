use super::*;
use std::process::Stdio;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

async fn read(pipe: impl AsyncRead + Unpin) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > LIMIT {
        return Err(unavailable());
    }
    Ok(bytes)
}

async fn run(cli: &Path, args: &[&str]) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    let mut command = Command::new(cli);
    for (name, _) in std::env::vars_os() {
        let key = name.to_string_lossy().to_ascii_uppercase();
        if key.starts_with("GEMINI_") || key == "PROXY" || key.ends_with("_PROXY") {
            command.env_remove(name);
        }
    }
    let mut child = command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| unavailable())?;
    let stdout = child.stdout.take().ok_or_else(unavailable)?;
    let stderr = child.stderr.take().ok_or_else(unavailable)?;
    let (out, err) = tokio::try_join!(read(stdout), read(stderr))?;
    Ok((child.wait().await?.code().unwrap_or(-1), out, err))
}

pub(super) async fn check_auth(cli: &Path) -> Result<()> {
    let (code, out, _) = timeout(
        Duration::from_secs(10),
        run(
            cli,
            &[
                "whoami",
                "--no-interactive",
                "--output-format",
                "json",
                "--jq",
                r#".credentials["api-key"].source"#,
            ],
        ),
    )
    .await
    .map_err(|_| unavailable())??;
    if code != 0
        || !matches!(
            String::from_utf8_lossy(&out).trim(),
            "keyring" | "\"keyring\""
        )
    {
        return Err(unavailable());
    }
    Ok(())
}

impl Client {
    pub(super) async fn gemini_cli(&self, cli: &Path, wav: &[u8]) -> Result<Reply> {
        let dir = tempfile::Builder::new().prefix("cloud-asr-").tempdir()?;
        let window = dir.path().join("window.wav");
        fs::write(&window, wav)?;
        let body=json!({"store":false,"generation_config":{"thinking_level":self.descriptor["thinking_level"]}}).to_string();
        let (code, out, err) = run(
            cli,
            &[
                "--agent-mode",
                "agent",
                "run",
                &self.prompt,
                "-i",
                window.to_str().ok_or_else(invalid)?,
                "-m",
                self.descriptor["model"].as_str().ok_or_else(invalid)?,
                "--stream=false",
                "--output-format",
                "json",
                "--no-interactive",
                "--server-url",
                "https://generativelanguage.googleapis.com",
                "--body",
                &body,
            ],
        )
        .await?;
        if code != 0 {
            let detail: Value = serde_json::from_slice(&err).unwrap_or_default();
            return match code {
                1 => failure(
                    detail["status_code"]
                        .as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .unwrap_or(0),
                    &detail,
                    Duration::ZERO,
                ),
                2 if detail["error"]["code"] == "safety" => Err(unavailable()),
                3 => Err(unavailable()),
                _ => Err(Error::runtime("Gemini CLI failed")),
            };
        }
        let body: Value = serde_json::from_slice(&out).map_err(|_| unavailable())?;
        if body["status"] != "completed" || !body["error"].is_null() {
            return Err(unavailable());
        }
        let mut text = None;
        for step in body["steps"].as_array().ok_or_else(unavailable)? {
            match step["type"].as_str() {
                Some("model_output") => text
                    .get_or_insert_with(String::new)
                    .push_str(&texts(&step["content"], true)?),
                Some("refusal" | "safety_filter") | None => return Err(unavailable()),
                _ => (),
            }
        }
        Ok(Reply::Text(text.ok_or_else(unavailable)?))
    }
}
