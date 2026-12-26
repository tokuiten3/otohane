use super::{
    cli_args::{extract_json_flag, parse_step_offsets},
    invalid,
    util::ArgCursor,
};
use crate::commands::util::InvalidResultExt;
use std::{
    io,
    num::NonZeroUsize,
    path::{Path, PathBuf},
};

pub(super) const HELP: &str = r"otohane --version | -V | --help | -h
otohane install [--offline] [--verify] [--machine-home DIR] [--onnx-dir DIR] [--ort-lib FILE] [--json]
otohane doctor [--machine-home DIR] [--json]
otohane init [DIR] [--work-id ID] [--preset default|narration|dialogue|asmr] [--example] [--json]
otohane config schema [--kind work|profile|machine|se-library|se-labels] [--json] | config show <WORK> [--json] | config explain <WORK> [KEY] [--json] | config validate <WORK> --json
otohane se index <DIR> --out <FILE> [--json] | se check <LIBRARY> [--json] | se resolve <WORK> [--out <FILE>] [--json] | se audition <WORK> --out <DIR> [--build-report FILE] [--steps DB,...] [--cache FILE] [--record-verdict JSON] [--json]
otohane script inspect <FILE> [--work WORK | --cast JSON] [--json]
otohane analyze <work> --out DIR [--asr-transcript PATH] [--intake] [--track ID] [--jobs N] [--json]
otohane build <work> [--analysis DIR] --edit PATH --map PATH [--drop-heard PATH] [--intake-analysis DIR] [--track ID] [--jobs N] [--json] [--draft]
otohane mix --build-report FILE --config FILE --out DIR [--range START:END] [--cache-dir DIR] [--cache-epoch ID] [--tail SEC] [--timeout SEC] [--max-true-peak DBTP] [--max-lufs LUFS] [--json]
otohane mix --plugins builtin|au|clap|vst3 [--json]
otohane mix --describe PLUGIN_ID [--json]
otohane check <work> [--track ID] [--json] [--jobs N] [--audition-cache FILE] [--require-se-audition]
otohane check <work> [--analysis DIR] --edit PATH --map PATH [--drop-heard PATH] [--track ID] [--jobs N] [--json] [--audition-cache FILE] [--require-se-audition]
otohane check <work> --build-report FILE [--analysis DIR] [--edit PATH] [--map PATH] [--track ID] [--jobs N] [--json]
otohane status <work> [--analysis DIR] [--edit PATH] [--map PATH] [--track ID] [--jobs N] [--json]
otohane excerpt <work> --track ID (--from build [--build-report FILE] | --from source [--analysis DIR] | --from final --audio WAV [--asr-transcript FILE]) (--selection FILE | --lines FROM-TO) --out DIR [--json]
otohane transcript <work> --track ID --audio WAV [--asr-transcript FILE] --out DIR [--json]
otohane align --audio FILE --script FILE --out DIR [--vtt] [--star-logp FLOAT] [--json]
otohane probe <work> --track ID (--from source --analysis DIR [--speaker ID --boundary-edge start|end] [--build-report FILE] | --from build --build-report FILE) --range START:END [--mint [START:END]] [--out DIR] [--json]
otohane map <work> --track ID [--speaker ID] --analysis DIR --out DIR [--json]
otohane propose <work> --track ID --analysis DIR [--map [SPEAKER=]PATH ...] [--cache FILE] [--lane-draft --speaker ID] --out FILE [--json]
otohane pack asr (<work> --track ID [--speaker ID] | --audio WAV) --out DIR [--mp4] [--json]
otohane pack drop <work> --track ID [--speaker ID] --edit FILE --out DIR [--cache FILE] [--context-sec SEC] [--max-reel-sec SEC] [--segment ID ...] [--mp4] [--json]
otohane pack mix (--build-report FILE | --mix-report FILE) --out DIR [--diff-from PREV_BUILD_REPORT] [--section-sec SEC] [--overlap-sec SEC] [--context-sec SEC] [--script FILE | --no-script] [--mp4] [--json]
otohane attest --pack DIR (--log JSONL ... [--verdicts FILE] | --verdicts FILE [--owner-confirm]) (--out FILE [--merge-cache FILE] | --diagnose) [--waveform-ncc-min FLOAT] [--json]
otohane reconcile --build-report FILE --findings FILE [--findings FILE ...] [--pack DIR] [--part-offset N=SEC ...] [--out FILE] [--json]
otohane verify <work> --track ID --build-report FILE [--edit FILE] [--post-mix-asr FILE] [--answers FILE] --out DIR [--json]
otohane audition-se <work> --out DIR [--steps DB,DB,...] [--cache FILE] [--record-verdict JSON] [--json]";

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
  新しい --out DIR に境界 ID の map.json、聴取用の PCM24 WAV、全域の edit.draft.json を保存します。
  語中切断の可能性がある ReadingEdge / CandidateEdge と、Minted 静音条件を満たす近接静音谷候補を splice-edge-hints.json に保存します。候補は自動採用しません。
  --json は map.json と同じ内容を標準出力に返します。";
