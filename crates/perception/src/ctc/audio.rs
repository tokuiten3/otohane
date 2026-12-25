use super::{invalid, io, Path};
use otohane_io::audio::AudioReader;
use std::collections::VecDeque;

// scipy.signal.firwin(61, 1/3, window=("kaiser", 5.0)), through the centre tap.
const FIR: [f32; 31] = [
    -4.7730705e-19,
    -0.0005075758,
    -0.0007171615,
    1.2363095e-18,
    0.0012758309,
    0.0016363257,
    -2.3296367e-18,
    -0.0025516902,
    -0.0031211658,
    3.7379655e-18,
    0.004526423,
    0.005382747,
    -5.394487e-18,
    -0.0074672885,
    -0.008729113,
    7.188059e-18,
    0.011807636,
    0.01369067,
    -8.973914e-18,
    -0.018398488,
    -0.02138583,
    1.0590673e-17,
    0.029341038,
    0.03484134,
    -1.1881191e-17,
    -0.05182809,
    -0.066263236,
    1.2713992e-17,
    0.13655221,
    0.27514774,
    0.3335354,
];

pub(super) struct Audio {
    reader: AudioReader,
    block: Vec<f64>,
    pending: VecDeque<f32>,
    pub frames: usize,
    pub samples: usize,
}

impl Audio {
    pub fn open(path: &Path) -> io::Result<Self> {
        let reader = AudioReader::open(path)?;
        let info = reader.info();
        if info.sample_rate != 48000 || !matches!(info.channels, 1 | 2) {
            return Err(invalid("expected 48 kHz mono or stereo"));
        }
        let frames = usize::try_from(info.frames).map_err(invalid)?;
        Ok(Self {
            reader,
            block: vec![0.; 8192 * info.channels as usize],
            pending: VecDeque::from([0.; 30]),
            frames,
            samples: frames.div_ceil(3),
        })
    }

    pub fn fill(&mut self, ring: &mut VecDeque<f32>, length: usize) -> io::Result<()> {
        while ring.len() < length {
            if self.pending.len() < 61 {
                let count = self.reader.read_frames(&mut self.block)?;
                let channels = self.reader.info().channels as usize;
                if count == 0 {
                    self.pending.extend([0.; 30]);
                } else {
                    self.pending
                        .extend(self.block[..count * channels].chunks_exact(channels).map(
                            |frame| frame.iter().map(|x| *x as f32).sum::<f32>() / channels as f32,
                        ));
                }
            }
            let block = self.pending.make_contiguous();
            let count = (length - ring.len()).min(block.len().saturating_sub(60).div_ceil(3));
            for frame in block.windows(61).step_by(3).take(count) {
                ring.push_back(
                    frame
                        .iter()
                        .enumerate()
                        .fold(0., |acc, (i, x)| acc + x * FIR[i.min(60 - i)]),
                );
            }
            self.pending.drain(..count * 3);
        }
        Ok(())
    }
}

pub(super) fn normalize(window: &VecDeque<f32>) -> Vec<f32> {
    let n = window.len() as f64;
    let mean = window.iter().map(|&x| f64::from(x)).sum::<f64>() / n;
    let variance = window
        .iter()
        .map(|&x| (f64::from(x) - mean).powi(2))
        .sum::<f64>()
        / n;
    let scale = 1.0 / (variance as f32 + 1e-5).sqrt();
    window.iter().map(|&x| (x - mean as f32) * scale).collect()
}
