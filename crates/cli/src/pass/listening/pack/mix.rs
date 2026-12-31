use super::*;

fn mix_response_schema() -> Value {
    let hash = json!({"type": "string", "pattern": "^[0-9a-f]{64}$"});
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["pack_sha256", "sections"],
        "properties": {
            "pack_sha256": hash,
            "sections": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["section_id", "status", "findings"],
                    "properties": {
                        "section_id": {"type": "string", "minLength": 1},
                        "status": {"enum": ["pass", "findings", "unknown"]},
                        "findings": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["time_seconds", "category", "severity", "detail"],
                                "properties": {
                                    "time_seconds": {"type": "number", "minimum": 0},
                                    "category": {"enum": ["cut", "gap", "click", "retake", "noise", "se", "level", "missing", "other"]},
                                    "severity": {"enum": ["high", "mid", "low"]},
                                    "detail": {"type": "string", "minLength": 1}
                                }
                            }
                        }
                    }
                }
            }
        }
    })
}

fn find_build_script(dir: &Path) -> Option<PathBuf> {
    let compiled = dir.join("script/active/script.yaml");
    if compiled.is_file() {
        return Some(compiled);
    }
    let plain = dir.join("script.txt");
    if plain.is_file() {
        return Some(plain);
    }
    None
}

fn split_with_overlap(
    start: i64,
    end: i64,
    section_frames: i64,
    overlap_frames: i64,
) -> Vec<Frames> {
    let step = (section_frames - overlap_frames).max(1);
    let mut out = Vec::new();
    let mut cursor = start;
    while cursor < end {
        let seg_end = cursor + section_frames.min(end - cursor);
        out.push([cursor, seg_end]);
        if seg_end == end {
            break;
        }
        cursor += step;
    }
    out
}

fn pcm_equal_range(
    left: &mut AudioReader,
    right: &mut AudioReader,
    left_start: i64,
    right_start: i64,
    frames: i64,
) -> io::Result<bool> {
    left.seek_frame(left_start as u64)?;
    right.seek_frame(right_start as u64)?;
    let channels = left.info().channels as usize;
    let mut buf_l = vec![0.0; 4096 * channels];
    let mut buf_r = vec![0.0; 4096 * channels];
    let mut remaining = frames;
    while remaining > 0 {
        let chunk = remaining.min(4096) as usize;
        let samples = chunk * channels;
        let rl = left.read_frames(&mut buf_l[..samples])?;
        let rr = right.read_frames(&mut buf_r[..samples])?;
        if rl != chunk || rr != chunk {
            return Ok(false);
        }
        if buf_l[..samples] != buf_r[..samples] {
            return Ok(false);
        }
        remaining -= chunk as i64;
    }
    Ok(true)
}

#[derive(Clone, Debug)]
struct TimelineSlice {
    key: (String, Frames),
    program: Frames,
}

fn timeline_slices(mix: &SealedMix) -> io::Result<Vec<TimelineSlice>> {
    Ok(published_voice_spans(mix)?
        .into_iter()
        .filter(|span| span.program[1] > span.program[0] && span.source[1] > span.source[0])
        .map(|span| {
            let speaker = span.speaker.unwrap_or_else(|| "voice".into());
            TimelineSlice {
                key: (speaker, span.source),
                program: span.program,
            }
        })
        .collect())
}

