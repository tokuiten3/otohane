pub struct PulseDetector {
    gap: usize,
    current: Option<(usize, usize)>,
    pulses: Vec<(usize, usize)>,
}

impl PulseDetector {
    pub fn new(min_gap_frames: usize) -> Self {
        Self {
            gap: min_gap_frames,
            current: None,
            pulses: Vec::new(),
        }
    }

    pub fn observe_active(&mut self, frame: usize) {
        match self.current {
            Some((start, last)) if frame.saturating_sub(last) <= self.gap.saturating_add(1) => {
                self.current = Some((start, frame));
            }
            _ => {
                self.flush();
                self.current = Some((frame, frame));
            }
        }
    }

    fn flush(&mut self) {
        if let Some((start, last)) = self.current.take() {
            self.pulses.push((start, last.saturating_add(1)));
        }
    }

    pub fn finish(mut self) -> Vec<(usize, usize)> {
        self.flush();
        self.pulses
    }
}
