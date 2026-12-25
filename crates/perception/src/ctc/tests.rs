use super::*;
use otohane_audio::media::wave::write_pcm24;
use otohane_plan::snapshot::ContentHash;

#[test]
fn scipy_polyphase_at_both_edges_and_across_a_block() {
    let dir = tempfile::tempdir().expect("audio directory");
    let path = dir.path().join("impulses.wav");
    let mut stereo = vec![0; 8201 * 2];
    for index in [0, 8191, 8200] {
        stereo[index * 2] = 1 << 30;
    }
    write_pcm24(&path, &stereo, 48000, 2).expect("stereo fixture");
    let mut source = audio::Audio::open(&path).expect("read fixture");
    let mut ring = VecDeque::new();
    source.fill(&mut ring, 2710).expect("first block");
    assert!((ring[0] - 0.08338385).abs() < 1e-7);
    ring.drain(..2700);
    source.fill(&mut ring, source.samples - 2700).expect("tail");
    assert_eq!(ring.len(), 34);
    for (actual, expected) in ring.iter().skip(26).zip([
        0.00264238,
        -0.00400077,
        0.00652806,
        -0.01314314,
        0.06344048,
        0.04284839,
        -0.02952283,
        0.07612219,
    ]) {
        assert!((actual - expected).abs() < 1e-7);
    }
}

#[test]
fn layer_norm_uses_population_variance_and_epsilon() {
    let samples = VecDeque::from([0.001, 0.002, 0.003]);
    let window = audio::normalize(&samples);
    for (actual, expected) in window.iter().zip([-0.3061862, 0., 0.3061862]) {
        assert!((actual - expected).abs() < 1e-6);
    }
    assert_eq!(
        audio::normalize(&VecDeque::from([0.25; 400])),
        vec![0.; 400]
    );
}

#[test]
fn log_softmax_matches_torch_cpu_on_blank_dominated_rows() {
    let mut logits = [-17.; CLASSES];
    logits[0] = 0.;
    let row = log_softmax(&logits);
    assert_eq!(row[0], -1.4305105e-6);
    assert!(row[1..].iter().all(|&x| x == -17.000002));
}

#[test]
fn receptive_field_and_core_cutoffs() {
    assert_eq!(
        [399, 400, 719, 720, CORE, CORE + 80, CORE + 399, CORE + 400].map(frames),
        [0, 1, 1, 2, 1499, 1500, 1500, 1501]
    );
}

#[test]
fn store_rejects_truncated_extended_and_foreign_output() {
    let dir = tempfile::tempdir().expect("store directory");
    let path = dir.path().join("ctc.f32");
    let model = Model {
        root: dir.path().into(),
        library: dir.path().into(),
        identity: json!({"model_file_digest":"1".repeat(64)}),
    };
    let mut labels: Vec<_> = VOCAB.split_whitespace().collect();
    labels[0] = "-";
    let header = json!({"identity":model.identity,"labels":labels,"source_frames":2160,"frames":2});
    let encode = |header: &Value, size: usize| {
        let mut bytes = format!("{header}\n").into_bytes();
        bytes.resize(bytes.len() + size, 0);
        bytes
    };
    let size = 2 * CLASSES * 4;
    let read = |bytes: Vec<u8>| {
        fs::write(&path, bytes).expect("write store");
        model.read_store(&path, ContentHash::from([2; 32]))
    };
    let raw = read(encode(&header, size)).expect("complete store");
    assert_eq!((raw.rows.len(), raw.rows[1].len()), (2, CLASSES));
    for size in [0, size - 4, size + 4] {
        assert!(read(encode(&header, size)).is_err());
    }
    for (key, value) in [
        ("identity", json!({})),
        ("labels", json!(["-"])),
        ("source_frames", json!(-1)),
        ("source_frames", json!(1197)),
        ("frames", json!(3)),
    ] {
        let mut changed = header.clone();
        changed[key] = value;
        assert!(read(encode(&changed, size)).is_err(), "{key}");
    }
    assert!(read(vec![b' '; 70000]).is_err());
}
