//! Shared placement hash for object journals and cluster routing.
/// Murmur3 (x86, 32 bits, seed 0) of `parts` joined, each UTF-16 unit as
/// its low byte then its high byte, as `Murmur3HashFunction.hash(String)`.
pub fn murmur3(parts: &[&str]) -> i32 {
    let mut m = Murmur3::default();
    for part in parts {
        for unit in part.encode_utf16() {
            let [low, high] = unit.to_le_bytes();
            m.push(low);
            m.push(high);
        }
    }
    m.finish()
}

const C1: u32 = 0xcc9e_2d51;
const C2: u32 = 0x1b87_3593;

#[derive(Default)]
struct Murmur3 {
    h: u32,
    block: u32,
    filled: u32,
    len: u32,
}

impl Murmur3 {
    fn push(&mut self, byte: u8) {
        self.block |= u32::from(byte).wrapping_shl(self.filled.wrapping_mul(8));
        self.filled = self.filled.wrapping_add(1);
        self.len = self.len.wrapping_add(1);
        if self.filled == 4 {
            self.h ^= mix(self.block);
            self.h = self
                .h
                .rotate_left(13)
                .wrapping_mul(5)
                .wrapping_add(0xe654_6b64);
            self.block = 0;
            self.filled = 0;
        }
    }

    fn finish(self) -> i32 {
        let mut h = self.h;
        if self.filled > 0 {
            h ^= mix(self.block);
        }
        h ^= self.len;
        h ^= h >> 16;
        h = h.wrapping_mul(0x85eb_ca6b);
        h ^= h >> 13;
        h = h.wrapping_mul(0xc2b2_ae35);
        h ^= h >> 16;
        i32::from_ne_bytes(h.to_ne_bytes())
    }
}

fn mix(k: u32) -> u32 {
    k.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2)
}