fn diff_ranges(
    prev: &SealedMix,
    cur: &SealedMix,
    prev_reader: &mut AudioReader,
    cur_reader: &mut AudioReader,
) -> io::Result<Vec<Frames>> {
    if prev.mix_sha == cur.mix_sha {
        return Ok(Vec::new());
    }
    let prev_info = prev_reader.info();
    let cur_info = cur_reader.info();
    let cur_total = cur_info.frames as i64;
    if prev_info.sample_rate != cur_info.sample_rate || prev_info.channels != cur_info.channels {
        return Ok(vec![[0, cur_total]]);
    }

    let prev_slices = timeline_slices(prev)?;
    let cur_slices = timeline_slices(cur)?;
    let mut unchanged: Vec<Frames> = Vec::new();
    let mut seams = Vec::new();

    if !prev_slices.is_empty() && !cur_slices.is_empty() {
        let mut kept: Vec<(Frames, Frames)> = Vec::new();
        let mut prev_by_key: BTreeMap<(String, Frames), Vec<Frames>> = BTreeMap::new();
        for s in prev_slices {
            prev_by_key.entry(s.key).or_default().push(s.program);
        }
        for s in cur_slices {
            let cur_len = s.program[1] - s.program[0];
            if let Some(candidates) = prev_by_key.get(&s.key) {
                for &prev_prog in candidates {
                    if prev_prog[1] - prev_prog[0] == cur_len
                        && pcm_equal_range(
                            prev_reader,
                            cur_reader,
                            prev_prog[0],
                            s.program[0],
                            cur_len,
                        )?
                    {
                        unchanged.push(s.program);
                        kept.push((s.program, prev_prog));
                        break;
                    }
                }
            }
        }
        let (moved, gaps) = compare_joins(kept, prev_info.frames as i64, cur_total);
        seams = moved;
        for (gap, prev_start) in gaps {
            if pcm_equal_range(prev_reader, cur_reader, prev_start, gap[0], gap[1] - gap[0])? {
                unchanged.push(gap);
            }
        }
    } else {
        let block = (i64::from(cur_info.sample_rate) / 50).max(1);
        let common = (prev_info.frames.min(cur_info.frames)) as i64;
        let mut pos = 0i64;
        while pos < common {
            let len = block.min(common - pos);
            if pcm_equal_range(prev_reader, cur_reader, pos, pos, len)? {
                unchanged.push([pos, pos + len]);
            }
            pos += len;
        }
    }

    let mut changed = subtract(vec![[0, cur_total]], unchanged);
    let margin = i64::from(cur_info.sample_rate) / 2;
    changed.extend(
        seams
            .into_iter()
            .map(|at| [(at - margin).max(0), (at + margin).min(cur_total)]),
    );
    Ok(otohane_dsp::ranges::merge(changed))
}

fn compare_joins(
    mut kept: Vec<(Frames, Frames)>,
    prev_total: i64,
    cur_total: i64,
) -> (Vec<i64>, Vec<(Frames, i64)>) {
    kept.sort_unstable();
    kept.push(([cur_total; 2], [prev_total; 2]));
    let mut seams = Vec::new();
    let mut gaps = Vec::new();
    let mut end = (0, 0);
    for (current, previous) in kept {
        if previous[0] - current[0] != end.1 - end.0 {
            seams.extend([end.0, current[0]]);
        } else if current[0] > end.0 {
            gaps.push(([end.0, current[0]], end.1));
        }
        if current[1] >= end.0 {
            end = (current[1], previous[1]);
        }
    }
    (seams, gaps)
}

fn script_excerpt_for_range(
    text: &str,
    voice_spans: &[VoiceSpan],
    range: Frames,
    total_frames: i64,
) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return None;
    }
    let hit_ids: BTreeSet<&str> = voice_spans
        .iter()
        .filter(|span| overlaps(span.program, range))
        .filter_map(|span| span.utterance_id.as_deref())
        .collect();
    let matched: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| hit_ids.iter().any(|id| line.contains(id)))
        .collect();
    if !matched.is_empty() {
        return Some(matched.join("\n"));
    }
    let start_ratio = range[0] as f64 / total_frames as f64;
    let end_ratio = range[1] as f64 / total_frames as f64;
    let n = lines.len();
    let first = ((start_ratio * n as f64).floor() as usize).saturating_sub(2);
    let last = (((end_ratio * n as f64).ceil() as usize) + 2).min(n);
    Some(lines[first..last].join("\n"))
}

