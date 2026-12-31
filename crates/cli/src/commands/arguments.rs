use super::cli_args::ArgCursor;
use crate::util::{invalid, InvalidResultExt};
use std::{
    io,
    num::NonZeroUsize,
    path::{Path, PathBuf},
};

macro_rules! usage_catalog {
    (
        $first_usage:literal,
        $( $cmd:literal => $usage:literal ),+ $(,)?
    ) => {
        pub(super) const HELP: &str = concat!($first_usage $(, "\n", $usage )+);

        pub(super) fn command_usage(command: &str) -> Option<&'static str> {
            match command {
                $( $cmd => Some($usage), )+
                _ => None,
            }
        }
    };
}

usage_catalog!(
    "otohane --version [--json] | -V [--json] | --help | -h",
    "install" => "otohane install [--offline] [--verify] [--machine-home DIR] [--onnx-dir DIR] [--ort-lib FILE] [--json]",
    "doctor" => "otohane doctor [--machine-home DIR] [--json]",
    "init" => "otohane init [DIR] [--work-id ID] [--preset default|narration|dialogue|asmr] [--example] [--json]",
    "config" => "otohane config schema [--kind work|profile|machine|se-library|se-labels] [--json] | config show <WORK> [--json] | config explain <WORK> [KEY] [--json] | config validate <WORK> --json [--expect-hash SHA256]",
    "audio" => "otohane audio inspect WAV | audio compare --reference WAV --candidate WAV | audio trim WAV --start SEC --end SEC --out WAV [--fade-in SEC] [--fade-out SEC] | audio loop-check WAV [--json]",
    "se" => "otohane se brief WORK [--machine-home DIR] | se import WAV --label NAME --out DIR | se index <DIR> --out <FILE> [--json] | se check <LIBRARY> [--json] | se resolve <WORK> [--out <FILE>] [--force] [--machine-home DIR] [--json] | se audition <WORK> --out <DIR> [--build-report FILE] [--steps DB,...] [--cache FILE] [--record-verdict JSON] [--json]",
    "script" => "otohane script inspect <FILE> [--work WORK | --cast JSON] [--json]",
    "analyze" => "otohane analyze <work> --out DIR [--asr-transcript PATH] [--track ID] [--jobs N] [--json]",
    "build" => "otohane build <work> [--analysis DIR] --edit PATH --map PATH [--drop-heard PATH] [--final-asr] [--track ID] [--jobs N] [--json] [--draft]",
    "mix" => "otohane mix --build-report FILE --config FILE --out DIR [--range START:END] [--cache-dir DIR] [--cache-epoch ID] [--tail SEC] [--timeout SEC] [--max-true-peak DBTP] [--max-lufs LUFS] [--json]\notohane mix --plugins builtin|au|clap|vst3 [--json]\notohane mix --describe PLUGIN_ID [--json]",
    "check" => "otohane check <work> [--track ID] [--json] [--jobs N] [--audition-cache FILE] [--require-se-audition]\notohane check <work> [--analysis DIR] --edit PATH --map PATH [--drop-heard PATH] [--final-asr] [--track ID] [--jobs N] [--json] [--audition-cache FILE] [--require-se-audition]\notohane check <work> --build-report FILE [--analysis DIR] [--edit PATH] [--map PATH] [--drop-heard PATH] [--final-asr] [--track ID] [--jobs N] [--json]",
    "status" => "otohane status <work> [--analysis DIR] [--edit PATH] [--map PATH] [--drop-heard PATH] [--final-asr] [--track ID] [--jobs N] [--json]",
    "excerpt" => "otohane excerpt <work> --track ID (--from build [--build-report FILE] [--final-asr] | --from source [--analysis DIR] | --from final --audio WAV [--asr-transcript FILE]) (--selection FILE | --lines FROM-TO) --out DIR [--json]",
    "transcript" => "otohane transcript <work> --track ID --audio WAV [--asr-transcript FILE] --out DIR [--json]",
    "align" => "otohane align --audio FILE --script FILE --out DIR [--vtt] [--star-logp FLOAT] [--json]",
    "probe" => "otohane probe <work> --track ID (--from source --analysis DIR [--speaker ID --boundary-edge start|end] [--build-report FILE] | --from build --build-report FILE) --range START:END [--mint [START:END]] [--out DIR] [--json]",
    "map" => "otohane map <work> --track ID [--speaker ID] [--analysis DIR] [--out DIR] [--json]",
    "propose" => "otohane propose <work> --track ID [--analysis DIR] [--map [SPEAKER=]PATH ...] [--cache FILE] [--out FILE] [--json]",
    "pack" => "otohane pack asr (<work> --track ID [--speaker ID] [--out DIR] | --audio WAV --out DIR) [--mp4] [--json]\notohane pack drop <work> --track ID [--speaker ID] --edit FILE [--out DIR] [--cache FILE] [--context-sec SEC] [--max-reel-sec SEC] [--segment ID ...] [--mp4] [--json]\notohane pack mix (--build-report FILE | --mix-report FILE) --out DIR [--diff-from PREV_BUILD_REPORT] [--section-sec SEC] [--overlap-sec SEC] [--context-sec SEC] [--script FILE | --no-script] [--mp4] [--json]",
    "attest" => "otohane attest --pack DIR (--log JSONL ... [--verdicts FILE] | --verdicts FILE [--owner-confirm]) (--out FILE [--merge-cache FILE] | --diagnose) [--waveform-ncc-min FLOAT] [--json]",
    "reconcile" => "otohane reconcile (--build-report FILE | --mix-report FILE) --findings FILE [--findings FILE ...] [--pack DIR] [--part-offset N=SEC ...] [--post-mix-asr FILE] [--out FILE] [--json]",
);

