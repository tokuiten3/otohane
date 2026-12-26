use std::{collections::BTreeMap, io};

use otohane_io::{
    se::{library::UNCLASSIFIED_CATEGORY, Asset},
    work::PreparedTrack,
};
use otohane_plan::{bundle::Channels, se::SePlacement, timeline::TimelineIr};
use otohane_render::projection::session::MAX_SESSION_AUDIO_TRACKS;

use super::invalid;

pub(super) struct Placement<'a> {
    pub effect: &'a SePlacement,
    pub asset: &'a Asset,
}

pub(super) struct Lane<'a> {
    pub category: &'a str,
    pub channels: u32,
    pub number: usize,
    pub placements: Vec<Placement<'a>>,
}

pub(super) fn assign<'a>(
    track: &'a PreparedTrack,
    ir: &'a TimelineIr,
    voice_lanes: usize,
) -> io::Result<Vec<Lane<'a>>> {
    let mut groups = BTreeMap::<_, Vec<Placement<'_>>>::new();
    for effect in ir.se() {
        let media = effect.asset().media();
        let id = media.id().as_str();
        let asset = track
            .se_asset(id)
            .ok_or_else(|| invalid(format!("SE asset is absent from the input bindings: {id}")))?;
        let channels = match media.channels() {
            Channels::Mono => 1,
            Channels::Stereo => 2,
        };
        if media.rate().hz() != asset.rate
            || media.frames() as u64 != asset.frames
            || channels != asset.channels
        {
            return Err(invalid(format!(
                "SE asset geometry differs from input bindings: {id}"
            )));
        }
        let category = asset
            .category_id
            .as_deref()
            .unwrap_or(UNCLASSIFIED_CATEGORY);
        groups
            .entry((
                category,
                if effect.pan().value() == 0.0 {
                    channels
                } else {
                    2
                },
            ))
            .or_default()
            .push(Placement { effect, asset });
    }
    let mut output = Vec::new();
    for ((category, channels), mut placements) in groups {
        placements.sort_by_key(|item| {
            (
                item.effect.program().start().value(),
                item.effect.id().as_str(),
            )
        });
        let mut lanes: Vec<Lane<'_>> = Vec::new();
        for item in placements {
            let start = item.effect.program().start().value();
            if let Some(lane) = lanes.iter_mut().find(|lane| {
                lane.placements
                    .last()
                    .expect("assigned lane has a placement")
                    .effect
                    .program()
                    .end()
                    .value()
                    <= start
            }) {
                lane.placements.push(item);
            } else {
                if voice_lanes + output.len() + lanes.len() >= MAX_SESSION_AUDIO_TRACKS {
                    return Err(invalid(format!(
                        "SE layout exceeds {MAX_SESSION_AUDIO_TRACKS} session audio tracks at {category}, frame {start}",
                    )));
                }
                lanes.push(Lane {
                    category,
                    channels,
                    number: lanes.len() + 1,
                    placements: vec![item],
                });
            }
        }
        output.extend(lanes);
    }
    Ok(output)
}
