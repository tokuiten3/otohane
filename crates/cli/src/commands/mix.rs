use super::cli_args::{ArgCursor, FlagError};
use super::{arguments::frame_range, recording::Settings, state::normalize_output_path};
use crate::pass::mix_inputs;
use crate::util::{invalid, read_json, InvalidResultExt};
use otohane_render::soundcraft::native::{render::mix, session};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io, path::Path};

pub(super) const HELP: &str = r#"mix は通常 build の声と SE を SoundCraft で仕上げます。元の build の外に新規 --out DIR を指定します。
  --config は JSON。voice と se の各 inserts → 各 gain_db → 合算 → master の inserts → master の gain_db の順です。
  例 {"voice":{"inserts":[{"plugin":"compressor","params":{"threshold":-18,"ratio":2}}]},"se":{"gain_db":-2},"master":{"inserts":[{"plugin":"maximizer","params":{"threshold":-2,"ceiling":-1}}]}}
  inserts は先頭から最大10個。各要素に "bypass":true、base64 の "state"、外部キーの "sidechain"（例 {"track_source":"voice","tap":"post"} または {"bus":"room"}）を指定できます。gain_db は -144〜+12（既定 0）。省略したバスは無加工です。
  追加ルーティングとして "buses": ["room"]、各ストリップの "sends": [{"bus":"room","level_db":-15,"pre_fader":true}] と "output"、追加 "tracks": [{"name":"...","source":"...wav" または "input":"room","strip":{...},"se":false}] を指定できます（"se":true の追加トラックは SE 無し voice.wav から除外します）。
  --plugins builtin は内蔵 ID・パラメータ、au / clap / vst3 は検出した外部プラグインを一覧します。macOS の AU は au:type:subtype:manufacturer を指定します。
  --cache-dir DIR で外部インサートを再利用します。プラグイン更新時は --cache-epoch ID を変更します。
  --tail SEC は残響の追加秒数（0〜300）、--timeout SEC はプロセスの制限時間（既定14400秒）です。
  --max-true-peak DBTP と --max-lufs LUFS は任意の上限です。どちらかを超えると出力を公開しません。
  --describe PLUGIN_ID は inserts に使えるパラメータ ID と初期値を返します。
  mix.wav（SE 有り）、voice.wav（SE 無し、同じマスター）、mix.scraft（元のステムを参照）、mix-report.json を出力します。
  --range は 48 kHz のフレーム半開区間。試聴用にこの区間の mix.wav だけを書き出します。セッションは全編です。
  試聴は最大 1 秒手前から処理します。LUFS・ピーク・LRA (lra_lu)・左右相関 (stereo_correlation) の計測範囲はこの助走を含む meter_range です。長い残響などは全編と異なることがあります。
  入力 build の確認結果は仕上げ後の音声には引き継ぎません。"#;

fn parse_options(args: &[String]) -> io::Result<BTreeMap<&str, &str>> {
    ArgCursor::new(args)
        .options(&[
            "--build-report",
            "--config",
            "--out",
            "--range",
            "--plugins",
            "--describe",
            "--cache-dir",
            "--cache-epoch",
            "--tail",
            "--timeout",
            "--max-true-peak",
            "--max-lufs",
        ])
        .map_err(|e| match e {
            FlagError::Duplicate(flag) | FlagError::Unknown(flag) => {
                invalid(format!("未対応または重複した引数 {flag}"))
            }
            FlagError::MissingValue(flag) => invalid(format!("{flag} に値が必要です")),
        })
}

fn parse_mix_options(options: &BTreeMap<&str, &str>) -> io::Result<mix::Options> {
    let number = |flag: &str| {
        options
            .get(flag)
            .map(|s| {
                s.parse::<f64>()
                    .map_err(|_| invalid(format!("invalid {flag}")))
            })
            .transpose()
    };
    Ok(mix::Options {
        cache: options.get("--cache-dir").map(std::path::PathBuf::from),
        epoch: options.get("--cache-epoch").copied().unwrap_or("1").into(),
        timeout: options
            .get("--timeout")
            .copied()
            .unwrap_or("14400")
            .parse()
            .or_invalid()?,
        tail: number("--tail")?.unwrap_or(0.),
        max_tp: number("--max-true-peak")?,
        max_lufs: number("--max-lufs")?,
    })
}