pub(super) const ANALYZE_HELP: &str = r"analyze: --out DIR の下にトラック別の解析を保存します。
  --asr-transcript PATH は pack asr の回答を原音と照合し、外部送信なしで整列します。複数レーンは DIR/{project_id}/transcript.json またはレーン別パターンを指定します。
  --json の tracks[].artifacts にトラック別の analysis.json (otohane.analysis.v3) と補助の観測ファイルを返します。
  巻末の別録りを調べた場合は tail-pickups/<analysis_id>.json も artifacts に返します。
  map/build/check の --analysis には analyze の --out DIR を渡します。";
pub(super) const PROBE_HELP: &str = r"probe: --range START:END は指定音声の整数フレーム半開区間です。
  source は analyze の --out DIR または個別の解析版を指定します。比較用 --build-report を添えると完成音へ逆引きします。
  build は指定された封印済み build-report.json を使います。音声が公開済みなら incomplete も調査できます。
  --mint は原音の最も静かな窓から境界 ID を発行します。窓を絞るには --mint START:END を渡します。
  --out DIR は指定区間を PCM24 の probe.wav に保存します。--json は 20 ms ごとの測定値、活動区間、座標対応を返します。";
pub(super) const TRANSCRIPT_HELP: &str = r"transcript: 指定した完成音源を文字起こしし、台本行との対応と完成音上の範囲を transcript.json に保存します。
  --asr-transcript FILE を指定すると pack asr --audio の回答を完成音源と照合し、外部送信なしで整列します。
  --audio の WAV と作品の台本を使い、原音・編集状態・SE 素材庫・公開 build は使いません。
  時刻は整数フレームの半開区間で、未整列の発話には時刻を割り当てません。ASR の本文と台本の本文は区別します。
  --out DIR に既に同じ内容があれば冪等に成功し、異なる内容があれば拒否します。";
pub(super) const MAP_HELP: &str = r"map: analyze の --out DIR または個別の解析版を読みます。
  --analysis 省略時は <output>/tracks/<track>/analysis、--out 省略時は <output>/tracks/<track>/map（--speaker 指定時は <output>/tracks/<track>/map/<speaker>）を使います。
  新しい --out DIR に境界 ID の map.json、聴取用の PCM24 WAV、全域の edit.draft.json を保存します。
  語中切断の可能性がある ReadingEdge / CandidateEdge と、Minted 静音条件を満たす近接静音谷候補を splice-edge-hints.json に保存します。候補は自動採用しません。
  --json は map.json と同じ内容を標準出力に返します。";
pub(super) const RUNTIME_HELP: &str = r"実行環境:
  otohane install は機器ランタイムと整列モデルを準備・検証します。--verify は検証のみ。
  OTOHANE_HOME は絶対パス（既定 ~/.otohane、Windows は %LOCALAPPDATA%\otohane）。
  音素整列はローカル ONNX、読みは内蔵辞書を使用します。文字起こしはクラウド API・ローカルの OpenAI 互換サーバー・オフライン Agent ASR (pack asr + --asr-transcript) を選べます。
  クラウド API・ローカル互換サーバー・SE ライブラリ既定値は OTOHANE_HOME/config.toml (schema = otohane.machine.v1) で登録します。手順は docs/setup.md。
  OTOHANE_TEMP_ROOT (絶対パス、既定は OS の一時領域の otohane/、Linux で TMPDIR がなければ ~/.cache/otohane) は一時作業とキャッシュ用で、編集状態や公開物の保存先ではありません。
  開発用の検査は scripts/check --help。";

