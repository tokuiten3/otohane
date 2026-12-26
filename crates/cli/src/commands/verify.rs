use std::{io, path::Path};

use crate::pass::verify_pack::{self, Inputs, Verification};

use super::invalid;

pub(super) const HELP: &str = r#"verify は公開済み build の完成音を --out DIR に切り出します。--out は build ディレクトリの外に指定します。
  manifest.json の required_clips は継ぎ目、SE、長尺区間、音量の確認が必要な wait / noise の削除です。sections は長尺クリップと区間が重なる継ぎ目・SE の索引です。
  dropped_clips は削除した原音とその適用ゲイン後の音量、前後に対応する完成音の位置を記録します。公開済みの edit.v3 がなく --edit で台帳を指定した場合も、聴取判定が必要な wait / noise を切り出します。
  複数話者の build に削除区間がある場合は、適用ゲイン後の音量を測定できないため mechanical_checks.blocking が true になります。
  non_quiet_wait_drop の原音は recommended_gain_db を適用して聴きます。--answers で required_clips の各判定を提出します。
  --post-mix-asr の形式は {"schema":"otohane.verify.post-mix-asr.v1","mix_sha256":"完成 WAV の SHA-256","coverage":[[0,完成音の総フレーム数]],"segments":[{"range":[開始フレーム,終了フレーム],"text":"発話"}]} です。
  range の代わりに program_start_frames / program_end_frames または program_start_ms / program_end_ms も使えます。範囲の終端は含みません。
  完了には complete の build、台詞重複検査の測定結果と、呼び出し時の --post-mix-asr が必要です。初回に検査した ASR は --out に束縛され、別の ASR を検査する場合は新しい --out を指定します。
  ASR の coverage は完成音全体を覆う必要があります。欠落は post_mix_asr.uncovered_ranges にフレーム範囲で返します。台詞がある場合は segments に空白以外の発話テキストが必要です。
  --answers の形式は {"schema":"otohane.verify.answers.v1","build_id":"…","manifest_sha256":"…","verdicts":[{"clip_id":"…","verdict":"pass"}]} です。fail と review には note が必要です。
  公開 build の edit.json を照合します。--edit を指定した場合は公開時の編集台帳との一致も照合します。--json は照合結果と機械検査の所見を返します。"#;

pub(super) fn run(args: &[String]) -> io::Result<Verification> {
    let mut args = super::util::ArgCursor::new(args);
    let work = args.value().ok_or_else(|| invalid(HELP))?;
    use super::util::FlagError;
    let options = args
        .options(&[
            "--track",
            "--build-report",
            "--edit",
            "--post-mix-asr",
            "--answers",
            "--out",
        ])
        .map_err(|e| match e {
            FlagError::Duplicate(flag) | FlagError::Unknown(flag) => {
                invalid(format!("未対応または重複した引数 {flag}"))
            }
            FlagError::MissingValue(flag) => invalid(format!("{flag} に値が必要です")),
        })?;
    let required = |flag| {
        options
            .get(flag)
            .copied()
            .ok_or_else(|| invalid(format!("{flag} が必要です")))
    };
    let optional = |flag| options.get(flag).map(Path::new);
    let project_config = &otohane_io::work::profile::load_project(Path::new(work), None)?;
    verify_pack::run(
        Inputs {
            work: Path::new(work),
            track: required("--track")?,
            build_report: Path::new(required("--build-report")?),
            edit: optional("--edit"),
            post_mix_asr: optional("--post-mix-asr"),
            answers: optional("--answers"),
            out: Path::new(required("--out")?),
        },
        project_config,
    )
}

pub(super) fn print(result: &Verification, json: bool) -> i32 {
    let serialized = if json {
        serde_json::to_string(result)
    } else {
        serde_json::to_string_pretty(result)
    };
    super::write_stdout(&serialized.expect("serializable verification result"));
    result.status.exit_code()
}
