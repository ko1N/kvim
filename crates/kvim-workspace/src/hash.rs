//! Stable non-cryptographic hashes for bounded local persistence formats.
//!
//! These hashes identify data inside kvim. They do not authenticate data and
//! must not be used for security decisions.

/// Returns the FNV-1a 64-bit hash of one byte sequence.
#[must_use]
pub(crate) fn content_hash(bytes: &[u8]) -> u64 {
    let mut hasher = ContentHasher::new();
    hasher.update(bytes);
    hasher.finish()
}

/// The FNV-1a 64-bit hash of a byte sequence that arrives in parts.
///
/// The constants are the 64-bit offset basis and prime of the FNV-1a function
/// that the authors publish at <http://www.isthe.com/chongo/tech/comp/fnv/>.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ContentHasher(u64);

impl ContentHasher {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    /// Starts the hash of an empty sequence.
    pub(crate) const fn new() -> Self {
        Self(Self::OFFSET)
    }

    /// Adds the next part of the sequence.
    pub(crate) fn update(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(Self::PRIME);
        }
    }

    /// Returns the hash of the parts so far.
    pub(crate) const fn finish(self) -> u64 {
        self.0
    }
}