pub(super) const INPUT_HELP: &str = r"作品入力: <work> は schema: otohane.work.v1 の otohane.yaml を置いたディレクトリです。共通設定は preset: / extends: で継承します。最小例:
  schema: otohane.work.v1
  work_id: WORK
  output: build
  tracks:
    - id: Tr1
      script: 'script/Tr{n}.txt'
      audio: {edit: 'recording/Tr{nn}.wav'}
  パスは作品ディレクトリ基準。{track} はトラック名、{n} と {nn} は名前末尾の番号 (後者は最低 2 桁)。
  audio.processed は解析には使わず描画に使用し、全トラックで指定するか全て省略します。
  SE は se.labels に語と素材 ID（または path）を明示します (例: 波: {asset: wave})。
  editing.se.continuous_onset: require_voice_overlap で継続 SE の開始・切替・終了に台詞か演技の重なりを求めます。既定は allow_unmasked です。
  話者の音声設定 recording_session は通常発声 LUFS を共有する収録単位です。省略時は同一話者の default セッションです。通常発声がない場合は reference_lufs を指定します。
  voices の台本では bed_start と同じ話者の bed_stop で他の話者の台詞を挟むと、その区間に演技を重ねます。末尾は最大 0.35 秒でフェードします。editing.voice.overlay_gain_db (0 以下の dB) で role=overlay の裏トラック音量を下げられます。
  SE ゲインの上書きは作品ディレクトリの decisions/<track>.json の se_overrides に記録します。
  references: [{id: ref01, audio: 'recording/other.wav', note: 別シーン, kind: other_scene}] は参考音です。存在だけを確かめ、解析・編集・build・設定の識別子には入れません。kind: alternate_take には対象トラックを track: Tr1 で指定します。
  一括で受け取った音声のうち編集するものだけを tracks に、別シーンや比較用の音は references に置きます。
  check <work> --json で入力を検証し、inputs.edit と inputs.references に各音声の尺・チャンネル数・レートを返します。";

macro_rules! define_output_help {
    (
        build: $build:literal,
        check: $check:literal,
        status: $status:literal,
        jobs: $jobs:literal,
        excerpt: $excerpt:literal,
        exit_status: $exit_status:literal $(,)?
    ) => {
        pub(super) const BUILD_HELP: &str = $build;
        pub(super) const CHECK_HELP: &str = $check;
        pub(super) const STATUS_HELP: &str = $status;
        pub(super) const JOBS_HELP: &str = $jobs;
        pub(super) const EXCERPT_HELP: &str = $excerpt;
        pub(super) const EXIT_STATUS_HELP: &str = $exit_status;
        pub(super) const OUTPUT_HELP: &str = concat!(
            $build,
            "\n",
            $check,
            "\n",
            $status,
            "\n",
            $jobs,
            "\n\n",
            $excerpt,
            "\n\n",
            $exit_status
        );
    };
}