fn write_section(
    stage: &Path,
    cur_reader: &mut AudioReader,
    index: usize,
    range: Frames,
    excerpt: Option<String>,
    mp4: bool,
) -> io::Result<MixSection> {
    let rate_f = f64::from(cur_reader.info().sample_rate);
    let [start, end] = range;
    let section_id = format!("section-{:03}", index + 1);
    let wav_rel = format!("sections/{section_id}.wav");
    let wav_abs = stage.join(&wav_rel);
    write_audio_ranges(
        BufWriter::new(fs::File::create_new(&wav_abs)?),
        cur_reader,
        &[range],
        0,
    )?;
    let wav_sha256 = hash_path(&wav_abs)?.to_hex();
    let movie = mp4.then(|| encode_movie(stage, &wav_rel)).transpose()?;
    let script_file = if let Some(ref body) = excerpt {
        let rel = format!("sections/{section_id}.script.txt");
        fs::write(stage.join(&rel), body)?;
        Some(rel)
    } else {
        None
    };
    Ok(MixSection {
        section_id,
        wav: wav_rel,
        wav_sha256,
        mp4_duration_seconds: movie.as_ref().map(|m| m.seconds),
        mp4_sha256: movie.as_ref().map(|m| m.sha256.clone()),
        mp4: movie.map(|m| m.path),
        program_range: range,
        program_seconds: [start as f64 / rate_f, end as f64 / rate_f],
        duration_seconds: (end - start) as f64 / rate_f,
        script_file,
        script_excerpt: excerpt,
    })
}

struct MixArgs {
    build_report_path: PathBuf,
    diff_from: Option<PathBuf>,
    out_dir: PathBuf,
    section_sec: f64,
    overlap_sec: f64,
    context_sec: f64,
    explicit_script: Option<PathBuf>,
    no_script: bool,
    mp4: bool,
}

impl MixArgs {
    fn parse(args: &[String]) -> io::Result<Self> {
        let mut cursor = ArgCursor::new(args);
        let mut build_report_path: Option<PathBuf> = None;
        let mut diff_from: Option<PathBuf> = None;
        let mut out_dir: Option<PathBuf> = None;
        let mut section_sec: Option<f64> = None;
        let mut overlap_sec: Option<f64> = None;
        let mut context_sec: Option<f64> = None;
        let mut explicit_script: Option<PathBuf> = None;
        let mut no_script = false;
        let mut mp4 = false;

        while let Some(flag) = cursor.next() {
            let bare = !cursor.has_inline_value();
            match flag {
                "--no-script" if bare => set_switch(&mut no_script, flag)?,
                "--mp4" if bare => set_switch(&mut mp4, flag)?,
                "--build-report" | "--mix-report" => set_once(
                    &mut build_report_path,
                    "--build-report",
                    HELP,
                    &mut cursor,
                    |raw| Ok(PathBuf::from(raw)),
                )?,
                "--diff-from" => set_once(&mut diff_from, flag, HELP, &mut cursor, |raw| {
                    Ok(PathBuf::from(raw))
                })?,
                "--out" => set_once(&mut out_dir, flag, HELP, &mut cursor, |raw| {
                    Ok(PathBuf::from(raw))
                })?,
                "--section-sec" => set_once(&mut section_sec, flag, HELP, &mut cursor, |raw| {
                    parse_positive_f64(flag, raw)
                })?,
                "--overlap-sec" => set_once(&mut overlap_sec, flag, HELP, &mut cursor, |raw| {
                    parse_nonnegative_f64(flag, raw)
                })?,
                "--context-sec" => set_once(&mut context_sec, flag, HELP, &mut cursor, |raw| {
                    parse_nonnegative_f64(flag, raw)
                })?,
                "--script" => set_once(&mut explicit_script, flag, HELP, &mut cursor, |raw| {
                    Ok(PathBuf::from(raw))
                })?,
                other => return Err(invalid(format!("unsupported argument {other}\n{HELP}"))),
            }
        }

        let section_sec = section_sec.unwrap_or(DEFAULT_SECTION_SEC);
        let overlap_sec = overlap_sec.unwrap_or(DEFAULT_OVERLAP_SEC);
        let context_sec = context_sec.unwrap_or(DEFAULT_DIFF_CONTEXT_SEC);

        if no_script && explicit_script.is_some() {
            return Err(invalid("--no-script conflicts with --script"));
        }
        if overlap_sec >= section_sec {
            return Err(invalid("--overlap-sec must be less than --section-sec"));
        }
        let build_report_path = build_report_path.ok_or_else(|| invalid(HELP))?;
        let out_dir = out_dir.ok_or_else(|| invalid(HELP))?;

        Ok(Self {
            build_report_path,
            diff_from,
            out_dir,
            section_sec,
            overlap_sec,
            context_sec,
            explicit_script,
            no_script,
            mp4,
        })
    }
}

