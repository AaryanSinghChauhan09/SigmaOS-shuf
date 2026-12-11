//! shuf — generate random permutations.
#![forbid(unsafe_code)]

/// Simple deterministic-ish RNG (xorshift64) for shuffling without external deps.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.max(1))
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Shuffle a slice in place (Fisher-Yates).
pub fn shuffle<T>(items: &mut [T], seed: Option<u64>) {
    let seed = seed.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64 ^ d.as_secs())
            .unwrap_or(0x9E3779B97F4A7C15)
    });
    let mut rng = Rng::new(seed);
    for i in (1..items.len()).rev() {
        let j = rng.below(i + 1);
        items.swap(i, j);
    }
}

/// Generate shuffled lines.
pub fn shuffled_lines(input: &[String], seed: Option<u64>) -> Vec<String> {
    let mut v = input.to_vec();
    shuffle(&mut v, seed);
    v
}

/// head -n equivalent: take first n lines of shuffled input.
pub fn head_shuffled(input: &[String], n: usize, seed: Option<u64>) -> Vec<String> {
    let mut v = input.to_vec();
    shuffle(&mut v, seed);
    v.truncate(n);
    v
}
