use super::*;

fn drop_response_schema() -> Value {
    let hash = json!({"type": "string", "pattern": "^[0-9a-f]{64}$"});
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["pack_sha256", "verdicts"],
        "properties": {
            "pack_sha256": hash,
            "verdicts": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["item_id", "segment_id", "source_range", "clip_wav_sha256", "class"],
                    "properties": {
                        "item_id": {"type": "string", "minLength": 1},
                        "segment_id": {"type": "string", "minLength": 1},
                        "source_range": {"type": "array", "minItems": 2, "maxItems": 2, "items": {"type": "integer", "minimum": 0}},
                        "clip_wav_sha256": hash,
                        "class": {"enum": ["silence", "noise", "staff", "breath", "performance", "unknown"]},
                        "heard_text": {"type": ["string", "null"]},
                        "confidence": {"enum": ["high", "medium", "low", null]},
                        "note": {"type": ["string", "null"]}
                    }
                }
            }
        }
    })
}

fn load_drop_ledger(
    work: &Work,
    track: &Track,
    speaker: Option<&str>,
    edit: &Path,
) -> io::Result<(EditLedgerV3, Track)> {
    let bytes = read(edit)?;
    if track.voices.is_empty() {
        if speaker.is_some() {
            return Err(invalid("--speaker requires a multi-speaker track"));
        }
        let ledger = decode_edit_v3(std::str::from_utf8(&bytes).map_err(invalid)?)?;
        return Ok((ledger, track.clone()));
    }
    let slots = Script::load_with_cast(&track.script, work.cast())?.voice_slots()?;

    let ledgers = otohane_io::edit_v4::decode(&bytes, &slots)?;
    let chosen = match (speaker, track.voices.len()) {
        (Some(name), _) => name.to_owned(),
        (None, 1) => track
            .voices
            .keys()
            .next()
            .cloned()
            .ok_or_else(|| invalid("missing voice speaker"))?,
        _ => return Err(invalid("multi-speaker pack drop requires --speaker")),
    };
    let voice = ledgers
        .get(&chosen)
        .ok_or_else(|| invalid(format!("unknown speaker {chosen} in edit")))?;
    let lane = track
        .lanes()
        .into_iter()
        .find(|lane| lane.speaker.as_deref() == Some(chosen.as_str()))
        .ok_or_else(|| invalid(format!("unknown speaker {chosen} in work")))?;
    Ok((voice.edit().clone(), lane))
}

struct PendingDrop {
    segment: DropSegment,
    context_range: Frames,
    clip_wav_sha256: String,
}

struct DropSegment {
    id: String,
    index: usize,
    span: Frames,
    protected: bool,
    reason: DropReasonV3,
    lines: Vec<String>,
    performance_lines: Vec<String>,
}

fn select_drops(ledger: &EditLedgerV3, filter: Vec<String>) -> io::Result<Vec<DropSegment>> {
    let mut drops = Vec::new();
    for (index, (segment, range)) in ledger.resolved_segments().enumerate() {
        if let SegmentKindV3::Drop {
            reason,
            content,
            lines,
            performance_lines,
            ..
        } = &segment.kind
        {
            let id = segment.id.as_str().to_owned();
            let protected =
                !performance_lines.is_empty() || matches!(content, Some(DropContent::Performance));
            drops.push(DropSegment {
                id,
                index,
                span: [range.start().value(), range.end().value()],
                protected,
                reason: *reason,
                lines: lines.iter().map(|l| l.as_str().to_owned()).collect(),
                performance_lines: performance_lines
                    .iter()
                    .map(|l| l.as_str().to_owned())
                    .collect(),
            });
        }
    }

    ordered_drops(drops, filter)
}

fn ordered_drops(drops: Vec<DropSegment>, filter: Vec<String>) -> io::Result<Vec<DropSegment>> {
    if filter.is_empty() {
        return Ok(drops);
    }
    let mut by_id: BTreeMap<_, _> = drops
        .into_iter()
        .map(|drop| (drop.id.clone(), drop))
        .collect();
    filter
        .into_iter()
        .map(|id| {
            by_id
                .remove(&id)
                .ok_or_else(|| invalid(format!("現行台帳に drop 区間 {id} がありません")))
        })
        .collect()
}