pub(super) const AUDITION_SE_HELP: &str = r#"audition-se: 作品の se_labels を読み、実使用区間と多層パターンの PCM24 WAV、audition-manifest.json を --out DIR に出力します。
  音色確認版は最大サンプルピークを -1 dBFS に揃えます。両耳共通の倍率です。
  仮ミックス版はラベルと層の gain_db に前回公開 build の共通ゲインを加えます。build が無ければ標準声基準 (-34.46 LUFS、共通ゲイン 0 dB) を使います。
  --steps -6,0,6 は仮ミックスの設定ゲインを基準に、指定した dB 差の step_<offset>.wav を出力します。クリップする候補があれば候補全体を同じ量だけ下げます。
  切り出しがほぼ無音の場合は se_slice_mostly_silent を記録します。
  --cache FILE は適合判定を参照します。更新には --record-verdict JSON と --cache FILE を一緒に指定します。
  判定 JSON 例: {"schema":"otohane.se-audition-verdicts.v1","verdicts":[{"cache_key":"索引にあるキー","authority":"owner","verdict":"verified"}]}
  authority は owner / ai。verdict は verified / rejected。note は任意です。適合確定には owner の verified が必要です。
  --json は audition-manifest.json と同じ内容を標準出力に返します。"#;
pub(super) const RUNTIME_HELP: &str = r"実行環境:
  otohane install は機器設定・config/vocabulary.toml・config/editing-profile.v1.json の欠落を補い、整列環境を準備します。--verify は検証のみ。
  OTOHANE_HOME は絶対パス（既定 ~/.otohane、Windows は %LOCALAPPDATA%\otohane）。
  音素整列はローカル ONNX、読みは内蔵辞書を使用します。文字起こしはクラウド API・ローカルの OpenAI 互換サーバー・オフライン Agent ASR (pack asr + --asr-transcript) を選べます。
  クラウド API やローカル互換サーバーを使う場合は OTOHANE_HOME 内の perception.json で登録します。手順は docs/setup.md。
  OTOHANE_HOME 内の machine.json の work.se_catalog で SE 庫を指定します。
  OTOHANE_TEMP_ROOT (絶対パス、既定は OS の一時領域の otohane/、Linux で TMPDIR がなければ ~/.cache/otohane) は一時作業とキャッシュ用で、編集状態や公開物の保存先ではありません。
  開発用の検査は scripts/check --help。";

