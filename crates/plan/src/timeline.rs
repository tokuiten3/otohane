mod cal10;
pub use cal10::{
    cal10_edge_frames, cal10_edge_frames_with_config, cal10_overlap_frames,
    cal10_overlap_frames_with_config, Cal10FadeConfig,
};

use crate::{
    bundle::{MediaAsset, MediaId, SourceMaterial},
    interval::{DisjointSpans, ProgramRange, SourceRange},
    se::{GainDb, SePlacement},
    time::{Clock, Program, ProgramFrame, Source, SourceFrame},
    Error, Result,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Debug, Clone, PartialEq)]
pub struct ClipRequest {
    id: String,
    material: Arc<SourceMaterial>,
    source: SourceRange,
    gain: GainDb,
}
impl ClipRequest {
    pub fn new(
        id: impl Into<String>,
        material: Arc<SourceMaterial>,
        source: SourceRange,
        gain: GainDb,
    ) -> Result<Self> {
        let id = id.into();
        if id.trim().is_empty() {
            return Err(Error::Invalid("empty clip id"));
        }
        material.retained(source)?;
        Ok(Self {
            id,
            material,
            source,
            gain,
        })
    }
    pub fn source(&self) -> SourceRange {
        self.source
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapPurpose {
    InactiveSpeaker,
    SeSpacing,
    DeclaredPause,
    Tail,
    InPlaceDrop,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SilentGap {
    length: i64,
    purpose: GapPurpose,
    reference_id: String,
}
impl SilentGap {
    pub fn new(length: i64, purpose: GapPurpose, reference_id: impl Into<String>) -> Result<Self> {
        let reference_id = reference_id.into();
        if length <= 0 || reference_id.trim().is_empty() {
            return Err(Error::Invalid("empty silence or justification"));
        }
        Ok(Self {
            length,
            purpose,
            reference_id,
        })
    }
    pub fn length(&self) -> i64 {
        self.length
    }
    pub fn purpose(&self) -> GapPurpose {
        self.purpose
    }
    pub fn reference_id(&self) -> &str {
        &self.reference_id
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum ItemRequest {
    Voice(ClipRequest),
    Silence(SilentGap),
}

#[derive(Debug, Clone, PartialEq)]
pub struct VoiceClip {
    request: ClipRequest,
    program: ProgramRange,
}
impl VoiceClip {
    pub fn id(&self) -> &str {
        &self.request.id
    }
    pub fn material(&self) -> &SourceMaterial {
        &self.request.material
    }
    pub fn source(&self) -> SourceRange {
        self.request.source
    }
    pub fn program(&self) -> ProgramRange {
        self.program
    }
    pub fn gain(&self) -> GainDb {
        self.request.gain
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum TimelineItem {
    Voice(VoiceClip),
    Silence {
        gap: SilentGap,
        program: ProgramRange,
    },
}
impl TimelineItem {
    pub fn program(&self) -> ProgramRange {
        match self {
            Self::Voice(c) => c.program,
            Self::Silence { program, .. } => *program,
        }
    }
    pub fn voice(&self) -> Option<&VoiceClip> {
        if let Self::Voice(c) = self {
            Some(c)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FadeLaw {
    Linear,
    EqualPower,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FadeDirection {
    In,
    Out,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Fade {
    #[serde(rename = "program")]
    pub range: ProgramRange,
    #[serde(skip)]
    pub direction: FadeDirection,
    pub law: FadeLaw,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionRequest {
    Crossfade {
        before: i64,
        after: i64,
        law: FadeLaw,
    },
    Ramps {
        left_out: i64,
        right_in: i64,
        law: FadeLaw,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FadeBranch {
    QuietHandles,
    OutsideDialogue,
    QuietRamps,
    SoundingHandle,
    RetainedRamps,
    NoFade,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RequestedFade {
    Crossfade { frames: i64 },
    Ramps { left_out: i64, right_in: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FadeFallback {
    UnconfirmedHandle,
    Unmeasured,
    ProtectedAudio,
    ShortBody,
    AdjacentFade,
}
impl FadeFallback {
    pub fn reason(self) -> &'static str {
        match self {
            Self::UnconfirmedHandle => "the source handle is outside confirmed clean audio",
            Self::Unmeasured => "acoustic evidence does not cover the retained fade windows",
            Self::ProtectedAudio => "the requested fade would alter protected audio",
            Self::ShortBody => "the retained clip cannot hold the requested fade",
            Self::AdjacentFade => "the requested fade would overlap the adjacent fade",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "FadeChoiceFields")]
pub struct FadeChoice {
    #[serde(flatten)]
    fields: FadeChoiceFields,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FadeChoiceFields {
    pub branch: FadeBranch,
    pub requested: RequestedFade,
    pub fallback: Option<FadeFallback>,
    pub review_required: bool,
}
impl TryFrom<FadeChoiceFields> for FadeChoice {
    type Error = Error;

    fn try_from(fields: FadeChoiceFields) -> Result<Self> {
        Self::new(
            fields.branch,
            fields.requested,
            fields.fallback,
            fields.review_required,
        )
    }
}

impl std::ops::Deref for FadeChoice {
    type Target = FadeChoiceFields;

    fn deref(&self) -> &Self::Target {
        &self.fields
    }
}

impl FadeChoice {
    pub fn new(
        branch: FadeBranch,
        requested: RequestedFade,
        fallback: Option<FadeFallback>,
        review_required: bool,
    ) -> Result<Self> {
        let valid = match requested {
            RequestedFade::Crossfade { frames } => frames >= 2,
            RequestedFade::Ramps { left_out, right_in } => {
                left_out >= 0
                    && right_in >= 0
                    && left_out != 1
                    && right_in != 1
                    && left_out.checked_add(right_in).ok_or(Error::Overflow)? >= 2
            }
        };
        if !valid {
            return Err(Error::Invalid("invalid requested fade length"));
        }
        if matches!(
            branch,
            FadeBranch::QuietHandles | FadeBranch::OutsideDialogue | FadeBranch::SoundingHandle
        ) && !matches!(requested, RequestedFade::Crossfade { .. })
        {
            return Err(Error::Invalid(
                "a crossfade choice requires requested crossfade geometry",
            ));
        }
        let one_sided = matches!(
            requested,
            RequestedFade::Ramps { left_out: 0, .. } | RequestedFade::Ramps { right_in: 0, .. }
        );
        if fallback.is_none()
            && (review_required
                || branch == FadeBranch::NoFade
                || (branch == FadeBranch::RetainedRamps && !one_sided))
        {
            return Err(Error::Invalid("automatic fade fallback requires a reason"));
        }
        Ok(Self {
            fields: FadeChoiceFields {
                branch,
                requested,
                fallback,
                review_required,
            },
        })
    }

    fn matches(self, transition: Option<TransitionRequest>) -> bool {
        match self.branch {
            FadeBranch::QuietHandles | FadeBranch::OutsideDialogue | FadeBranch::SoundingHandle => {
                matches!(
                    transition,
                    Some(TransitionRequest::Crossfade {
                        law: FadeLaw::EqualPower,
                        ..
                    })
                )
            }
            FadeBranch::QuietRamps | FadeBranch::RetainedRamps => matches!(
                transition,
                Some(TransitionRequest::Ramps {
                    law: FadeLaw::Linear,
                    ..
                })
            ),
            FadeBranch::NoFade => transition.is_none(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeamCrossfadeOverride {
    pub(crate) left_end: SourceFrame,
    pub(crate) right_start: SourceFrame,
    pub(crate) before: i64,
    pub(crate) after: i64,
}

impl SeamCrossfadeOverride {
    pub(crate) fn handles(self) -> Result<[Option<SourceRange>; 2]> {
        Ok([
            (self.after > 0)
                .then(|| SourceRange::new(self.left_end, self.left_end.checked_add(self.after)?))
                .transpose()?,
            (self.before > 0)
                .then(|| {
                    SourceRange::new(
                        self.right_start.checked_add(-self.before)?,
                        self.right_start,
                    )
                })
                .transpose()?,
        ])
    }

    fn source_reads(self) -> Result<[SourceRange; 2]> {
        Ok([
            SourceRange::new(
                self.left_end.checked_add(-self.before)?,
                self.left_end.checked_add(self.after)?,
            )?,
            SourceRange::new(
                self.right_start.checked_add(-self.before)?,
                self.right_start.checked_add(self.after)?,
            )?,
        ])
    }

    fn request(self, index: usize) -> SeamRequest {
        SeamRequest {
            explicit_crossfade: true,
            ..SeamRequest::new(
                index,
                TransitionRequest::Crossfade {
                    before: self.before,
                    after: self.after,
                    law: FadeLaw::EqualPower,
                },
            )
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeamRequest {
    boundary_index: usize,
    transition: Option<TransitionRequest>,
    choice: Option<FadeChoice>,
    explicit_crossfade: bool,
}
impl SeamRequest {
    pub fn new(boundary_index: usize, transition: TransitionRequest) -> Self {
        Self {
            boundary_index,
            transition: Some(transition),
            choice: None,
            explicit_crossfade: false,
        }
    }
    pub fn cal10(
        boundary_index: usize,
        transition: Option<TransitionRequest>,
        choice: FadeChoice,
    ) -> Self {
        Self {
            boundary_index,
            transition,
            choice: Some(choice),
            explicit_crossfade: false,
        }
    }
    pub fn boundary_index(&self) -> usize {
        self.boundary_index
    }
    pub fn with_index(&self, index: usize) -> Self {
        Self {
            boundary_index: index,
            ..*self
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct SilenceInsertion {
    pub at: ProgramFrame,
    pub gap: SilentGap,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crossfade {
    pub program: ProgramRange,
    pub left_read: SourceRange,
    pub right_read: SourceRange,
    pub left_handle: Option<SourceRange>,
    pub right_handle: Option<SourceRange>,
    pub law: FadeLaw,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeamTransition {
    None,
    Crossfade(Crossfade),
    Ramps {
        left: Option<Fade>,
        right: Option<Fade>,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeamKind {
    VoiceToVoice,
    VoiceToSilence,
    SilenceToVoice,
    SilenceToSilence,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seam {
    fields: SeamFields,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeamFields {
    pub boundary_index: usize,
    pub at: ProgramFrame,
    pub kind: SeamKind,
    pub transition: SeamTransition,
    pub choice: Option<FadeChoice>,
    pub explicit_crossfade: bool,
}
impl std::ops::Deref for Seam {
    type Target = SeamFields;

    fn deref(&self) -> &Self::Target {
        &self.fields
    }
}

impl Seam {
    fn between(boundary_index: usize, left: &TimelineItem, right: &TimelineItem) -> Self {
        let kind = match (left.voice(), right.voice()) {
            (Some(_), Some(_)) => SeamKind::VoiceToVoice,
            (Some(_), None) => SeamKind::VoiceToSilence,
            (None, Some(_)) => SeamKind::SilenceToVoice,
            (None, None) => SeamKind::SilenceToSilence,
        };
        Self {
            fields: SeamFields {
                boundary_index,
                at: left.program().end(),
                kind,
                transition: SeamTransition::None,
                choice: None,
                explicit_crossfade: false,
            },
        }
    }
    fn transition_request(self) -> Option<TransitionRequest> {
        match self.transition {
            SeamTransition::None => None,
            SeamTransition::Crossfade(fade) => Some(TransitionRequest::Crossfade {
                before: self.at.value() - fade.program.start().value(),
                after: fade.program.end().value() - self.at.value(),
                law: fade.law,
            }),
            SeamTransition::Ramps { left, right } => {
                let law = left.or(right)?.law;
                Some(TransitionRequest::Ramps {
                    left_out: left.map_or(0, |f| f.range.len()),
                    right_in: right.map_or(0, |f| f.range.len()),
                    law,
                })
            }
        }
    }
    pub(crate) fn request_at(self, index: usize) -> Option<SeamRequest> {
        let transition = self.transition_request();
        (transition.is_some() || self.choice.is_some()).then_some(SeamRequest {
            boundary_index: index,
            transition,
            choice: self.choice,
            explicit_crossfade: self.explicit_crossfade,
        })
    }
    pub fn affected(self) -> Option<ProgramRange> {
        match self.transition {
            SeamTransition::None => None,
            SeamTransition::Crossfade(x) => Some(x.program),
            SeamTransition::Ramps { left, right } => {
                let start = left.map_or(self.at, |f| f.range.start());
                let end = right.map_or(self.at, |f| f.range.end());
                ProgramRange::new(start, end).ok()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TimelineIr {
    clock: Clock<Program>,
    items: Vec<TimelineItem>,
    source_positions: BTreeMap<Clock<Source>, Vec<(SourceRange, ProgramFrame)>>,
    seams: Vec<Seam>,
    se: Vec<SePlacement>,
    length: i64,
}
impl TimelineIr {
    pub fn new(
        clock: Clock<Program>,
        requests: Vec<ItemRequest>,
        seam_requests: Vec<SeamRequest>,
        se: Vec<SePlacement>,
    ) -> Result<Self> {
        if requests.is_empty() {
            return Err(Error::Invalid("empty program"));
        }
        let mut items = Vec::with_capacity(requests.len());
        let mut cursor = clock.at(0)?;
        let mut ids = BTreeSet::new();
        let mut sources: BTreeMap<Clock<Source>, Arc<SourceMaterial>> = BTreeMap::new();
        let mut source_media: BTreeMap<MediaId, (Clock<Source>, MediaAsset)> = BTreeMap::new();
        let mut source_positions: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for request in requests {
            let length = match &request {
                ItemRequest::Voice(c) => c.source.len(),
                ItemRequest::Silence(g) => g.length,
            };
            let program = ProgramRange::new(cursor, cursor.checked_add(length)?)?;
            let item = match request {
                ItemRequest::Voice(c) => {
                    if c.source.clock().rate() != clock.rate() {
                        return Err(Error::ClockMismatch);
                    }
                    if !ids.insert(c.id.clone()) {
                        return Err(Error::DuplicateId);
                    }
                    let bundle = c.material.bundle();
                    for media in std::iter::once(bundle.edit())
                        .chain(bundle.delivery())
                        .chain(bundle.processed().map(|p| p.media()))
                    {
                        let (bound_clock, bound_media) = source_media
                            .entry(media.id().clone())
                            .or_insert_with(|| (bundle.clock(), media.clone()));
                        if *bound_clock != bundle.clock() || bound_media != media {
                            return Err(Error::Invalid(
                                "media id has conflicting source clock or metadata",
                            ));
                        }
                    }
                    let material = sources
                        .entry(c.source.clock())
                        .or_insert_with(|| c.material.clone());
                    if material != &c.material {
                        return Err(Error::Invalid("conflicting source catalog or delete set"));
                    }
                    source_positions
                        .entry(c.source.clock())
                        .or_default()
                        .push((c.source, program.start()));
                    TimelineItem::Voice(VoiceClip {
                        request: c,
                        program,
                    })
                }
                ItemRequest::Silence(gap) => TimelineItem::Silence { gap, program },
            };
            cursor = program.end();
            items.push(item);
        }
        for positions in source_positions.values_mut() {
            positions.sort_by_key(|(range, _)| range.start().value());
            if positions
                .windows(2)
                .any(|pair| pair[0].0.end().value() > pair[1].0.start().value())
            {
                return Err(Error::Overlap);
            }
        }
        let mut seams: Vec<_> = items
            .windows(2)
            .enumerate()
            .map(|(i, pair)| Seam::between(i, &pair[0], &pair[1]))
            .collect();
        let mut used_boundaries = BTreeSet::new();
        for request in seam_requests {
            let i = request.boundary_index;
            if i.checked_add(1).ok_or(Error::Overflow)? >= items.len() {
                return Err(Error::OutOfBounds);
            }
            if !used_boundaries.insert(i) {
                return Err(Error::DuplicateId);
            }
            let seam = make_seam(request, &items[i], &items[i + 1])?;
            if seam.explicit_crossfade {
                if let SeamTransition::Crossfade(fade) = seam.transition {
                    for handle in [fade.left_handle, fade.right_handle].into_iter().flatten() {
                        let bodies = &source_positions[&handle.clock()];
                        let index = bodies.partition_point(|(range, _)| {
                            range.end().value() <= handle.start().value()
                        });
                        if bodies
                            .get(index)
                            .is_some_and(|(range, _)| range.start().value() < handle.end().value())
                        {
                            return Err(Error::Invalid(
                                "seam_crossfades handle intersects a retained voice body",
                            ));
                        }
                    }
                }
            }
            seams[i] = seam;
        }
        DisjointSpans::new(clock, seams.iter().filter_map(|s| s.affected()).collect())?;
        let mut se_ids = BTreeSet::new();
        let mut assets = BTreeMap::new();
        let mut asset_media = BTreeMap::new();
        for placement in &se {
            if placement.program().clock() != clock {
                return Err(Error::ClockMismatch);
            }
            if placement.program().end().value() > cursor.value() {
                return Err(Error::OutOfBounds);
            }
            if !se_ids.insert(placement.id().clone()) {
                return Err(Error::DuplicateId);
            }
            let asset = placement.asset();
            if let Some((_, voice_media)) = source_media.get(asset.media().id()) {
                if voice_media != asset.media() {
                    return Err(Error::Invalid(
                        "media id has conflicting metadata across voice and SE",
                    ));
                }
            }
            match asset_media.insert(asset.media().id(), (asset.clock(), asset.media())) {
                Some((bound_clock, bound_media))
                    if bound_clock != asset.clock() || bound_media != asset.media() =>
                {
                    return Err(Error::Invalid(
                        "media id has conflicting asset clock or metadata",
                    ))
                }
                _ => {}
            }
            match assets.insert(placement.asset().clock(), placement.asset()) {
                Some(previous) if previous != placement.asset() => {
                    return Err(Error::Invalid("conflicting SE catalog"))
                }
                _ => {}
            }
        }
        Ok(Self {
            clock,
            items,
            source_positions,
            seams,
            se,
            length: cursor.value(),
        })
    }
    pub fn clock(&self) -> Clock<Program> {
        self.clock
    }
    pub fn items(&self) -> &[TimelineItem] {
        &self.items
    }
    pub fn seams(&self) -> &[Seam] {
        &self.seams
    }
    pub fn se(&self) -> &[SePlacement] {
        &self.se
    }
    pub fn length(&self) -> i64 {
        self.length
    }
    fn item_requests(&self) -> Vec<ItemRequest> {
        self.items
            .iter()
            .map(|item| match item {
                TimelineItem::Voice(clip) => ItemRequest::Voice(clip.request.clone()),
                TimelineItem::Silence { gap, .. } => ItemRequest::Silence(gap.clone()),
            })
            .collect()
    }
    fn seam_requests(&self) -> Vec<SeamRequest> {
        self.seams
            .iter()
            .filter_map(|seam| seam.request_at(seam.boundary_index))
            .collect()
    }
    pub fn cal10_handle_windows(&self, clock: Clock<Source>) -> Result<DisjointSpans<Source>> {
        cal10::handle_windows(self, clock)
    }
    pub fn cal10_handle_windows_with_config(
        &self,
        clock: Clock<Source>,
        config: &Cal10FadeConfig,
    ) -> Result<DisjointSpans<Source>> {
        cal10::handle_windows_with_config(self, clock, config)
    }
    pub fn with_cal10_fades_and_overrides(
        &self,
        measured: &DisjointSpans<Source>,
        quiet: &DisjointSpans<Source>,
        protected: &DisjointSpans<Source>,
        overrides: &[SeamCrossfadeOverride],
    ) -> Result<Self> {
        self.with_cal10_script_joins(measured, quiet, protected, overrides, &Default::default())
    }
    pub fn with_cal10_script_joins(
        &self,
        measured: &DisjointSpans<Source>,
        quiet: &DisjointSpans<Source>,
        protected: &DisjointSpans<Source>,
        overrides: &[SeamCrossfadeOverride],
        overlap: &std::collections::BTreeSet<String>,
    ) -> Result<Self> {
        let overrides = self.crossfade_boundaries(overrides)?;
        let seams =
            cal10::choose_cal10_fades(self, measured, quiet, protected, &overrides, overlap)?;
        Self::new(self.clock, self.item_requests(), seams, self.se.clone())
    }
    pub fn with_cal10_script_joins_and_config(
        &self,
        measured: &DisjointSpans<Source>,
        quiet: &DisjointSpans<Source>,
        protected: &DisjointSpans<Source>,
        overrides: &[SeamCrossfadeOverride],
        overlap: &std::collections::BTreeSet<String>,
        config: &Cal10FadeConfig,
    ) -> Result<Self> {
        let overrides = self.crossfade_boundaries(overrides)?;
        let seams = cal10::choose_cal10_fades_with_config(
            self, measured, quiet, protected, &overrides, overlap, config,
        )?;
        Self::new(self.clock, self.item_requests(), seams, self.se.clone())
    }
    pub fn with_seam_crossfades(&self, overrides: &[SeamCrossfadeOverride]) -> Result<Self> {
        if overrides.is_empty() {
            return Ok(self.clone());
        }
        let overrides = self.crossfade_boundaries(overrides)?;
        let mut requests = self.seam_requests();
        requests.retain(|request| !overrides.contains_key(&request.boundary_index));
        requests.extend(
            overrides
                .into_iter()
                .map(|(index, fade)| fade.request(index)),
        );
        Self::new(self.clock, self.item_requests(), requests, self.se.clone())
    }
    fn crossfade_boundaries(
        &self,
        overrides: &[SeamCrossfadeOverride],
    ) -> Result<BTreeMap<usize, SeamCrossfadeOverride>> {
        if overrides.is_empty() {
            return Ok(BTreeMap::new());
        }
        let edge = |frame: SourceFrame| (frame.clock(), frame.value());
        let mut pending: BTreeMap<_, _> = overrides
            .iter()
            .map(|fade| ((edge(fade.left_end), edge(fade.right_start)), *fade))
            .collect();
        if pending.len() != overrides.len() {
            return Err(Error::Invalid("duplicate seam_crossfades pair"));
        }
        let mut boundaries = BTreeMap::new();
        for (index, pair) in self.items.windows(2).enumerate() {
            let Some((left, right)) = pair[0].voice().zip(pair[1].voice()) else {
                continue;
            };
            if let Some(fade) =
                pending.remove(&(edge(left.source().end()), edge(right.source().start())))
            {
                if fade.before > left.source().len() || fade.after > right.source().len() {
                    return Err(Error::Invalid(
                        "planned voice clips are too short for seam_crossfades",
                    ));
                }
                boundaries.insert(index, fade);
            }
        }
        if !pending.is_empty() {
            return Err(Error::Invalid("seam_crossfades require an adjacent voice-to-voice seam at the original source edges after pause bounds and SE spacing"));
        }
        Ok(boundaries)
    }
    pub fn with_se_gains(
        mut self,
        gains: &std::collections::BTreeMap<crate::se::SePlacementId, GainDb>,
    ) -> Result<Self> {
        for placement in &mut self.se {
            placement.set_gain(
                *gains
                    .get(placement.id())
                    .ok_or(Error::Invalid("missing placement gain"))?,
            )?;
        }
        Ok(self)
    }
    pub fn with_added_se(&self, placements: Vec<SePlacement>) -> Result<Self> {
        let mut se = self.se.clone();
        se.extend(placements);
        Self::new(self.clock, self.item_requests(), self.seam_requests(), se)
    }
    pub(crate) fn is_item_boundary(&self, point: i64) -> bool {
        point == 0
            || self
                .items
                .binary_search_by_key(&point, |item| item.program().end().value())
                .is_ok()
    }

    pub(crate) fn silence_insertion_conflict(
        &self,
        at: ProgramFrame,
    ) -> Result<Option<&'static str>> {
        if at.clock() != self.clock {
            return Err(Error::ClockMismatch);
        }
        let point = at.value();
        if !self.is_item_boundary(point) {
            return Ok(Some("silence insertion requires an existing item boundary"));
        }
        for seam in &self.seams {
            if seam.at == at && seam.choice.is_some() {
                return Ok(Some(
                    "silence insertion conflicts with existing fade decision",
                ));
            }
            if seam.affected().is_some_and(|affected| {
                seam.at == at
                    || (affected.start().value() < point && point < affected.end().value())
            }) {
                return Ok(Some("silence insertion conflicts with existing fade"));
            }
        }
        if self
            .se
            .iter()
            .any(|p| p.program().start().value() < point && point < p.program().end().value())
        {
            return Ok(Some("silence insertion would stretch existing SE"));
        }
        Ok(None)
    }

    pub fn with_inserted_silence(&self, mut insertions: Vec<SilenceInsertion>) -> Result<Self> {
        let mut used = BTreeSet::new();
        for insertion in &insertions {
            if let Some(reason) = self.silence_insertion_conflict(insertion.at)? {
                return Err(Error::Invalid(reason));
            }
            if !used.insert(insertion.at.value()) {
                return Err(Error::DuplicateId);
            }
        }
        insertions.sort_by_key(|i| i.at.value());
        let mut requests = Vec::new();
        let mut old_item_indices = Vec::with_capacity(self.items.len());
        let mut remaining = insertions.iter().peekable();
        for (item, request) in self.items.iter().zip(self.item_requests()) {
            if let Some(insertion) = remaining.next_if(|i| i.at == item.program().start()) {
                requests.push(ItemRequest::Silence(insertion.gap.clone()));
            }
            old_item_indices.push(requests.len());
            requests.push(request);
        }
        requests.extend(remaining.map(|i| ItemRequest::Silence(i.gap.clone())));
        let seams = self
            .seams
            .iter()
            .filter_map(|seam| seam.request_at(old_item_indices[seam.boundary_index]))
            .collect();
        let mut running = 0_i64;
        let mut cumulative = Vec::with_capacity(insertions.len());
        for insertion in insertions {
            running = running
                .checked_add(insertion.gap.length)
                .ok_or(Error::Overflow)?;
            cumulative.push((insertion.at.value(), running));
        }
        let se = self
            .se
            .iter()
            .map(|placement| {
                let point = placement.program().start().value();
                let end = cumulative.partition_point(|&(at, _)| at <= point);
                let shift = cumulative[..end].last().map_or(0, |&(_, shift)| shift);
                placement.shifted_by(shift)
            })
            .collect::<Result<_>>()?;
        Self::new(self.clock, requests, seams, se)
    }
    pub fn map_source_point(&self, point: SourceFrame) -> Result<Option<ProgramFrame>> {
        let Some(positions) = self.source_positions.get(&point.clock()) else {
            return Ok(None);
        };
        let index = positions.partition_point(|(range, _)| range.end().value() <= point.value());
        let Some(&(range, start)) = positions.get(index) else {
            return Ok(None);
        };
        if point.value() < range.start().value() {
            return Ok(None);
        }
        start
            .checked_add(point.value() - range.start().value())
            .map(Some)
    }
    pub fn map_source_span(
        &self,
        source: SourceRange,
    ) -> impl Iterator<Item = Result<ProgramRange>> + '_ {
        let positions = self
            .source_positions
            .get(&source.clock())
            .map_or(&[][..], Vec::as_slice);
        let first =
            positions.partition_point(|(range, _)| range.end().value() <= source.start().value());
        positions[first..]
            .iter()
            .take_while(move |(range, _)| range.start().value() < source.end().value())
            .map(move |&(range, program)| {
                let start =
                    range.start().value().max(source.start().value()) - range.start().value();
                let end = range.end().value().min(source.end().value()) - range.start().value();
                ProgramRange::new(program.checked_add(start)?, program.checked_add(end)?)
            })
    }

    pub fn map_source_end(&self, point: SourceFrame) -> Result<Option<ProgramFrame>> {
        if point.value() == 0 {
            return Ok(None);
        }
        self.map_source_point(point.checked_add(-1)?)?
            .map(|previous| previous.checked_add(1))
            .transpose()
    }
}

fn make_seam(request: SeamRequest, left: &TimelineItem, right: &TimelineItem) -> Result<Seam> {
    let mut seam = Seam::between(request.boundary_index, left, right);
    seam.fields.explicit_crossfade = request.explicit_crossfade;
    if let Some(choice) = request.choice {
        let eligible = match (left.voice(), right.voice()) {
            (Some(left), Some(right)) => {
                left.material().bundle() != right.material().bundle()
                    || left.source().end() != right.source().start()
            }
            (Some(_), None) => {
                matches!(choice.requested, RequestedFade::Ramps { right_in: 0, .. })
            }
            (None, Some(_)) => {
                matches!(choice.requested, RequestedFade::Ramps { left_out: 0, .. })
            }
            (None, None) => false,
        };
        if !eligible || !choice.matches(request.transition) {
            return Err(Error::Invalid(
                "CAL-10 fade choice does not match the boundary or actual fade",
            ));
        }
        seam.fields.choice = Some(choice);
    }
    let Some(transition) = request.transition else {
        return Ok(seam);
    };
    let at = seam.at;
    if at != right.program().start() {
        return Err(Error::Invalid("nonadjacent seam"));
    }
    seam.fields.transition = match transition {
        TransitionRequest::Crossfade { before, after, law } => {
            if before < 0 || after < 0 || before.checked_add(after).ok_or(Error::Overflow)? < 2 {
                return Err(Error::Invalid("crossfade needs at least two samples"));
            }
            let l = left
                .voice()
                .ok_or(Error::Invalid("crossfade needs two voice clips"))?;
            let r = right
                .voice()
                .ok_or(Error::Invalid("crossfade needs two voice clips"))?;
            if law == FadeLaw::EqualPower
                && l.source().end() == r.source().start()
                && l.gain() == r.gain()
            {
                return Err(Error::Invalid(
                    "equal-power crossfade of contiguous same-gain source",
                ));
            }
            if before > l.source().len() || after > r.source().len() {
                return Err(Error::OutOfBounds);
            }
            let geometry = SeamCrossfadeOverride {
                left_end: l.source().end(),
                right_start: r.source().start(),
                before,
                after,
            };
            let [left_handle, right_handle] = geometry.handles()?;
            for (clip, handle) in [(l, left_handle), (r, right_handle)] {
                if let Some(span) = handle {
                    clip.material()
                        .handle_with_explicit_clean(span, request.explicit_crossfade)?;
                }
            }
            let [left_read, right_read] = geometry.source_reads()?;
            SeamTransition::Crossfade(Crossfade {
                program: ProgramRange::new(at.checked_add(-before)?, at.checked_add(after)?)?,
                left_read,
                right_read,
                left_handle,
                right_handle,
                law,
            })
        }
        TransitionRequest::Ramps {
            left_out,
            right_in,
            law,
        } => {
            if left_out < 0
                || right_in < 0
                || left_out.checked_add(right_in).ok_or(Error::Overflow)? == 0
            {
                return Err(Error::Invalid("empty ramps"));
            }
            if left_out == 1 || right_in == 1 {
                return Err(Error::Invalid("a fade needs at least two samples"));
            }
            if left_out > left.program().len() || right_in > right.program().len() {
                return Err(Error::OutOfBounds);
            }
            if (left_out > 0 && left.voice().is_none()) || (right_in > 0 && right.voice().is_none())
            {
                return Err(Error::Invalid("ramp requires retained voice"));
            }
            let left = if left_out == 0 {
                None
            } else {
                Some(Fade {
                    range: ProgramRange::new(at.checked_add(-left_out)?, at)?,
                    direction: FadeDirection::Out,
                    law,
                })
            };
            let right = if right_in == 0 {
                None
            } else {
                Some(Fade {
                    range: ProgramRange::new(at, at.checked_add(right_in)?)?,
                    direction: FadeDirection::In,
                    law,
                })
            };
            SeamTransition::Ramps { left, right }
        }
    };
    Ok(seam)
}