define_output_help!(
    build: r"build: 作品設定の <output>/<project_id>/<build_id>/ にトラック単位で公開します。
  --draft は未聴取でも専用 drafts/ に試聴 WAV を出力します。公開昇格はできず、ビルドキャッシュを無効にして未適用検査を draft.not_enforced に明記します。出力は artifacts、音源の識別子は draft_mix_sha256 に返します。公開版・status は通常の build で更新します。
  主な成果物は mix.wav (48 kHz stereo PCM24)、timeline.json、program-list.json、se-placements.json、analysis.json、edit.json。
  完成音の内容照合は既定で対象外。--final-asr で登録先へ完成音を送信し、結果を必須化します。
  出力の照合は render-manifest.json、検査結果は build-report.json、output-check.json、cutcheck-result.json。
  同じ build の内容を照合して再利用し、改変された成果物は上書きしません。QC の再利用には clean build の証跡も必要です。
  build-report.json の acceptance_inspection は QC と別の助言です。editor_fix は採用テイク・順序・切り口・間・gain を確認、producer_review は本人判断、production_dependency は SE・設定・測定など制作側の確認です。rerecord は原音側の不足に根拠がある候補で、再収録の決定ではありません。repair_candidate は補修して processed で再検査、resend_original は無加工 WAV の再確認（現行の観測からは自動で出さない）、unknown は根拠不足。build が止まった場合は --json に確認済みの収録側の結果を返し、完成 voice は unmeasured。",
    check: r"check: 作品入力または edit.v3 台帳を照合します。--build-report 指定時は公開物を照合し、--edit を添えると同じ編集に対する review の受領を反映します。
  audio.marker が未設定で同じ収録ディレクトリに対象トラックのマーカー音声がある場合は、unused_marker_track の警告を返します。
  本人の試聴判定がない SE ラベルを se_audition_pending として報告します。判定を参照する場合は --audition-cache FILE を指定します。
  --require-se-audition は未判定があると incomplete (2) を返します。
  stop と必須検査の未測定は受領では解除できません。
  build と事前の編集照合には --edit と --map が必要です。voices は単独・複数とも otohane.edit.v4（話者別 edit と allocations）、従来の audio は edit.v3 です。
  SE の allow_nonverbal_overlap は非語彙発声を跨ぐ配置を許可します。
  台帳では drop が時間削除、drop の in_place: true が同じ長さの消音、use の attenuation_db: 12 が尺を保つ 12 dB の減衰です。
  check --build-report と status は保存済みの参照を使います。絶対パスの参照は作品内に同じ末尾のパスがあれば優先します。--analysis / --edit / --map で参照先を指定できます。
  Review 所見・SE ゲイン上書き・実聴確認済みの台詞は、作品ディレクトリの decisions/<track>.json に accepted_findings（finding_id、fingerprint、reason）、se_overrides、heard_lines（line_id、segment_id、heard、note）として記録できます。
  複数トラック作品の build では全トラックを指定します。<project_id>/edit.json、<project_id>/map.json を持つフォルダか、{track}、{n}、{project_id} を含むパターンを指定します。
  話者別の map.json の <project_id> は <work_id>_<track>:voice:<speaker> です。Windows のフォルダ名では : を %3A と書きます。
  SE の se_key は台本の SE 行 ID または se:<台本中の全 SE 行の通し番号 (1 始まり)>:<ラベル> です。開始・停止はそれぞれの SE 行を参照します。",
    status: r"status: 現在の入力と公開物を照合します。--track 省略時は作品全体を対象にし、直近の build 試行は last_attempt に分けて報告します。
  複数トラックの status / check では、公開済み build の同じ SE ラベル・素材のレベル差を se_cross_track_findings に報告します。",
    jobs: r"  analyze / build / check / status の --jobs N はトラック実行の上限です (既定 2、利用可能 CPU 数で上限。並列 build は 12 分のトラック 1 本あたり約 2 GiB を使います)。ASR などの重い推論は別枠で直列化し、待機時間は推論 timeout に含めません。",
    excerpt: r"excerpt: 台本の行番号 (1 始まり) で区間を選び、<clip id>.wav (PCM24) と excerpt-report.json を出力します。
  --from final に限り --asr-transcript FILE で pack asr --audio の回答を使い、外部送信なしで整列できます。
  build: 検証済み complete の mix.wav。source: 現在の原音とそれに対応する解析。final: 指定 WAV を新たに解析 (事前の analyze は不要)。
  --lines FROM-TO は 1 区間。--selection は YAML/JSON (schema: otohane.excerpt-selection.v1、script_sha256 (入力台本の SHA-256)、clips: [{id, from, to, note (任意)}])。
  --selection では from に start、to に end も指定できます。位置なしの端を別の行に置き換えません。",
    exit_status: r"終了状態: 0 complete (処理完了)、2 incomplete (未完了・要確認。成果物があっても完了ではない)、
  3 waiting_for_user (本人に明示的に判断を依頼)、4 not_run (入力・依存・証跡などの拒否)。
  複数トラックの終了コードは最大値です。--json はトラックごとの状態と理由を返します。",
);

