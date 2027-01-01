//! A map for the short keys a placement looks up over and over (resource and activity ids).
//!
//! The standard hasher keeps an attacker from choosing keys that collide; looking an id up costs
//! more than what is then read. These maps live for one placement, over ids of one problem, so a
//! plain multiplicative hash does. Nothing may depend on the order such a map is read in, which
//! holds of the standard one as well.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

pub(crate) type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;

#[derive(Default)]
pub(crate) struct FastHasher(u64);

impl FastHasher {
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for FastHasher {
    fn write(&mut self, bytes: &[u8]) {
        let mut words = bytes.chunks_exact(8);
        for word in &mut words {
            self.add(u64::from_le_bytes(word.try_into().expect("eight bytes")));
        }
        let rest = words.remainder();
        if !rest.is_empty() {
            let mut word = [0; 8];
            word[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(word));
        }
    }

    fn write_u8(&mut self, n: u8) {
        self.add(u64::from(n));
    }

    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }

    fn finish(&self) -> u64 {
        // The map picks a bucket by the low bits, which a product mixes least.
        self.0 ^ (self.0 >> 32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::hash::{BuildHasher, Hash};

    #[test]
    fn ids_that_differ_in_a_digit_are_told_apart() {
        let of = BuildHasherDefault::<FastHasher>::default();
        let (mut hashes, mut buckets) = (HashSet::new(), HashSet::new());
        for k in 0..4096 {
            let mut hasher = of.build_hasher();
            format!("resource-number-{k}").hash(&mut hasher);
            hashes.insert(hasher.finish());
            buckets.insert(hasher.finish() & 4095);
        }
        assert_eq!(hashes.len(), 4096);
        // Thrown at random, 4096 keys fill some 63 % of as many buckets.
        assert!(buckets.len() > 2200, "only {} buckets", buckets.len());
    }
}