pub(super) fn run(args: &[String]) -> io::Result<Value> {
    let MixArgs {
        build_report_path,
        diff_from,
        out_dir,
        section_sec,
        overlap_sec,
        context_sec,
        explicit_script,
        no_script,
        mp4,
    } = MixArgs::parse(args)?;
    let current = load_sealed_mix(&build_report_path)?;
    let previous = diff_from.as_deref().map(load_sealed_mix).transpose()?;
    let mut protected_roots: Vec<&Path> = vec![current.dir.as_path()];
    if let Some(report_dir) = current.path.parent() {
        protected_roots.push(report_dir);
    }
    if let Some(prev) = &previous {
        protected_roots.push(prev.dir.as_path());
        if let Some(report_dir) = prev.path.parent() {
            protected_roots.push(report_dir);
        }
    }
    let out = pack_destination(&out_dir, &protected_roots)?;
    if out.try_exists()? {
        return Err(invalid("pack output directory must be new"));
    }

    let script_path = if no_script {
        None
    } else {
        explicit_script.or_else(|| find_build_script(&current.dir))
    };
    let script = script_path
        .map(|path| {
            let bytes = read(&path)?;
            let sha256 = sha256_hex(&bytes);
            let text =
                String::from_utf8(bytes).map_err(|_| invalid("script file must be UTF-8"))?;
            Ok::<_, io::Error>((sha256, text, published_voice_spans(&current)?))
        })
        .transpose()?;

    publish_pack(&out, |stage| {
        with_verified_audio(&current.path, current.mix_sha, |cur_reader| {
            let info = cur_reader.info();
            let mut ranges = Vec::new();
            let mut unchanged = false;
            let total_frames = info.frames as i64;
            let section_frames = (section_sec * f64::from(info.sample_rate)).round() as i64;
            if section_frames == 0 {
                return Err(invalid("--section-sec must round to at least one frame"));
            }
            let overlap_frames = (overlap_sec * f64::from(info.sample_rate)).round() as i64;
            let context_frames = (context_sec * f64::from(info.sample_rate)).round() as i64;

            if let Some(prev) = &previous {
                let raw_diff = with_verified_audio(&prev.path, prev.mix_sha, |prev_reader| {
                    diff_ranges(prev, &current, prev_reader, cur_reader)
                })?;
                if raw_diff.is_empty() {
                    unchanged = true;
                } else {
                    let expanded: Vec<Frames> = raw_diff
                        .into_iter()
                        .map(|[a, b]| {
                            [
                                (a - context_frames).max(0),
                                (b + context_frames).min(total_frames),
                            ]
                        })
                        .collect();
                    for [a, b] in otohane_dsp::ranges::merge(expanded) {
                        ranges.extend(split_with_overlap(a, b, section_frames, overlap_frames));
                    }
                }
            } else {
                ranges = split_with_overlap(0, total_frames, section_frames, overlap_frames);
            }

            let mut sections = Vec::with_capacity(ranges.len());
            if !ranges.is_empty() {
                fs::create_dir_all(stage.join("sections"))?;
            }
            for (index, &range) in ranges.iter().enumerate() {
                let excerpt = script.as_ref().and_then(|(_, text, voice_spans)| {
                    script_excerpt_for_range(text, voice_spans, range, total_frames)
                });
                sections.push(write_section(
                    stage, cur_reader, index, range, excerpt, mp4,
                )?);
            }

            write_json(&stage.join("response.schema.json"), &mix_response_schema())?;
            fs::write(
                stage.join("instructions.txt"),
                "各セクション音声を最初から最後まで両チャンネルで聴取し、添付の台本抜粋と照合して、編集上の不自然さや瑕疵を response.schema.json に従う JSON で報告してください。pack.sha256 の値を pack_sha256 に入れ、担当したセクションだけの JSON 一つを最終回答にしてください。時刻は各セクション内の秒数で、終端は含みません。指摘がなければ pass、あれば findings です。聴けなかった区間は推測せず status: unknown と返してください。\n",
            )?;

            let files = inventory(stage)?;
            let pack = MixPack {
                schema: MIX_PACK_SCHEMA.into(),
                build_id: current.build_id.clone(),
                mix_sha256: current.mix_sha.to_hex(),
                timeline_sha256: current.receipt.timeline_sha256.clone(),
                sample_rate: info.sample_rate,
                channels: info.channels,
                program_frames: total_frames,
                section_seconds: section_sec,
                overlap_seconds: overlap_sec,
                diff_from_build_id: previous.as_ref().map(|p| p.build_id.clone()),
                diff_from_mix_sha256: previous.as_ref().map(|p| p.mix_sha.to_hex()),
                script_sha256: script.as_ref().map(|(sha256, _, _)| sha256.clone()),
                unchanged,
                sections,
                files,
            };
            let pack_sha = seal_pack(stage, &pack)?;
            Ok(json!({
                "schema":MIX_PACK_SCHEMA,
                "pack":out,
                "pack_sha256":pack_sha,
                "build_id":pack.build_id,
                "mix_sha256":pack.mix_sha256,
                "unchanged":pack.unchanged,
                "sections":pack.sections.len(),
            }))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pass::listening::test_support::sealed_build;
    #[test]
    fn split_with_overlap_covers_entire_duration_with_configured_overlap() {
        let rate = 48_000i64;
        let total = 25 * 60 * rate;
        let sections = split_with_overlap(0, total, 12 * 60 * rate, 30 * rate);
        assert_eq!(sections.len(), 3);
        assert_eq!(sections[0], [0, 12 * 60 * rate]);
        assert_eq!(
            sections[1],
            [11 * 60 * rate + 30 * rate, 23 * 60 * rate + 30 * rate]
        );
        assert_eq!(sections[2], [23 * 60 * rate, total]);
        assert_eq!(sections[0][1] - sections[1][0], 30 * rate);
        assert_eq!(sections[1][1] - sections[2][0], 30 * rate);
        for [a, b] in &sections {
            assert!(b - a <= 12 * 60 * rate);
        }
    }

    #[test]
    fn a_range_no_longer_than_a_section_stays_whole() {
        assert!(split_with_overlap(5, 5, 10, 2).is_empty());
        for section_frames in [10, 11, i64::MAX] {
            assert_eq!(split_with_overlap(5, 15, section_frames, 2), [[5, 15]]);
        }
        assert_eq!(split_with_overlap(5, 16, 10, 2), [[5, 15], [13, 16]]);
    }

    #[test]
    fn excerpts_without_utterance_ids_follow_the_position_in_the_mix() {
        let excerpt = |text: &str, range: Frames| script_excerpt_for_range(text, &[], range, 60);
        let text = "1\n2\n3\n4\n5\n6\n";
        for (range, expected) in [
            ([0, 20], "1\n2\n3\n4"),
            ([20, 41], "1\n2\n3\n4\n5\n6"),
            ([59, 60], "4\n5\n6"),
        ] {
            assert_eq!(excerpt(text, range).as_deref(), Some(expected));
        }
        assert_eq!(excerpt("only", [59, 60]).as_deref(), Some("only"));
        assert_eq!(excerpt("", [0, 60]), None);
    }

    #[test]
    fn removing_audio_between_unchanged_clips_marks_the_new_join() {
        let removed = vec![([0, 10], [0, 10]), ([10, 20], [20, 30])];
        assert_eq!(compare_joins(removed, 30, 20), (vec![10, 10], vec![]));
        let untouched = vec![([0, 10], [0, 10]), ([15, 20], [15, 20])];
        assert_eq!(
            compare_joins(untouched, 20, 20),
            (vec![], vec![([10, 15], 10)])
        );
        let tail_removed = vec![([0, 10], [0, 10])];
        assert_eq!(compare_joins(tail_removed, 30, 10).0, vec![10, 10]);
    }

    #[test]
    fn regression_mix_rejects_subframe_sections() {
        let root = tempfile::tempdir().unwrap();
        let id = "ab".repeat(32);
        let report = sealed_build(&root.path().join(&id), &id, &json!({"program_frames": 4}));
        let out = root.path().join("pack");
        let error = run(&[
            "--build-report".into(),
            report.display().to_string(),
            "--out".into(),
            out.display().to_string(),
            "--section-sec".into(),
            "0.000001".into(),
            "--overlap-sec".into(),
            "0".into(),
        ])
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "--section-sec must round to at least one frame"
        );
        assert!(!out.exists());
    }

    #[test]
    fn pack_mix_protects_mix_report_dir_and_diff_from_dir() {
        let root = tempfile::tempdir().expect("tempdir");
        let build_id_a = "aa".repeat(32);
        let build_id_b = "bb".repeat(32);
        let build_a = root.path().join(&build_id_a);
        let build_b = root.path().join(&build_id_b);
        let timeline = json!({
            "schema": "otohane.timeline.v2",
            "program_frames": 48_000,
            "items": [],
            "seams": [],
            "se": []
        });
        let report_a = sealed_build(&build_a, &build_id_a, &timeline);
        let report_b = sealed_build(&build_b, &build_id_b, &timeline);

        let mix_dir = root.path().join("finished-mix");
        fs::create_dir(&mix_dir).expect("create mix_dir");
        fs::write(
            mix_dir.join("mix.wav"),
            fs::read(build_a.join("mix.wav")).expect("read mix.wav"),
        )
        .expect("write mix.wav");
        let mix_sha = hash_path(&mix_dir.join("mix.wav"))
            .expect("hash mix")
            .to_hex();
        let mix_report_doc = json!({
            "schema": "otohane.mix.v1",
            "preview": false,
            "source_report": report_a,
            "build_id": build_id_a,
            "source_mix_sha256": mix_sha,
            "render": {"wavs": {"mix": {"wav": {"wav_sha256": mix_sha}}}}
        });
        let mix_report_bytes = serde_json::to_vec_pretty(&mix_report_doc).expect("serialize mix");
        let mix_report_path = mix_dir.join("mix-report.json");
        fs::write(&mix_report_path, &mix_report_bytes).expect("write mix-report.json");
        fs::write(
            mix_dir.join("mix-report.sha256"),
            sha256_hex(&mix_report_bytes),
        )
        .expect("write mix-report.sha256");

        assert!(super::super::run(&[
            "mix".into(),
            "--mix-report".into(),
            mix_report_path.display().to_string(),
            "--no-script".into(),
            "--out".into(),
            mix_dir.join("sub").join("pack").display().to_string(),
        ])
        .is_err());
        assert!(!mix_dir.join("sub").exists());

        assert!(super::super::run(&[
            "mix".into(),
            "--build-report".into(),
            report_a.display().to_string(),
            "--diff-from".into(),
            report_b.display().to_string(),
            "--no-script".into(),
            "--out".into(),
            build_b.join("sub").join("pack").display().to_string(),
        ])
        .is_err());
        assert!(!build_b.join("sub").exists());
    }

    #[test]
    fn multi_speaker_lanes_select_script_lines_and_locate_findings() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = |name: &str| root.path().join(name).display().to_string();
        let build_id = "aa".repeat(32);
        let clip = |id: &str, source: [i64; 2], program: [i64; 2]| {
            json!({
                "segment": format!("{id}/0"), "utterance_id": id, "block_id": id, "role": "lead",
                "source": source, "program": program,
            })
        };
        let report = sealed_build(
            &root.path().join(&build_id),
            &build_id,
            &json!({
                "schema": "otohane.timeline.v3",
                "program_frames": 48_000,
                "lanes": {
                    "a": {"clips": [clip("b0001", [100, 24_100], [0, 24_000])]},
                    "b": {"clips": [clip("b0003", [500, 20_500], [28_000, 48_000])]},
                },
            }),
        )
        .display()
        .to_string();
        fs::write(path("script.txt"), "b0001 first\nb0002 cut\nb0003 last\n").expect("script");
        let pack = path("mix-pack");
        super::super::run(&[
            "mix".into(),
            "--build-report".into(),
            report.clone(),
            "--script".into(),
            path("script.txt"),
            "--section-sec".into(),
            "0.5".into(),
            "--overlap-sec".into(),
            "0".into(),
            "--out".into(),
            pack.clone(),
        ])
        .expect("pack mix");
        let packed: Value =
            serde_json::from_slice(&read(&Path::new(&pack).join("pack.json")).expect("pack.json"))
                .expect("parse pack.json");
        let excerpts: Vec<_> = packed["sections"]
            .as_array()
            .expect("sections")
            .iter()
            .map(|section| &section["script_excerpt"])
            .collect();
        assert_eq!(excerpts, ["b0001 first", "b0003 last"]);

        fs::write(
            path("verdicts.json"),
            serde_json::to_vec(&json!({
                "pack_sha256": fs::read_to_string(Path::new(&pack).join("pack.sha256"))
                    .expect("pack.sha256")
                    .trim(),
                "sections": [
                    {"section_id": "section-001", "status": "pass", "findings": []},
                    {"section_id": "section-002", "status": "findings", "findings": [
                        {"time_seconds": 0.25, "category": "noise", "severity": "mid", "detail": "x"},
                    ]},
                ],
            }))
            .expect("serialize verdicts"),
        )
        .expect("verdicts");
        crate::pass::listening::attest::run(&[
            "--pack".into(),
            pack.clone(),
            "--verdicts".into(),
            path("verdicts.json"),
            "--owner-confirm".into(),
            "--out".into(),
            path("attestation.json"),
        ])
        .expect("attest mix");
        let reconciled = crate::pass::listening::reconcile::run(&[
            "--build-report".into(),
            report,
            "--pack".into(),
            pack,
            "--findings".into(),
            path("attestation.json"),
        ])
        .expect("reconcile");
        assert_eq!(
            reconciled["findings"][0]["timeline_hits"],
            json!([
                {
                    "speaker": "a", "segment_id": "b0001/0", "utterance_id": "b0001",
                    "program_range": [0, 24_000], "source_range": [100, 24_100],
                    "source_frame": 24_099,
                },
                {
                    "speaker": "b", "segment_id": "b0003/0", "utterance_id": "b0003",
                    "program_range": [28_000, 48_000], "source_range": [500, 20_500],
                    "source_frame": 8_500,
                },
            ])
        );
    }
}