#[derive(PartialEq, Eq)]
pub(super) enum Command {
    Analyze {
        out: PathBuf,
        asr_transcript: Option<PathBuf>,
    },
    Build,
    Check(CheckTarget),
    Status,
    Excerpt {
        out: PathBuf,
        source: ExcerptSource,
        selection: ExcerptSelection,
    },
    Transcript {
        out: PathBuf,
        audio: PathBuf,
        asr_transcript: Option<PathBuf>,
    },
}
#[derive(PartialEq, Eq)]
pub(super) enum ExcerptSource {
    Build {
        report: Option<PathBuf>,
    },
    Source,
    Final {
        audio: PathBuf,
        asr_transcript: Option<PathBuf>,
    },
}
#[derive(PartialEq, Eq)]
pub(super) enum ExcerptSelection {
    File(PathBuf),
    Lines(String),
}
#[derive(PartialEq, Eq)]
pub(super) enum CheckTarget {
    Inputs {
        audition_cache: Option<PathBuf>,
        require_se_audition: bool,
    },
    Reports(Vec<PathBuf>),
}
impl Command {
    pub(super) fn stage(&self) -> &'static str {
        match self {
            Self::Analyze { .. } => "analyze",
            Self::Build => "build",
            Self::Check(_) => "check",
            Self::Status => "status",
            Self::Excerpt { .. } => "excerpt",
            Self::Transcript { .. } => "transcript",
        }
    }
    pub(super) fn finished_audio(&self) -> Option<&Path> {
        match self {
            Self::Transcript { audio, .. }
            | Self::Excerpt {
                source: ExcerptSource::Final { audio, .. },
                ..
            } => Some(audio),
            _ => None,
        }
    }
    pub(super) fn asr_transcript(&self) -> Option<&Path> {
        match self {
            Self::Analyze { asr_transcript, .. }
            | Self::Transcript { asr_transcript, .. }
            | Self::Excerpt {
                source: ExcerptSource::Final { asr_transcript, .. },
                ..
            } => asr_transcript.as_deref(),
            _ => None,
        }
    }
}

pub(super) struct Arguments {
    pub(super) command: Command,
    pub(super) work: PathBuf,
    pub(super) analysis: Option<PathBuf>,
    pub(super) edit: Option<PathBuf>,
    pub(super) drop_heard: Option<PathBuf>,
    pub(super) map: Option<PathBuf>,
    pub(super) tracks: Vec<String>,
    pub(super) jobs: Option<NonZeroUsize>,
    pub(super) draft: bool,
    pub(super) final_asr: bool,
}

pub(super) struct MapArguments {
    pub speaker: Option<String>,
    pub work: PathBuf,
    pub track: String,
    pub analysis: Option<PathBuf>,
    pub out: Option<PathBuf>,
}

pub(super) fn push_id(
    ids: &mut Vec<String>,
    args: &mut ArgCursor<'_>,
    label: &str,
) -> io::Result<()> {
    let id = args.value().ok_or_else(|| invalid(HELP))?;
    if ids.iter().any(|seen| seen == id) {
        return Err(invalid(format!("{label}が重複しています {id}")));
    }
    ids.push(id.to_owned());
    Ok(())
}

impl MapArguments {
    pub(super) fn parse(args: &[String]) -> io::Result<Self> {
        let mut args = ArgCursor::new(args);
        let work = args.value().ok_or_else(|| invalid(HELP))?;
        let (mut track, mut analysis, mut out) = (None, None, None);
        let mut speaker = None;
        while let Some(flag) = args.next() {
            let slot = match flag {
                "--speaker" => &mut speaker,
                "--track" => &mut track,
                "--analysis" => &mut analysis,
                "--out" => &mut out,
                _ => return Err(invalid(format!("未対応の引数 {flag}\n{HELP}"))),
            };
            if slot.is_some() {
                return Err(invalid(format!("引数が重複しています {flag}")));
            }
            let val = args.value().ok_or_else(|| invalid(HELP))?;
            if val.is_empty() {
                return Err(invalid(HELP));
            }
            *slot = Some(val);
        }
        let Some(track) = track else {
            return Err(invalid(HELP));
        };
        Ok(Self {
            work: work.into(),
            speaker: speaker.map(str::to_owned),
            track: track.into(),
            analysis: analysis.map(PathBuf::from),
            out: out.map(PathBuf::from),
        })
    }
}