fn prepare_drops(
    reader: &mut AudioReader,
    selected: Vec<DropSegment>,
    reusable: &BTreeMap<FactKey, FactClass>,
    source_sha_hex: &str,
    pad_frames: i64,
) -> io::Result<(Vec<PendingDrop>, Vec<CachedDropItem>)> {
    let total_frames = reader.info().frames as i64;
    let mut pending = Vec::new();
    let mut cached_items = Vec::new();
    for meta in selected {
        let clip_wav_sha256 = hash_audio_range(reader, meta.span)?;
        let context_range = [
            (meta.span[0] - pad_frames).max(0),
            (meta.span[1] + pad_frames).min(total_frames),
        ];
        let key = FactKey {
            source_sha256: source_sha_hex.to_owned(),
            source_range: meta.span,
            context_range,
            clip_wav_sha256: clip_wav_sha256.clone(),
        };
        if let Some(&class) = reusable.get(&key) {
            cached_items.push(CachedDropItem {
                segment_id: meta.id,
                source_range: meta.span,
                clip_wav_sha256,
                class,
            });
            continue;
        }

        pending.push(PendingDrop {
            segment: meta,
            context_range,
            clip_wav_sha256,
        });
    }
    Ok((pending, cached_items))
}

fn group_reels(
    pending: Vec<PendingDrop>,
    gap_frames: i64,
    max_reel_frames: i64,
) -> Vec<Vec<PendingDrop>> {
    let mut groups: Vec<Vec<PendingDrop>> = Vec::new();
    let mut current: Vec<PendingDrop> = Vec::new();
    let mut current_frames: i64 = 0;
    for item in pending {
        let len = item.context_range[1] - item.context_range[0];
        let added = if current.is_empty() {
            len
        } else {
            gap_frames + len
        };
        if !current.is_empty() && current_frames + added > max_reel_frames {
            groups.push(std::mem::take(&mut current));
            current_frames = len;
        } else {
            current_frames += added;
        }
        current.push(item);
    }
    if !current.is_empty() {
        groups.push(current);
    }

    groups
}

