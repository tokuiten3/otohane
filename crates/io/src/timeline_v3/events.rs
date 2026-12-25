use super::{add, LaneInput, Timeline};
use crate::{invalid, script::Script};
use std::{collections::BTreeMap, io};

impl Timeline {
    pub(super) fn resolve_events(
        &mut self,
        script: &Script,
        inputs: &BTreeMap<String, LaneInput<'_>>,
    ) -> io::Result<()> {
        use otohane_plan::{decisions::PointEdge, edit_v4::Anchor};
        let mut overrides = BTreeMap::new();
        for (speaker, input) in inputs {
            self.pans.extend(
                input
                    .ledger
                    .pans()
                    .iter()
                    .map(|(k, p)| (k.as_str().to_owned(), p.value())),
            );
            for (id, anchor) in input.ledger.anchors() {
                if !script.events.contains_key(id.as_str())
                    || overrides
                        .insert(id.as_str(), (speaker, input, anchor))
                        .is_some()
                {
                    return Err(invalid("unknown or duplicate SE anchor"));
                }
            }
        }
        for (id, event) in &script.events {
            let frame = match overrides.get(id.as_str()) {
                Some((_, _, Anchor::Program { block_id, edge })) => self
                    .blocks
                    .get(block_id.as_str())
                    .map(|span| span[usize::from(*edge == PointEdge::End)]),
                Some((
                    speaker,
                    input,
                    Anchor::Source {
                        segment,
                        boundary,
                        edge,
                        ..
                    },
                )) => {
                    let p = input
                        .ledger
                        .edit()
                        .boundaries()
                        .get(boundary)
                        .ok_or_else(|| invalid("missing boundary"))?
                        .frame
                        .value();
                    let points = self.lanes[*speaker]
                        .clips
                        .iter()
                        .filter(|c| {
                            c.segment == segment.as_str()
                                && if *edge == PointEdge::End {
                                    c.source[0] < p && p <= c.source[1]
                                } else {
                                    c.source[0] <= p && p < c.source[1]
                                }
                        })
                        .map(|c| c.program[0] + (p - c.source[0]))
                        .collect::<Vec<_>>();
                    match points.as_slice() {
                        [p] => Some(*p),
                        _ => None,
                    }
                }
                None if event.standalone => script
                    .compiled
                    .as_ref()
                    .and_then(|doc| doc["timeline"].as_array())
                    .and_then(|blocks| blocks.iter().find(|b| b["se"]["id"] == id.as_str()))
                    .and_then(|b| self.blocks.get(b["id"].as_str()?))
                    .map(|span| span[0]),
                None => {
                    let utterance = event
                        .utterance
                        .as_deref()
                        .ok_or_else(|| invalid("missing event utterance"))?;
                    if let Some(cue) = event.at.strip_prefix("cue:") {
                        let mut points = std::collections::BTreeSet::new();
                        for (speaker, input) in inputs {
                            for &p in input
                                .cue_candidates
                                .get(&format!("{utterance}:cue:{cue}"))
                                .into_iter()
                                .flatten()
                            {
                                for c in &self.lanes[speaker].clips {
                                    if c.utterance_id == utterance
                                        && c.source[0] <= p
                                        && p < c.source[1]
                                    {
                                        points.insert(c.program[0] + (p - c.source[0]));
                                    }
                                }
                            }
                        }
                        if points.len() == 1 {
                            points.first().copied()
                        } else {
                            None
                        }
                    } else {
                        self.blocks
                            .get(utterance)
                            .map(|span| span[usize::from(event.at == "end")])
                    }
                }
            }
            .ok_or_else(|| invalid(format!("unresolved SE anchor {id}")))?;
            self.se_anchors.insert(id.clone(), frame);
        }
        Ok(())
    }

    pub fn stream_post_roll(&self, stop: i64, duration: i64) -> io::Result<i64> {
        let mut end = add(stop, duration)?;
        for id in &self.spacing_blocks {
            let [start, finish] = *self
                .blocks
                .get(id)
                .ok_or_else(|| invalid("missing spacing block"))?;
            if stop <= start && start < end {
                end = add(end, finish - start)?;
            }
        }
        Ok(end - stop)
    }
}