impl Arguments {
    pub(super) fn parse(raw: &[String]) -> io::Result<Self> {
        let mut args = ArgCursor::new(raw);
        let name = args.next().ok_or_else(|| invalid(HELP))?;
        if !matches!(
            name,
            "analyze" | "build" | "check" | "status" | "excerpt" | "transcript"
        ) {
            return Err(invalid(HELP));
        }
        let work = args.value().ok_or_else(|| invalid(HELP))?;
        let (mut analysis, mut edit, mut map, mut drop_heard, mut audition_cache) =
            (None, None, None, None, None);
        let (mut tracks, mut jobs, mut check_build_reports) = (Vec::new(), None, Vec::new());
        let (mut draft, mut final_asr, mut require_se_audition) = (false, false, false);
        let (
            mut out,
            mut asr_transcript,
            mut build_report,
            mut from,
            mut audio,
            mut selection,
            mut lines,
        ) = (None::<PathBuf>, None, None, None, None, None, None);
        while let Some(flag) = args.next() {
            let slot = match (flag, name) {
                ("--draft", "build") if !draft => {
                    reject_switch_value(&args)?;
                    draft = true;
                    continue;
                }
                ("--final-asr", "build" | "check" | "status" | "excerpt") if !final_asr => {
                    reject_switch_value(&args)?;
                    final_asr = true;
                    continue;
                }
                ("--require-se-audition", "check") if !require_se_audition => {
                    reject_switch_value(&args)?;
                    require_se_audition = true;
                    continue;
                }
                ("--jobs", "analyze" | "build" | "check" | "status") => {
                    if jobs.is_some() {
                        return Err(invalid("引数が重複しています --jobs"));
                    }
                    jobs = Some(parse_jobs(args.next())?);
                    continue;
                }
                ("--track", _) => {
                    push_id(&mut tracks, &mut args, "トラック")?;
                    continue;
                }
                ("--build-report", "check") => {
                    let path = PathBuf::from(args.value().ok_or_else(|| invalid(HELP))?);
                    if check_build_reports.contains(&path) {
                        return Err(invalid(format!("引数が重複しています {flag}")));
                    }
                    check_build_reports.push(path);
                    continue;
                }
                ("--analysis", "build" | "check" | "status" | "excerpt") => &mut analysis,
                ("--out", "analyze" | "excerpt" | "transcript") => &mut out,
                ("--asr-transcript", "analyze" | "transcript" | "excerpt") => &mut asr_transcript,
                ("--audition-cache", "check") => &mut audition_cache,
                ("--edit", "build" | "check" | "status") => &mut edit,
                ("--drop-heard", "build" | "check" | "status") => &mut drop_heard,
                ("--map", "build" | "check" | "status") => &mut map,
                ("--build-report", "excerpt") => &mut build_report,
                ("--from", "excerpt") => &mut from,
                ("--audio", "excerpt" | "transcript") => &mut audio,
                ("--selection", "excerpt") => &mut selection,
                ("--lines", "excerpt") => &mut lines,
                _ => return Err(invalid(format!("未対応の引数 {flag}\n{HELP}"))),
            };
            if slot.is_some() {
                return Err(invalid(format!("引数が重複しています {flag}")));
            }
            *slot = Some(args.value().ok_or_else(|| invalid(HELP))?.into());
        }
        if map.is_some() && edit.is_none() && name != "status" && check_build_reports.is_empty() {
            return Err(invalid("--map には --edit が必要です"));
        }
        if drop_heard.is_some() && edit.is_none() {
            return Err(invalid("--drop-heard には対象の --edit が必要です"));
        }
        let command = match name {
            "analyze" => Command::Analyze {
                out: out.ok_or_else(|| invalid(HELP))?,
                asr_transcript,
            },
            "build" if edit.is_some() && map.is_some() => Command::Build,
            "check"
                if !check_build_reports.is_empty()
                    && audition_cache.is_none()
                    && !require_se_audition =>
            {
                Command::Check(CheckTarget::Reports(check_build_reports))
            }
            "check"
                if check_build_reports.is_empty()
                    && (if edit.is_some() {
                        map.is_some()
                    } else {
                        analysis.is_none()
                    }) =>
            {
                Command::Check(CheckTarget::Inputs {
                    audition_cache,
                    require_se_audition,
                })
            }
            "excerpt" => {
                let source = from.as_deref().and_then(Path::to_str);
                if asr_transcript.is_some() && source != Some("final") {
                    return Err(invalid("excerpt --asr-transcript requires --from final"));
                }
                if tracks.len() != 1 {
                    return Err(invalid(HELP));
                }
                let selection = match (selection, lines) {
                    (Some(path), None) => ExcerptSelection::File(path),
                    (None, Some(range)) => ExcerptSelection::Lines(
                        range
                            .into_os_string()
                            .into_string()
                            .map_err(|_| invalid(HELP))?,
                    ),
                    _ => return Err(invalid(HELP)),
                };
                let source = match source {
                    Some("build") if analysis.is_none() && audio.is_none() => {
                        ExcerptSource::Build {
                            report: build_report,
                        }
                    }
                    Some("source") if build_report.is_none() && audio.is_none() => {
                        ExcerptSource::Source
                    }
                    Some("final") if analysis.is_none() && build_report.is_none() => {
                        ExcerptSource::Final {
                            audio: audio.ok_or_else(|| invalid(HELP))?,
                            asr_transcript,
                        }
                    }
                    _ => return Err(invalid(HELP)),
                };
                Command::Excerpt {
                    out: out.ok_or_else(|| invalid(HELP))?,
                    source,
                    selection,
                }
            }
            "transcript" if tracks.len() == 1 => Command::Transcript {
                out: out.ok_or_else(|| invalid(HELP))?,
                audio: audio.ok_or_else(|| invalid(HELP))?,
                asr_transcript,
            },
            "status" => Command::Status,
            _ => return Err(invalid(HELP)),
        };
        Ok(Self {
            work: work.into(),
            command,
            analysis,
            edit,
            map,
            drop_heard,
            tracks,
            jobs,
            draft,
            final_asr,
        })
    }
}

