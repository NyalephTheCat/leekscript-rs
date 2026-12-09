//! `java.util.Random`-exact generator (stdlib §1.11, semantics §9.1).

const MULTIPLIER: u64 = 0x5_DEEC_E66D;
const ADDEND: u64 = 0xB;
const MASK: u64 = (1 << 48) - 1;

/// A bit-exact port of `java.util.Random`.
#[derive(Debug, Clone)]
pub struct JavaRandom {
    seed: u64,
}

impl JavaRandom {
    /// `new Random(seed)`.
    pub fn new(seed: i64) -> Self {
        JavaRandom {
            seed: (seed as u64 ^ MULTIPLIER) & MASK,
        }
    }

    /// `setSeed(seed)`.
    pub fn set_seed(&mut self, seed: i64) {
        self.seed = (seed as u64 ^ MULTIPLIER) & MASK;
    }

    /// `next(bits)`: the top `bits` bits of the 48-bit state, as a signed 32-bit int.
    pub fn next(&mut self, bits: u32) -> i32 {
        self.seed = (self.seed.wrapping_mul(MULTIPLIER).wrapping_add(ADDEND)) & MASK;
        (self.seed >> (48 - bits)) as i32
    }

    /// `nextInt()`.
    pub fn next_int(&mut self) -> i32 {
        self.next(32)
    }

    /// `nextInt(bound)` for `bound > 0` (returns 0 for a non-positive bound instead of
    /// throwing).
    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        if bound <= 0 {
            return 0;
        }
        let mut r = self.next(31);
        let m = bound - 1;
        if bound & m == 0 {
            return ((bound as i64 * r as i64) >> 31) as i32;
        }
        let mut u = r;
        loop {
            r = u % bound;
            if u.wrapping_sub(r).wrapping_add(m) >= 0 {
                return r;
            }
            u = self.next(31);
        }
    }

    /// `nextDouble()`: `((next(26) << 27) + next(27)) × 2^-53`.
    pub fn next_double(&mut self) -> f64 {
        let hi = self.next(26) as i64;
        let lo = self.next(27) as i64;
        ((hi << 27) + lo) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// The AI's `getInt(min, max)`: inclusive, 32-bit; returns 0 without drawing when
    /// `max − min + 1 ≤ 0` (32-bit arithmetic).
    pub fn get_int(&mut self, min: i32, max: i32) -> i32 {
        let span = max.wrapping_sub(min).wrapping_add(1);
        if span <= 0 {
            return 0;
        }
        min.wrapping_add(self.next_int_bound(span))
    }

    /// The AI's `getLong(min, max)`: `0` for an empty or overflowing span; bounds within the
    /// int range draw like [`JavaRandom::get_int`], others `min + ⌊nextDouble() × span⌋`.
    pub fn get_long(&mut self, min: i64, max: i64) -> i64 {
        let span = max.wrapping_sub(min).wrapping_add(1);
        if span <= 0 {
            return 0;
        }
        if min >= i32::MIN as i64 && max <= i32::MAX as i64 {
            return min
                + self.next_int_bound((max as i32).wrapping_sub(min as i32).wrapping_add(1))
                    as i64;
        }
        min.wrapping_add((self.next_double() * span as f64) as i64)
    }

    /// The AI's `getDouble()` = `nextDouble()`.
    pub fn get_double(&mut self) -> f64 {
        self.next_double()
    }

    /// Java `Collections.shuffle(list, this)`: for `i` from `n` down to 2, swap `i − 1` and
    /// `nextInt(i)`.
    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        let n = items.len();
        let mut i = n;
        while i > 1 {
            let j = self.next_int_bound(i as i32) as usize;
            items.swap(i - 1, j);
            i -= 1;
        }
    }
}

/// LeekScript shuffling (stdlib §1.11): one `getInt(0, 2^31 − 2)` draw from the AI generator
/// seeds a fresh `java.util.Random` that runs `Collections.shuffle`.
pub fn leek_shuffle<T>(ai: &mut JavaRandom, items: &mut [T]) {
    let seed = ai.get_int(0, i32::MAX - 1);
    let mut r = JavaRandom::new(seed as i64);
    r.shuffle(items);
}

/// SplitMix64 finaliser used by the fight generator to seed each entity.
pub fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Seed of an entity's AI generator in a fight: `mix64(fightSeed × 0x9E3779B97F4A7C15 + fid)`.
pub fn entity_seed(fight_seed: i64, fid: i64) -> i64 {
    mix64(
        (fight_seed as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(fid as u64),
    ) as i64
}