pub(super) const INPUT_HELP: &str = r"作品入力: <work> は otohane.yaml を置いたディレクトリです。統一設定は作品直下の otohane.profile.toml または project_profile: で指定。最小例:
  work_id: WORK
  output: edit
  tracks: [Tr1]
  script: 'script/Tr{n}.txt'
  audio: {edit: 'recording/Tr{nn}.wav'}
  パスは作品ディレクトリ基準。{track} はトラック名、{n} と {nn} は名前末尾の番号 (後者は最低 2 桁)。
  tracks の各要素は名前、または track と script/audio の上書きを持つ設定です。
  audio.processed は解析には使わず描画に使用し、全トラックで指定するか全て省略します。
  SE は se_labels に語と素材 ID を明示します (例: 波: {asset: wave})。
  continuous_se_onset: require_voice_overlap で継続 SE の開始・切替・終了に台詞か演技の重なりを求めます。既定は allow_unmasked です。
  tracks の個別設定 se_gain_adjustments_db は se-placements.json の配置 ID ごとの加算 dB です。
  話者の音声設定 recording_session は通常発声 LUFS を共有する収録単位です。省略時は同一話者の default セッションです。通常発声がない場合は reference_lufs を指定します。
  voices の台本では bed_start と同じ話者の bed_stop で他の話者の台詞を挟むと、その区間に演技を重ねます。末尾は最大 0.35 秒でフェードします。overlay_gain_db (作品またはトラック単位、0 以下の dB) で role=overlay の裏トラック音量を下げられます。
  se_label_gain_adjustments_db は同じトラック内の同じ SE ラベルの全配置への加算 dB で、個別配置の指定がある配置には適用しません。
  references: [{id: ref01, audio: 'recording/other.wav', note: 別シーン, kind: other_scene}] は参考音です。存在だけを確かめ、解析・編集・build・設定の識別子には入れません。kind: alternate_take には対象トラックを track: Tr1 で指定します。
  一括で受け取った音声のうち編集するものだけを tracks に、別シーンや比較用の音は references に置きます。
  check <work> --json で入力を検証し、inputs.edit と inputs.references に各音声の尺・チャンネル数・レートを返します。analyze --intake は原音と台本から収録カバレッジを出し、解析を状態に登録しません。";

pub(super) const OUTPUT_HELP: &str = r"build: 作品設定の <output>/<project_id>/<build_id>/ にトラック単位で公開します。
  --intake-analysis DIR は analyze --intake --out DIR の出力を指し、収録側の行カバレッジを最終音声の検査に束縛します (助言のみ、編集判断は変えません)。
  --draft は未聴取でも専用 drafts/ に試聴 WAV を出力します。公開昇格はできず、ビルドキャッシュを無効にして未適用検査を draft.not_enforced に明記します。複数話者では voice-draft.json と timeline.json も保存します。出力は artifacts、音源の識別子は draft_mix_sha256 に返します。公開版・status は通常の build で更新します。
  主な成果物は mix.wav (48 kHz stereo PCM24)、timeline.json、program-list.json、se-placements.json、analysis.json、edit.json。
  完成音の内容照合は既定で対象外。OTOHANE_FINAL_ASR=on で登録先へ完成音を送信し、結果を必須化します。
  出力の照合は render-manifest.json、検査結果は build-report.json、output-check.json、cutcheck-result.json。
  同じ build の内容を照合して再利用し、改変された成果物は上書きしません。QC の再利用には clean build の証跡も必要です。
  build-report.json の acceptance_inspection は QC と別の助言です。editor_fix は採用テイク・順序・切り口・間・gain を確認、producer_review は本人判断、production_dependency は SE・設定・測定など制作側の確認です。rerecord は原音側の不足に根拠がある候補で、再収録の決定ではありません。repair_candidate は補修して processed で再検査、resend_original は無加工 WAV の再確認（現行の観測からは自動で出さない）、unknown は根拠不足。build が止まった場合は --json に確認済みの収録側の結果を返し、完成 voice は unmeasured。
