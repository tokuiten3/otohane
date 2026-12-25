use super::RecoveryProposal;

const COMPETITOR_MARGIN_X10000: u32 = 1_500;
pub(super) fn resolve_competition(mut proposals: Vec<RecoveryProposal>) -> Vec<RecoveryProposal> {
    proposals.sort_by(|a, b| {
        (a.lexical.start().value(), a.lexical.end().value())
            .cmp(&(b.lexical.start().value(), b.lexical.end().value()))
            .then(a.evidence.marker_frame.cmp(&b.evidence.marker_frame))
            .then(a.dialogue_id.cmp(&b.dialogue_id))
    });
    let mut groups: Vec<(i64, Vec<RecoveryProposal>)> = Vec::new();
    for proposal in proposals {
        match groups.last_mut() {
            Some((reach, group))
                if proposal.lexical.start().value() < *reach
                    || group.iter().any(|kept| {
                        kept.replace_read_index.is_some()
                            && kept.replace_read_index == proposal.replace_read_index
                    }) =>
            {
                *reach = (*reach).max(proposal.lexical.end().value());
                group.push(proposal);
            }
            _ => groups.push((proposal.lexical.end().value(), vec![proposal])),
        }
    }
    let mut accepted = Vec::new();
    for (_, group) in groups {
        let mut distinct: Vec<RecoveryProposal> = Vec::new();
        for proposal in group {
            if !distinct.iter().any(|kept| {
                kept.dialogue_id == proposal.dialogue_id
                    && kept.replace_read_index == proposal.replace_read_index
                    && kept.evidence.kind == proposal.evidence.kind
                    && kept.lexical == proposal.lexical
            }) {
                distinct.push(proposal);
            }
        }
        distinct.sort_by(|a, b| {
            b.evidence
                .mean_probability_x10000
                .cmp(&a.evidence.mean_probability_x10000)
        });
        let clear = match distinct.as_slice() {
            [_] => true,
            [best, second, ..] => competitor_is_clear(
                best.evidence.mean_probability_x10000,
                second.evidence.mean_probability_x10000,
            ),
            [] => false,
        };
        if clear {
            accepted.extend(distinct.into_iter().next());
        }
    }
    accepted
}

fn competitor_is_clear(best_x10000: u32, second_x10000: u32) -> bool {
    best_x10000 >= second_x10000 + COMPETITOR_MARGIN_X10000
}

#[cfg(test)]
mod tests {
    use super::competitor_is_clear;
    #[test]
    fn competitors_require_the_calibrated_x10000_margin() {
        assert!(!competitor_is_clear(5_000, 3_600));
        assert!(competitor_is_clear(5_000, 3_500));
    }
}