fn write_reel(
    stage: &Path,
    reader: &mut AudioReader,
    reel_idx: usize,
    group: Vec<PendingDrop>,
    speaker: Option<&str>,
    source_sha_hex: &str,
    mp4: bool,
) -> io::Result<(DropReel, Vec<DropPackItem>)> {
    let AudioInfo {
        sample_rate,
        channels,
        ..
    } = reader.info();
    let rate_f = f64::from(sample_rate);
    let gap_frames = (REEL_GAP_SEC * rate_f).round() as i64;
    let mut items = Vec::with_capacity(group.len());
    let reel_id = format!("reel-{:03}", reel_idx + 1);
    let wav_rel = format!("reels/{reel_id}.wav");
    let wav_abs = stage.join(&wav_rel);
    let ranges: Vec<Frames> = group.iter().map(|item| item.context_range).collect();
    write_audio_ranges(
        BufWriter::new(fs::File::create_new(&wav_abs)?),
        reader,
        &ranges,
        gap_frames,
    )?;
    let wav_sha256 = hash_path(&wav_abs)?.to_hex();
    let movie = mp4.then(|| encode_movie(stage, &wav_rel)).transpose()?;

    let mut cursor_frame = 0i64;
    let mut item_ids = Vec::with_capacity(group.len());
    for (i, item) in group.into_iter().enumerate() {
        if i > 0 {
            cursor_frame += gap_frames;
        }
        let ctx_len = item.context_range[1] - item.context_range[0];
        let reel_ctx_start = cursor_frame;
        let reel_ctx_end = cursor_frame + ctx_len;
        let target_offset = item.segment.span[0] - item.context_range[0];
        let target_len = item.segment.span[1] - item.segment.span[0];
        let reel_tgt_start = reel_ctx_start + target_offset;
        let reel_tgt_end = reel_tgt_start + target_len;
        cursor_frame = reel_ctx_end;
        let item_id = format!("drop-{:04}:{}", item.segment.index + 1, item.segment.id);
        item_ids.push(item_id.clone());
        items.push(DropPackItem {
            item_id,
            segment_id: item.segment.id,
            speaker: speaker.map(str::to_owned),
            source_sha256: source_sha_hex.to_owned(),
            source_range: item.segment.span,
            context_range: item.context_range,
            clip_wav_sha256: item.clip_wav_sha256,
            reel_id: reel_id.clone(),
            reel_wav: wav_rel.clone(),
            reel_context_range: [reel_ctx_start, reel_ctx_end],
            reel_target_range: [reel_tgt_start, reel_tgt_end],
            reel_context_seconds: [reel_ctx_start as f64 / rate_f, reel_ctx_end as f64 / rate_f],
            reel_target_seconds: [reel_tgt_start as f64 / rate_f, reel_tgt_end as f64 / rate_f],
            protected: item.segment.protected,
            reason: item.segment.reason,
            lines: item.segment.lines,
            performance_lines: item.segment.performance_lines,
        });
    }
    let reel = DropReel {
        reel_id,
        wav: wav_rel,
        wav_sha256,
        mp4_duration_seconds: movie.as_ref().map(|m| m.seconds),
        mp4_sha256: movie.as_ref().map(|m| m.sha256.clone()),
        mp4: movie.map(|m| m.path),
        sample_rate,
        channels,
        frames: cursor_frame,
        duration_seconds: cursor_frame as f64 / rate_f,
        item_ids,
    };
    Ok((reel, items))
}

struct DropArgs {
    work_dir: PathBuf,
    track_name: String,
    speaker: Option<String>,
    edit_path: PathBuf,
    out_dir: Option<PathBuf>,
    cache_path: Option<PathBuf>,
    context_sec: f64,
    max_reel_sec: f64,
    segments_filter: Vec<String>,
    mp4: bool,
}

impl DropArgs {
    fn parse(args: &[String]) -> io::Result<Self> {
        let mut cursor = ArgCursor::new(args);
        let work_dir = PathBuf::from(cursor.value().ok_or_else(|| invalid(HELP))?);
        let mut track_name: Option<String> = None;
        let mut speaker: Option<String> = None;
        let mut edit_path: Option<PathBuf> = None;
        let mut out_dir: Option<PathBuf> = None;
        let mut cache_path: Option<PathBuf> = None;
        let mut context_sec: Option<f64> = None;
        let mut max_reel_sec: Option<f64> = None;
        let mut segments_filter: Vec<String> = Vec::new();
        let mut mp4 = false;

        while let Some(flag) = cursor.next() {
            let bare = !cursor.has_inline_value();
            match flag {
                "--mp4" if bare => set_switch(&mut mp4, flag)?,
                "--track" => set_once(&mut track_name, flag, HELP, &mut cursor, |raw| {
                    Ok(raw.to_owned())
                })?,
                "--speaker" => set_once(&mut speaker, flag, HELP, &mut cursor, |raw| {
                    Ok(raw.to_owned())
                })?,
                "--edit" => set_once(&mut edit_path, flag, HELP, &mut cursor, |raw| {
                    Ok(PathBuf::from(raw))
                })?,
                "--out" => set_once(&mut out_dir, flag, HELP, &mut cursor, |raw| {
                    Ok(PathBuf::from(raw))
                })?,
                "--cache" => set_once(&mut cache_path, flag, HELP, &mut cursor, |raw| {
                    Ok(PathBuf::from(raw))
                })?,
                "--context-sec" => set_once(&mut context_sec, flag, HELP, &mut cursor, |raw| {
                    parse_nonnegative_f64(flag, raw)
                })?,
                "--max-reel-sec" => set_once(&mut max_reel_sec, flag, HELP, &mut cursor, |raw| {
                    parse_positive_f64(flag, raw)
                })?,
                "--segment" => {
                    let id = cursor.value().ok_or_else(|| invalid(HELP))?;
                    if segments_filter.iter().any(|s| s == id) {
                        return Err(invalid(format!("duplicate --segment {id}")));
                    }
                    segments_filter.push(id.to_owned());
                }
                other => return Err(invalid(format!("unsupported argument {other}\n{HELP}"))),
            }
        }

        let context_sec = context_sec.unwrap_or(DEFAULT_DROP_CONTEXT_SEC);
        let max_reel_sec = max_reel_sec.unwrap_or(DEFAULT_MAX_REEL_SEC);

        let track_name = track_name.ok_or_else(|| invalid(HELP))?;
        let edit_path = edit_path.ok_or_else(|| invalid(HELP))?;

        Ok(Self {
            work_dir,
            track_name,
            speaker,
            edit_path,
            out_dir,
            cache_path,
            context_sec,
            max_reel_sec,
            segments_filter,
            mp4,
        })
    }
}