check: 作品入力または edit.v3 台帳を照合します。--build-report 指定時は公開物を照合し、--edit を添えると同じ編集に対する review の受領を反映します。
  audio.marker が未設定で同じ収録ディレクトリに対象トラックのマーカー音声がある場合は、unused_marker_track の警告を返します。
  本人の試聴判定がない SE ラベルを se_audition_pending として報告します。判定を参照する場合は --audition-cache FILE を指定します。
  --require-se-audition は未判定があると incomplete (2) を返します。
  stop と必須検査の未測定は受領では解除できません。
  build と事前の編集照合には --edit と --map が必要です。voices は単独・複数とも otohane.edit.v4（話者別 edit と allocations）、従来の audio は edit.v3 です。
  SE の allow_nonverbal_overlap（旧 spans_performed_sound）は非語彙発声を跨ぐ配置を許可します。
  台帳では drop が時間削除、drop の in_place: true が同じ長さの消音、use の attenuation_db: 12 が尺を保つ 12 dB の減衰です。
  check --build-report と status は保存済みの参照を使います。絶対パスの参照は作品内に同じ末尾のパスがあれば優先します。--analysis / --edit / --map で参照先を指定できます。
  Review 所見は台帳の accepted_findings に finding_id、fingerprint、reason を記録して受領できます。
  ASR が誤結合等で落とした台詞を実聴で確認した場合は、heard_lines に line_id、segment_id、heard、note を記録して帰属を確定できます。
  複数トラック作品の build では全トラックを指定します。<project_id>/edit.json、<project_id>/map.json を持つフォルダか、{track}、{n}、{project_id} を含むパターンを指定します。
  話者別の map.json の <project_id> は <work_id>_<track>:voice:<speaker> です。Windows のフォルダ名では : を %3A と書きます。
  SE の se_key は台本の SE 行 ID または se:<台本中の全 SE 行の通し番号 (1 始まり)>:<ラベル> です。開始・停止はそれぞれの SE 行を参照します。
status: 現在の入力と公開物を照合します。--track 省略時は作品全体を対象にし、直近の build 試行は last_attempt に分けて報告します。
  複数トラックの status / check では、公開済み build の同じ SE ラベル・素材のレベル差を se_cross_track_findings に報告します。
  analyze / build / check / status の --jobs N はトラック実行の上限です (既定 2、利用可能 CPU 数で上限。並列 build は 12 分のトラック 1 本あたり約 2 GiB を使います)。ASR などの重い推論は別枠で直列化し、待機時間は推論 timeout に含めません。

excerpt: 台本の行番号 (1 始まり) で区間を選び、<clip id>.wav (PCM24) と excerpt-report.json を出力します。
  --from final に限り --asr-transcript FILE で pack asr --audio の回答を使い、外部送信なしで整列できます。
  build: 検証済み complete の mix.wav。source: 現在の原音とそれに対応する解析。final: 指定 WAV を新たに解析 (事前の analyze は不要)。
  複数話者は --from build --build-report voice-draft.json --lines b0001-b0003 または正規化台本の行番号で指定します。
  --lines FROM-TO は 1 区間。--selection は YAML/JSON (schema: otohane.excerpt-selection.v1、script_sha256 (入力台本の SHA-256)、clips: [{id, from, to, note (任意)}])。
  --selection では from に start、to に end も指定できます。位置なしの端を別の行に置き換えません。

終了状態: 0 complete (処理完了)、2 incomplete (未完了・要確認。成果物があっても完了ではない)、
  3 waiting_for_user (本人に明示的に判断を依頼)、4 not_run (入力・依存・証跡などの拒否)。
  複数トラックの終了コードは最大値です。--json はトラックごとの状態と理由を返します。";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Command {
    Analyze,
    Build,
    Check,
    Status,
    Excerpt,
    Probe,
    AuditionSe,
    Transcript,
}

impl Command {
    pub(super) fn stage(self) -> &'static str {
        match self {
            Self::Analyze => "analyze",
            Self::Build => "build",
            Self::Check => "check",
            Self::Status => "status",
            Self::Excerpt => "excerpt",
            Self::Probe => "probe",
            Self::AuditionSe => "audition-se",
            Self::Transcript => "transcript",
        }
    }
}

