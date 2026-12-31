use super::*;
use serde_json::json;
use serde_json::Value;
fn two_voices() -> Timeline {
    let clip = |segment: &str, source: Span, program: Span| json!({"segment":segment,"utterance_id":segment,"block_id":segment,"role":"lead","source":source,"program":program});
    let lane = |clips: Value| json!({"source":"voice","sha256":"a1".repeat(32),"snapshot_sha256":"a2".repeat(32),"frames":100,"sample_rate":48000,"clock_id":1,"clips":clips});
    let mut a = lane(json!([
        clip("b0001", [0, 20], [0, 20]),
        clip("b0002", [50, 80], [20, 50])
    ]));
    a["crossfades"] = json!({"0":{"program":[18,23],"left_read":[18,23],"right_read":[48,53]}});
    let b = lane(json!([clip("b0003", [5, 25], [10, 30])]));
    let doc = json!({"schema":SCHEMA,"program_clock":48000,"program_frames":50,"blocks":{"b0001":[0,20],"b0002":[20,50],"b0003":[10,30]},"lanes":{"a":a,"b":b}});
    Timeline::decode(&serde_json::to_vec(&doc).unwrap()).unwrap()
}
#[test]
fn excerpt_expands_across_a_quiet_handle() {
    let mut t = two_voices();
    t.lanes.get_mut("a").unwrap().crossfades.clear();
    t.lanes.get_mut("b").unwrap().quiet = vec![[5, 25]];
    t.lanes.get_mut("a").unwrap().quiet = vec![[50, 80]];
    assert_eq!(t.excerpt("b0001", "b0001").unwrap(), [0, 50]);
    t.lanes.get_mut("b").unwrap().clips[0].speech.push([14, 16]);
    assert!(t.excerpt("b0001", "b0001").is_err());
}
#[test]
fn fade_reads_contribute_both_sources_and_block_spacing_and_excerpt() {
    let mut timeline = two_voices();
    let hits = timeline.project([20, 21], None).unwrap();
    assert_eq!(
        hits.iter().map(|hit| hit.source).collect::<Vec<_>>(),
        [[20, 21], [50, 51], [15, 16]]
    );
    assert_eq!(
        serde_json::to_string(&hits[1]).unwrap(),
        r#"{"speaker":"a","block_id":"b0002","utterance_id":"b0002","segment":"b0002","source":[50,51],"program":[20,21],"crossfades":[{"side":"right","program":[18,23],"left_read":[18,23],"right_read":[48,53]}]}"#
    );
    assert!(timeline.excerpt("b0001", "b0001").is_err());
    let lane = timeline.lanes.get_mut("a").unwrap();
    lane.quiet = vec![[0, 100]];
    assert_eq!(
        lane.split_quiet(20).unwrap_err().to_string(),
        "SpacingUnavailable"
    );
    let lane = timeline.lanes.get_mut("b").unwrap();
    lane.clips[0].acoustic = Some(vec![[15, 17], [22, 24]]);
    assert!(lane.split_quiet(25).is_err());
    lane.quiet = vec![[0, 100]];
    assert!(lane.split_quiet(20).is_err());
    lane.quiet = vec![[18, 24]];
    lane.split_quiet(25).unwrap();
    assert_eq!(lane.clips[0].source, [5, 20]);
    assert_eq!(lane.clips[1].source, [20, 25]);
    assert_eq!(lane.clips[0].placement_ranges(), [[15, 17]]);
    assert_eq!(lane.clips[1].placement_ranges(), [[22, 24]]);
}

#[test]
fn decode_validates_effects_and_reads_legacy_fields() {
    let mut doc = serde_json::to_value(two_voices()).unwrap();
    let decode = |doc: &Value| Timeline::decode(&serde_json::to_vec(doc).unwrap());
    doc["se"] = json!([{"id":"hit","asset":"bell","source":[0,8],"program":[10,50],"gain_db":-3.0,"pan":-1.0}]);
    doc["pans"] = json!({"b0001":1.0});
    let legacy = decode(&doc).unwrap();
    assert_eq!(legacy.se[0].asset, "bell");
    assert_eq!(legacy.se[0].playback, None);
    doc = serde_json::to_value(legacy).unwrap();
    doc["se"][0]["playback"] = json!("once");
    assert!(decode(&doc).is_ok());
    doc["se"][0]["playback"] = json!("repeat");
    for (field, value) in [
        ("source", json!([4, 3])),
        ("source", json!([-1, 8])),
        ("program", json!([10, 10])),
        ("program", json!([-1, 50])),
        ("program", json!([10, 51])),
        ("playback", json!("loop")),
        ("fade_in_frames", json!(-1)),
        ("fade_out_frames", json!(i64::MAX)),
        ("gain_db", json!(10000)),
        ("gain_db", json!(-10000)),
        ("pan", json!(1.1)),
    ] {
        let mut invalid = doc.clone();
        invalid["se"][0][field] = value;
        assert!(decode(&invalid).is_err(), "{field}");
    }
    doc["se"][0]["fade_in_frames"] = json!(20);
    doc["se"][0]["fade_out_frames"] = json!(20);
    assert!(decode(&doc).is_ok());
    doc["se"][0]["fade_out_frames"] = json!(21);
    assert!(decode(&doc).is_err());
    doc["se"][0]["fade_out_frames"] = json!(0);
    doc["se"][0]["playback"] = json!("once");
    assert!(decode(&doc).is_err());
    doc["se"][0]["fade_in_frames"] = json!(0);
    doc["pans"]["b0001"] = json!(-1.1);
    assert!(decode(&doc).is_err());
}