pub(super) fn reject_switch_value(args: &ArgCursor<'_>) -> io::Result<()> {
    if args.has_inline_value() {
        let value = args.peek().unwrap_or_default();
        return Err(invalid(format!("未対応の引数 {value}\n{HELP}")));
    }
    Ok(())
}

fn parse_jobs(value: Option<&str>) -> io::Result<NonZeroUsize> {
    value
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|value| value.parse::<NonZeroUsize>().ok())
        .ok_or_else(|| invalid("--jobs には正の整数が必要です"))
}

pub(super) fn frame_range(flag: &str, value: Option<&str>) -> io::Result<[i64; 2]> {
    let value = value.ok_or_else(|| invalid(HELP))?;
    let (start, end) = value
        .split_once(':')
        .ok_or_else(|| invalid(format!("{flag} は START:END で指定します")))?;
    let start = start.parse::<i64>().or_invalid()?;
    let end = end.parse::<i64>().or_invalid()?;
    if start < 0 || start >= end {
        return Err(invalid(format!("{flag} は 0 <= START < END が必要です")));
    }
    Ok([start, end])
}

#[cfg(test)]
mod tests {
    use super::Arguments;
    use crate::commands::cli_args::parse_step_offsets;

    fn parse(words: &str) -> std::io::Result<Arguments> {
        Arguments::parse(
            &words
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn external_excerpt_requires_final() {
        for tail in [
            "--from other --lines 1-2",
            "--from source",
            "--from source --lines 1-2 --selection S",
        ] {
            assert_eq!(
                parse(&format!("excerpt W --track T --out out {tail}"))
                    .err()
                    .unwrap()
                    .to_string(),
                super::HELP
            );
        }
        for from in ["build", "source"] {
            let err=parse(&format!("excerpt work --track Tr1 --from {from} --lines 1-2 --out clips --asr-transcript response.json")).err().unwrap();
            assert!(err.to_string().contains("requires --from final"));
        }
    }

    #[test]
    fn switches_reject_inline_json() {
        for command in [
            "build W --edit E --map M --draft",
            "status W --final-asr",
            "check W --require-se-audition",
        ] {
            let error = parse(&format!("{command}=--json")).err().unwrap();
            assert_eq!(
                error.to_string(),
                format!("未対応の引数 --json\n{}", super::HELP)
            );
        }
    }

    #[test]
    fn switches_reject_inline_switches() {
        for word in ["x", "--final-asr", "--track=T"] {
            let error = parse(&format!("build W --edit E --map M --draft={word}"))
                .err()
                .unwrap();
            assert_eq!(
                error.to_string(),
                format!("未対応の引数 {word}\n{}", super::HELP)
            );
        }
    }

    #[test]
    fn removed_legacy_flags_and_commands_are_rejected() {
        for cmd in [
            "analyze work --out out --profile custom.json",
            "analyze work --out out --intake",
            "build work --edit edit.json --map map.json --intake-analysis intake",
            "audition-se work --out out",
        ] {
            assert!(parse(cmd).is_err(), "expected rejection for {cmd}");
        }
    }

    #[test]
    fn jobs_accepts_positive_values_for_work_commands() {
        for command in [
            "analyze work --out out",
            "build work --edit edit.json --map map.json",
            "check work",
            "status work",
        ] {
            assert_eq!(
                parse(&format!("{command} --jobs 4"))
                    .unwrap()
                    .jobs
                    .unwrap()
                    .get(),
                4
            );
        }
        assert_eq!(parse("check work").unwrap().jobs, None);
    }

    #[test]
    fn jobs_rejects_invalid_duplicate_and_unsupported_values() {
        for suffix in ["0", "-1", "1.5", "", "184467440737095516160", "1 --jobs 4"] {
            assert!(parse(&format!("check work --jobs {suffix}")).is_err());
        }
        assert!(parse("excerpt work --track Tr1 --from source --analysis analysis --selection selection.yaml --out out --jobs 2").is_err());
    }

    #[test]
    fn check_accepts_one_build_report_per_selected_track() {
        let first = "check work --track Tr1 --build-report out/Tr1/build/build-report.json";
        for (command, count) in [
            (first.to_owned(), 1),
            (
                format!("{first} --track Tr2 --build-report out/Tr2/build/build-report.json"),
                2,
            ),
        ] {
            let parsed = parse(&command).unwrap();
            assert!(
                matches!(parsed.command,super::Command::Check(super::CheckTarget::Reports(paths)) if paths.len()==count)
            );
        }
        assert!(parse(&format!(
            "{first} --build-report out/Tr1/build/build-report.json"
        ))
        .is_err());
    }

    #[test]
    fn transcript_accepts_one_track_with_finished_audio_and_rejects_edit_options() {
        let base = "transcript work --track Tr1 --audio finished.wav --out out";
        let parsed = parse(base).unwrap();
        assert_eq!(parsed.command.stage(), "transcript");
        assert_eq!(parsed.tracks, ["Tr1"]);
        for flags in [
            "--from final",
            "--edit edit.json",
            "--map map.json",
            "--analysis analysis",
            "--build-report report.json",
            "--selection selection.json",
            "--lines 1-2",
            "--draft",
            "--intake",
            "--intake-analysis analysis",
            "--track Tr2",
        ] {
            assert!(
                parse(&format!("{base} {flags}")).is_err(),
                "accepted {flags}"
            );
        }
        assert!(parse("transcript work --track Tr1 --out out --audio").is_err());
    }

    #[test]
    fn step_offsets_accept_signed_finite_values_and_reject_invalid_lists() {
        assert_eq!(
            parse_step_offsets(Some("-6, -0, +6, 12.5")).unwrap(),
            [-6.0, 0.0, 6.0, 12.5]
        );
        for invalid in [
            None,
            Some(""),
            Some("0,"),
            Some("NaN"),
            Some("inf"),
            Some("0,-0"),
        ] {
            assert!(parse_step_offsets(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn final_asr_is_allowed_on_build_check_status_and_excerpt() {
        for cmd in [
            "build work --edit edit.json --map map.json --final-asr",
            "check work --edit edit.json --map map.json --final-asr",
            "check work --build-report build/build-report.json --final-asr",
            "status work --final-asr",
            "excerpt work --track Tr1 --from build --lines 1-2 --out clips --final-asr",
        ] {
            assert!(
                parse(cmd).expect("valid --final-asr").final_asr,
                "expected final_asr=true for {cmd}"
            );
        }
        for bad in [
            "status work --final-asr --final-asr",
            "analyze work --out out --final-asr",
            "transcript work --track Tr1 --audio a.wav --out out --final-asr",
        ] {
            assert!(parse(bad).is_err(), "expected rejection for {bad}");
        }
    }

    #[test]
    fn map_arguments_allow_omitting_analysis_and_out() {
        let words: Vec<String> = ["work", "--track", "Tr1"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let parsed = super::MapArguments::parse(&words).expect("map defaults");
        assert_eq!(parsed.work, std::path::PathBuf::from("work"));
        assert_eq!(parsed.track, "Tr1");
        assert!(parsed.analysis.is_none());
        assert!(parsed.out.is_none());

        let empty_out: Vec<String> = ["work", "--track", "Tr1", "--out", ""]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(super::MapArguments::parse(&empty_out).is_err());
    }

    #[test]
    fn help_texts_stay_in_sync_with_v02_flags_and_decisions_layout() {
        for needle in [
            "config validate <WORK> --json [--expect-hash SHA256]",
            "se resolve <WORK> [--out <FILE>] [--force] [--machine-home DIR] [--json]",
            "[--drop-heard PATH] [--final-asr]",
            "(--build-report FILE | --mix-report FILE)",
            "[--post-mix-asr FILE]",
            "otohane map <work> --track ID [--speaker ID] [--analysis DIR] [--out DIR]",
            "otohane propose <work> --track ID [--analysis DIR]",
        ] {
            assert!(super::HELP.contains(needle), "HELP missing {needle}");
        }
        assert!(super::INPUT_HELP.contains("decisions/<track>.json"));
        assert!(!super::INPUT_HELP.contains("per_placement"));
        assert!(super::OUTPUT_HELP.contains("decisions/<track>.json"));
        assert!(super::OUTPUT_HELP.contains("se_overrides"));
        assert!(super::OUTPUT_HELP.contains("accepted_findings"));
        assert!(super::OUTPUT_HELP.contains("heard_lines"));
    }
}