pub(super) struct Arguments {
    pub(super) command: Command,
    pub(super) work: PathBuf,
    pub(super) profile: Option<PathBuf>,
    pub(super) analysis: Option<PathBuf>,
    pub(super) out: Option<PathBuf>,
    pub(super) asr_transcript: Option<PathBuf>,
    pub(super) edit: Option<PathBuf>,
    pub(super) drop_heard: Option<PathBuf>,
    pub(super) map: Option<PathBuf>,
    pub(super) build_report: Option<PathBuf>,
    pub(super) check_build_reports: Vec<PathBuf>,
    pub(super) from: Option<PathBuf>,
    pub(super) audio: Option<PathBuf>,
    pub(super) selection: Option<PathBuf>,
    pub(super) lines: Option<PathBuf>,
    pub(super) tracks: Vec<String>,
    pub(super) jobs: Option<NonZeroUsize>,
    pub(super) range: Option<[i64; 2]>,
    pub(super) speaker: Option<String>,
    pub(super) boundary_edge: Option<String>,
    pub(super) mint: Option<Option<[i64; 2]>>,
    pub(super) cache: Option<PathBuf>,
    pub(super) record_verdict: Option<PathBuf>,
    pub(super) steps: Vec<f64>,
    pub(super) audition_cache: Option<PathBuf>,
    pub(super) require_se_audition: bool,
    json: bool,
    pub(super) draft: bool,
    pub(super) final_asr: bool,
    pub(super) intake: bool,
    pub(super) intake_analysis: Option<PathBuf>,
}

pub(super) struct MapArguments {
    pub speaker: Option<String>,
    pub work: PathBuf,
    pub track: String,
    pub analysis: PathBuf,
    pub out: PathBuf,
}

fn push_id(ids: &mut Vec<String>, args: &mut ArgCursor<'_>, label: &str) -> io::Result<()> {
    let id = args.value().ok_or_else(|| invalid(HELP))?;
    if ids.iter().any(|seen| seen == id) {
        return Err(invalid(format!("{label}が重複しています {id}")));
    }
    ids.push(id.to_owned());
    Ok(())
}

impl MapArguments {
    pub(super) fn parse(args: &[String]) -> io::Result<Self> {
        let (_, rest) = extract_json_flag(args)?;
        let mut args = ArgCursor::new(&rest);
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
            *slot = Some(args.value().ok_or_else(|| invalid(HELP))?);
        }
        let (Some(track), Some(analysis), Some(out)) = (track, analysis, out) else {
            return Err(invalid(HELP));
        };
        Ok(Self {
            work: work.into(),
            speaker: speaker.map(str::to_owned),
            track: track.into(),
            analysis: analysis.into(),
            out: out.into(),
        })
    }
}