pub(super) fn run(args: &[String]) -> io::Result<Value> {
    let DropArgs {
        work_dir,
        track_name,
        speaker,
        edit_path,
        out_dir,
        cache_path,
        context_sec,
        max_reel_sec,
        segments_filter,
        mp4,
    } = DropArgs::parse(args)?;
    let base = fs::canonicalize(work_dir)?;
    let work = Work::load(&base)?;
    let track = work
        .tracks
        .iter()
        .find(|t| t.name == track_name)
        .ok_or_else(|| invalid(format!("unknown track {track_name}")))?;
    let (ledger, lane) = load_drop_ledger(&work, track, speaker.as_deref(), &edit_path)?;
    let out_dir = WorkPaths::from_work(&work).drop_pack_dir(
        &track.name,
        lane.speaker.as_deref(),
        out_dir.as_deref(),
    );
    let binding = ledger.binding();
    if binding.work_id().as_str() != work.work_id
        || binding.track_id().as_str() != lane.name
        || binding.source_id().as_str()
            != otohane_io::snapshot::source_media_id(&lane.project_id, "edit")
    {
        return Err(invalid("指定した作品・トラックと台帳が一致しません"));
    }

    let explicit = !segments_filter.is_empty();
    let reusable = match &cache_path {
        Some(path) if path.try_exists()? && !explicit => {
            facts::reusable_facts(path, &lane.audio.edit, binding.sha256())?
        }
        _ => BTreeMap::new(),
    };

    let out = pack_destination(&out_dir, &[])?;
    if out.try_exists()? {
        return Err(invalid("pack output directory must be new"));
    }

    let source_sha = binding.sha256();
    let source_sha_hex = source_sha.to_hex();
    let sample_rate = binding.clock().rate().hz();
    let total_frames = binding.frame_count();
    let pad_frames = (context_sec * f64::from(sample_rate)).round() as i64;
    let gap_frames = (REEL_GAP_SEC * f64::from(sample_rate)).round() as i64;
    let max_reel_frames = (max_reel_sec * f64::from(sample_rate)).round() as i64;

    let selected = select_drops(&ledger, segments_filter)?;
    publish_pack(&out, |stage| {
        with_verified_audio(&lane.audio.edit, source_sha, |reader| {
            let info = reader.info();
            if info.frames != total_frames as u64 || info.sample_rate != sample_rate {
                return Err(invalid("台帳の音声時計が原音と一致しません"));
            }
            let channels = info.channels;

            let (pending, cached_items) =
                prepare_drops(reader, selected, &reusable, &source_sha_hex, pad_frames)?;
            let groups = group_reels(pending, gap_frames, max_reel_frames);
            let mut reels = Vec::new();
            let mut items = Vec::new();
            if !groups.is_empty() {
                fs::create_dir_all(stage.join("reels"))?;
            }
            for (reel_idx, group) in groups.into_iter().enumerate() {
                let (reel, reel_items) = write_reel(
                    stage,
                    reader,
                    reel_idx,
                    group,
                    lane.speaker.as_deref(),
                    &source_sha_hex,
                    mp4,
                )?;
                reels.push(reel);
                items.extend(reel_items);
            }

            write_json(&stage.join("response.schema.json"), &drop_response_schema())?;
            write_json(&stage.join("timetable.json"), &items)?;
            fs::write(
                stage.join("instructions.txt"),
                "各リールを最初から最後まで両チャンネルで聴取し、timetable.json の各対象区間（reel_target_seconds）の内容を silence / noise / staff / breath / performance / unknown のいずれかで分類してください。前後の文脈（reel_context_seconds）は判断の補助として聴いてください。確信が持てない場合は無理に断定せず unknown を返してください。pack.sha256 の値を pack_sha256 に入れ、担当した区間だけを response.schema.json に従う JSON 一つとして最終回答にしてください。判定はこの最終回答とログの聴取範囲から照合します。\n",
            )?;

            let files = inventory(stage)?;
            let pack = DropPack {
                schema: DROP_PACK_SCHEMA.into(),
                work_id: work.work_id.clone(),
                track_id: lane.name.clone(),
                speaker: lane.speaker.clone(),
                source_sha256: source_sha_hex.clone(),
                sample_rate,
                channels,
                source_frames: total_frames,
                context_seconds: context_sec,
                max_reel_seconds: max_reel_sec,
                gap_seconds: REEL_GAP_SEC,
                reels,
                items,
                cached_items,
                files,
            };
            let pack_sha = seal_pack(stage, &pack)?;
            Ok(json!({
                "schema":DROP_PACK_SCHEMA,
                "pack":out,
                "pack_sha256":pack_sha,
                "reels":pack.reels.len(),
                "pending_count":pack.items.len(),
                "cached_count":pack.cached_items.len()
            }))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn segment(id: &str) -> DropSegment {
        DropSegment {
            id: id.into(),
            index: 0,
            span: [0, 1],
            protected: false,
            reason: DropReasonV3::Noise,
            lines: vec![],
            performance_lines: vec![],
        }
    }

    #[test]
    fn reels_keep_oversized_items_whole_and_include_the_gap_in_the_limit() {
        let pending = [11, 5, 5, 4]
            .into_iter()
            .map(|length| PendingDrop {
                segment: segment("drop"),
                context_range: [0, length],
                clip_wav_sha256: String::new(),
            })
            .collect();
        let groups = group_reels(pending, 1, 10);
        assert_eq!(groups.iter().map(Vec::len).collect::<Vec<_>>(), [1, 1, 2]);
    }

    #[test]
    fn explicit_segments_follow_request_order() {
        let args = "w --track t --edit e --segment b --segment a"
            .split_whitespace()
            .map(String::from)
            .collect::<Vec<_>>();
        let args = DropArgs::parse(&args).unwrap();
        let selected =
            ordered_drops(vec![segment("a"), segment("b")], args.segments_filter).unwrap();
        assert_eq!(
            selected
                .iter()
                .map(|drop| drop.id.as_str())
                .collect::<Vec<_>>(),
            ["b", "a"]
        );
    }

    #[test]
    fn load_drop_ledger_supports_multi_speaker_u2m_txt_script() {
        let root = crate::commands::map::tests::u2m_multi_speaker_fixture()
            .expect("u2m")
            .root;
        let dir = root.path();
        let edit_path = dir.join("edit.v4.json");
        crate::commands::propose::run(&[
            dir.display().to_string(),
            "--track".into(),
            "Tr1".into(),
            "--out".into(),
            edit_path.display().to_string(),
        ])
        .expect("propose u2m edit.v4");
        let work = Work::load(dir).expect("load u2m work");
        let track = work.tracks.first().expect("Tr1");
        let (_, lane) =
            load_drop_ledger(&work, track, Some("a"), &edit_path).expect("load_drop_ledger u2m");
        assert_eq!(lane.speaker.as_deref(), Some("a"));
    }
}