pub(super) fn run(args: &[String]) -> io::Result<Value> {
    let options = parse_options(args)?;
    let settings = Settings::open()?;
    settings.require_soundcraft()?;
    let binary = settings.soundcraft;
    if options.contains_key("--plugins") || options.contains_key("--describe") {
        if options.len() != 1 {
            return Err(invalid(
                "--plugins / --describe は各々単独で指定してください",
            ));
        }
        return match options.get("--plugins") {
            Some(kind) => mix::plugins(&binary, kind),
            None => mix::describe(&binary, options["--describe"]),
        }
        .or_invalid();
    }
    let required = |flag| {
        options
            .get(flag)
            .copied()
            .map(Path::new)
            .ok_or_else(|| invalid(format!("{flag} が必要です")))
    };
    let report = required("--build-report")?.canonicalize()?;
    let root = report
        .parent()
        .ok_or_else(|| invalid("build directory missing"))?;
    let out = normalize_output_path(required("--out")?)?;
    if out.starts_with(root) || out.try_exists()? {
        return Err(invalid(
            "--out は元の build の外の新規ディレクトリを指定してください",
        ));
    }
    let range = options
        .get("--range")
        .map(|s| frame_range("--range", Some(s)))
        .transpose()?;
    let config: mix::MixConfig = read_json(required("--config")?)?;
    let (build, hashes) = mix_inputs(&report)?;
    let parent = out
        .parent()
        .ok_or_else(|| invalid("--out の親ディレクトリがありません"))?;
    fs::create_dir_all(parent)?;
    let stage = tempfile::Builder::new()
        .prefix(".otohane-mix-")
        .tempdir_in(parent)?;
    let settings = parse_mix_options(&options)?;
    let audio = mix::render(
        &binary,
        &root.join("soundcraft"),
        &hashes,
        &config,
        range,
        stage.path(),
        &settings,
    )
    .or_invalid()?;
    let receipt = json!({
        "schema":"otohane.mix.v1","source_report":report, "build_id":build.id.to_hex(),
        "source_status":build.measured_status, "source_mix_sha256":build.mix_sha256.to_hex(),
        "stem_sha256":{"voice":hashes[0], "se":hashes[1]},
        "config":config, "preview":range.is_some(), "render":audio,
    });
    fs::write(
        stage.path().join("mix-report.json"),
        session::json_bytes(&receipt).or_invalid()?,
    )?;
    fs::write(
        stage.path().join("mix-report.sha256"),
        session::file_sha256(&stage.path().join("mix-report.json")).or_invalid()?,
    )?;
    otohane_persistence::move_path(stage.path(), &out).or_invalid()?;
    let _ = stage.keep();
    Ok(json!({"out":out, "report":receipt}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn negative_loudness_and_peak_limits_parse_with_space_or_equals() {
        let spaced = words(&[
            "--build-report",
            "build-report.json",
            "--config",
            "mix.json",
            "--out",
            "out",
            "--max-true-peak",
            "-1.0",
            "--max-lufs",
            "-14.0",
        ]);
        let opts = parse_mix_options(&parse_options(&spaced).unwrap()).unwrap();
        assert_eq!(opts.max_tp, Some(-1.0));
        assert_eq!(opts.max_lufs, Some(-14.0));

        let inline = words(&[
            "--build-report=build-report.json",
            "--config=mix.json",
            "--out=out",
            "--max-true-peak=-1.0",
            "--max-lufs=-14.0",
        ]);
        let opts = parse_mix_options(&parse_options(&inline).unwrap()).unwrap();
        assert_eq!(opts.max_tp, Some(-1.0));
        assert_eq!(opts.max_lufs, Some(-14.0));

        let missing = words(&["--max-true-peak", "--max-lufs", "-14.0"]);
        assert!(parse_options(&missing).is_err());
    }
}