impl Arguments {
    pub(super) fn parse(raw: &[String]) -> io::Result<Self> {
        let (json, rest) = extract_json_flag(raw)?;
        let mut args = ArgCursor::new(&rest);
        use Command::*;
        let name = args.next().ok_or_else(|| invalid(HELP))?;
        let command = [
            Analyze, Build, Check, Status, Excerpt, Transcript, Probe, AuditionSe,
        ]
        .into_iter()
        .find(|command| command.stage() == name)
        .ok_or_else(|| invalid(HELP))?;
        let work = args.value().ok_or_else(|| invalid(HELP))?;
        let mut options = Self {
            command,
            work: work.into(),
            profile: None,
            analysis: None,
            out: None,
            asr_transcript: None,
            edit: None,
            map: None,
            drop_heard: None,
            build_report: None,
            check_build_reports: Vec::new(),
            from: None,
            audio: None,
            selection: None,
            lines: None,
            tracks: Vec::new(),
            jobs: None,
            range: None,
            speaker: None,
            boundary_edge: None,
            mint: None,
            cache: None,
            record_verdict: None,
            steps: Vec::new(),
            audition_cache: None,
            require_se_audition: false,
            json,
            draft: false,
            final_asr: false,
            intake: false,
            intake_analysis: None,
        };
        while let Some(flag) = args.next() {
            let slot = match (flag, command) {
                ("--json", _) if !options.json => {
                    options.json = true;
                    continue;
                }
                ("--draft", Build) if !options.draft => {
                    options.draft = true;
                    continue;
                }
                ("--final-asr", Build) if !options.final_asr => {
                    options.final_asr = true;
                    continue;
                }
                ("--intake", Analyze) if !options.intake => {
                    options.intake = true;
                    continue;
                }
                ("--steps", AuditionSe) if options.steps.is_empty() => {
                    options.steps = step_offsets(args.next())?;
                    continue;
                }
                ("--require-se-audition", Check) if !options.require_se_audition => {
                    options.require_se_audition = true;
                    continue;
                }
                ("--jobs", Analyze | Build | Check | Status) => {
                    if options.jobs.is_some() {
                        return Err(invalid("引数が重複しています --jobs"));
                    }
                    options.jobs = Some(parse_jobs(args.next())?);
                    continue;
                }
                ("--profile", _) if options.profile.is_none() => {
                    options.profile = Some(args.value().ok_or_else(|| invalid(HELP))?.into());
                    continue;
                }
                ("--track", _) if command != AuditionSe => {
                    push_id(&mut options.tracks, &mut args, "トラック")?;
                    continue;
                }
                ("--speaker", Probe) if options.speaker.is_none() => {
                    options.speaker = Some(args.value().ok_or_else(|| invalid(HELP))?.to_owned());
                    continue;
                }
                ("--boundary-edge", Probe) if options.boundary_edge.is_none() => {
                    let edge = args.value().ok_or_else(|| invalid(HELP))?;
                    if !matches!(edge, "start" | "end") {
                        return Err(invalid("invalid boundary edge"));
                    }
                    options.boundary_edge = Some(edge.to_owned());
                    continue;
                }
                ("--range", Probe) if options.range.is_none() => {
                    options.range = Some(frame_range(flag, args.next())?);
                    continue;
                }
                ("--mint", Probe) if options.mint.is_none() => {
                    options.mint = Some(if args.peek().is_some_and(|s| !s.starts_with("--")) {
                        Some(frame_range(flag, args.next())?)
                    } else {
                        None
                    });
                    continue;
                }
                ("--build-report", Check) => {
                    let path = PathBuf::from(args.value().ok_or_else(|| invalid(HELP))?);
                    if options.check_build_reports.contains(&path) {
                        return Err(invalid(format!("引数が重複しています {flag}")));
                    }
                    options.check_build_reports.push(path);
                    continue;
                }
                ("--analysis", Build | Check | Status | Excerpt | Probe) => &mut options.analysis,
                ("--out", Analyze | Excerpt | Probe | AuditionSe | Transcript) => &mut options.out,
                ("--asr-transcript", Analyze | Transcript | Excerpt) => &mut options.asr_transcript,
                ("--cache", AuditionSe) => &mut options.cache,
                ("--audition-cache", Check) => &mut options.audition_cache,
                ("--record-verdict", AuditionSe) => &mut options.record_verdict,
                ("--edit", Build | Check | Status) => &mut options.edit,
                ("--drop-heard", Build | Check | Status) => &mut options.drop_heard,
                ("--map", Build | Check | Status) => &mut options.map,
                ("--intake-analysis", Build) => &mut options.intake_analysis,
                ("--build-report", Excerpt | Probe) => &mut options.build_report,
                ("--from", Excerpt | Probe) => &mut options.from,
                ("--audio", Excerpt | Transcript) => &mut options.audio,
                ("--selection", Excerpt) => &mut options.selection,
                ("--lines", Excerpt) => &mut options.lines,
                _ => return Err(invalid(format!("未対応の引数 {flag}\n{HELP}"))),
            };
            if slot.is_some() {
                return Err(invalid(format!("引数が重複しています {flag}")));
            }
            *slot = Some(args.value().ok_or_else(|| invalid(HELP))?.into());
        }
        if options.map.is_some()
            && options.edit.is_none()
            && command != Command::Status
            && options.check_build_reports.is_empty()
        {
            return Err(invalid("--map には --edit が必要です"));
        }
        if options.drop_heard.is_some() && options.edit.is_none() {
            return Err(invalid("--drop-heard には対象の --edit が必要です"));
        }
        let valid = match command {
            Command::Analyze => options.out.is_some(),
            Command::Build => options.edit.is_some() && options.map.is_some(),
            Command::Check if !options.check_build_reports.is_empty() => {
                options.audition_cache.is_none() && !options.require_se_audition
            }
            Command::Check if options.edit.is_some() => options.map.is_some(),
            Command::Check => options.analysis.is_none(),
            Command::Excerpt => {
                let from = options.from.as_deref().and_then(Path::to_str);
                if options.asr_transcript.is_some() && from != Some("final") {
                    return Err(invalid("excerpt --asr-transcript requires --from final"));
                }
                options.out.is_some()
                    && options.tracks.len() == 1
                    && options.selection.is_some() != options.lines.is_some()
                    && match from {
                        Some("build") => options.analysis.is_none() && options.audio.is_none(),
                        Some("source") => options.build_report.is_none() && options.audio.is_none(),
                        Some("final") => {
                            options.audio.is_some()
                                && options.analysis.is_none()
                                && options.build_report.is_none()
                        }
                        _ => false,
                    }
            }
            Command::Probe => {
                options.tracks.len() == 1
                    && options.range.is_some()
                    && match options.from.as_deref().and_then(Path::to_str) {
                        Some("source") => options.analysis.is_some(),
                        Some("build") => {
                            options.build_report.is_some()
                                && options.speaker.is_none()
                                && options.boundary_edge.is_none()
                                && options.analysis.is_none()
                                && options.mint.is_none()
                        }
                        _ => false,
                    }
            }
            Command::AuditionSe => {
                options.out.is_some()
                    && (options.record_verdict.is_none() || options.cache.is_some())
            }
            Command::Transcript => {
                options.out.is_some() && options.audio.is_some() && options.tracks.len() == 1
            }
            Command::Status => true,
        };
        if valid {
            Ok(options)
        } else {
            Err(invalid(HELP))
        }
    }
}

