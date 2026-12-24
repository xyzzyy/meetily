//! Deterministic synthetic input. Integer random numbers and exact float operations only, so the
//! Blood program generates identical bits.
pub struct Signal { state: u64 }

const WORDS: [&str; 16] = [
    "budget", "the", "migration", "we", "should", "ship", "Zürich", "team", "agreed", "on",
    "会議", "timeline", "risk", "naïve", "and", "review",
];

impl Signal {
    pub fn new(seed: u64) -> Self { Self { state: 0x9E37_79B9_7F4A_7C15 ^ (seed << 32) ^ seed } }

    pub fn next(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    /// Smoothed noise in 100 ms bursts of varying level, a quarter of them silent.
    pub fn speech(&mut self, samples: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(samples);
        let (mut low, mut level) = (0.0f32, 0.0f32);
        for i in 0..samples {
            if i % 4800 == 0 {
                let r = self.next() >> 61;
                level = if r < 2 { 0.0 } else { r as f32 / 4.0 };
            }
            let noise = (self.next() >> 40) as f32 / 8_388_608.0 - 1.0;
            low += 0.25 * (noise - low);
            out.push(low * level);
        }
        out
    }

    pub fn transcript(&mut self, bytes: usize) -> String {
        let mut out = String::with_capacity(bytes + 64);
        while out.len() < bytes {
            let words = 5 + self.next() % 14;
            for i in 0..words {
                if i > 0 { out.push(' '); }
                out.push_str(WORDS[(self.next() >> 60) as usize]);
            }
            out.push_str(if self.next() % 6 == 0 { ".\n" } else { ". " });
        }
        out
    }

    /// A fenced report with reasoning blocks scattered through it.
    pub fn markdown(&mut self, bytes: usize) -> String {
        let mut out = String::from("```markdown\n# Weekly sync\n");
        while out.len() < bytes {
            match self.next() % 5 {
                0 => { out.push_str("<think>"); out.push_str(&self.transcript(400)); out.push_str("</think>\n"); }
                1 => out.push_str("## Decisions <b>bold</b>\n"),
                2 => { out.push_str("<THINKING class=\"x\">"); out.push_str(&self.transcript(100)); out.push_str("</Thinking >\n"); }
                _ => { out.push_str("- "); out.push_str(&self.transcript(300)); out.push('\n'); }
            }
        }
        out.push_str("```\n");
        out
    }
}

/// FNV-1a over 64-bit words.
pub fn checksum(words: impl Iterator<Item = u64>) -> u64 {
    words.fold(0xcbf2_9ce4_8422_2325, |h, w| (h ^ w).wrapping_mul(0x0000_0100_0000_01b3))
}
pub fn checksum_f32(v: &[f32]) -> u64 { checksum(v.iter().map(|x| x.to_bits() as u64)) }
pub fn checksum_text(s: &str) -> u64 { checksum(s.bytes().map(u64::from)) }