fn parse_jobs(value: Option<&str>) -> io::Result<NonZeroUsize> {
    value
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|value| value.parse::<NonZeroUsize>().ok())
        .ok_or_else(|| invalid("--jobs には正の整数が必要です"))
}

fn step_offsets(value: Option<&str>) -> io::Result<Vec<f64>> {
    parse_step_offsets(value)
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
    use super::{step_offsets, Arguments, Command};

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
        for from in ["build", "source"] {
            let err=parse(&format!("excerpt work --track Tr1 --from {from} --lines 1-2 --out clips --asr-transcript response.json")).err().unwrap();
            assert!(err.to_string().contains("requires --from final"));
        }
    }
    #[test]
    fn profile_flag_accepts_one_override() {
        let input = parse("analyze work --out out --profile custom.json").unwrap();
        assert_eq!(
            input.profile.as_deref(),
            Some(std::path::Path::new("custom.json"))
        );
        assert!(parse("check work --profile a --profile b").is_err());
        assert!(parse("check work --profile").is_err());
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
        assert_eq!(Command::Analyze.stage(), "analyze");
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
            assert_eq!(parsed.check_build_reports.len(), count);
            assert!(parsed.build_report.is_none());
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
            step_offsets(Some("-6, -0, +6, 12.5")).unwrap(),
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
            assert!(step_offsets(invalid).is_err(), "{invalid:?}");
        }
    }
}
