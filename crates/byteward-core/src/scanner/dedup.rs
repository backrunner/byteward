use std::sync::Mutex;

const NUM_SHARDS: usize = 64;
const CTRL_EMPTY: u8 = 0x80;

/// SwissTable-style open-addressed flat 64-bit hash set shard with 16-byte SIMD control groups.
/// Uses Apple Silicon hardware CRC32 (`__crc32cd`) + ARM64 NEON 16-way `vceqq_u8` tag matching
/// to deduplicate POSIX hardlinks (`nlink > 1`) and APFS CoW clones (`ATTR_CMNEXT_CLONEID`).
struct FlatSimdShard {
    ctrl: Vec<u8>,
    keys: Vec<u64>,
    len: usize,
    group_mask: usize,
}

impl FlatSimdShard {
    fn with_groups(groups: usize) -> Self {
        debug_assert!(groups.is_power_of_two());
        let cap = groups * 16;
        Self {
            ctrl: vec![CTRL_EMPTY; cap],
            keys: vec![0u64; cap],
            len: 0,
            group_mask: groups - 1,
        }
    }

    #[inline(always)]
    fn insert(&mut self, key: u64, hash: u64) -> bool {
        // Grow at 75% load factor
        let cap = self.keys.len();
        if (self.len + 1) * 4 >= cap * 3 {
            self.rehash( (cap / 16) * 2 );
        }

        let h2 = ((hash >> 57) as u8) & 0x7F;
        let mut grp = ((hash >> 6) as usize) & self.group_mask;

        loop {
            let base = grp * 16;
            #[cfg(target_arch = "aarch64")]
            unsafe {
                use std::arch::aarch64::*;
                let cvec = vld1q_u8(self.ctrl.as_ptr().add(base));
                let match_h2 = vceqq_u8(cvec, vdupq_n_u8(h2));
                let mut m_mask = vget_lane_u64(
                    vreinterpret_u64_u8(vshrn_n_u16(vreinterpretq_u16_u8(match_h2), 4)),
                    0,
                );
                while m_mask != 0 {
                    let lane = (m_mask.trailing_zeros() >> 2) as usize;
                    if *self.keys.get_unchecked(base + lane) == key {
                        return false;
                    }
                    m_mask &= !(0xFu64 << (lane * 4));
                }

                let match_empty = vceqq_u8(cvec, vdupq_n_u8(CTRL_EMPTY));
                let e_mask = vget_lane_u64(
                    vreinterpret_u64_u8(vshrn_n_u16(vreinterpretq_u16_u8(match_empty), 4)),
                    0,
                );
                if e_mask != 0 {
                    let slot = base + ((e_mask.trailing_zeros() >> 2) as usize);
                    *self.ctrl.get_unchecked_mut(slot) = h2;
                    *self.keys.get_unchecked_mut(slot) = key;
                    self.len += 1;
                    return true;
                }
            }

            #[cfg(not(target_arch = "aarch64"))]
            {
                let mut empty_slot: Option<usize> = None;
                for lane in 0..16 {
                    let c = self.ctrl[base + lane];
                    if c == h2 && self.keys[base + lane] == key {
                        return false;
                    }
                    if c == CTRL_EMPTY && empty_slot.is_none() {
                        empty_slot = Some(base + lane);
                    }
                }
                if let Some(slot) = empty_slot {
                    self.ctrl[slot] = h2;
                    self.keys[slot] = key;
                    self.len += 1;
                    return true;
                }
            }

            grp = (grp + 1) & self.group_mask;
        }
    }

    fn rehash(&mut self, new_groups: usize) {
        let mut next = Self::with_groups(new_groups);
        for i in 0..self.keys.len() {
            if self.ctrl[i] != CTRL_EMPTY {
                let k = self.keys[i];
                let h = fast_hash_u64(k);
                let _ = next.insert(k, h);
            }
        }
        *self = next;
    }
}

#[inline(always)]
fn fast_hash_u64(key: u64) -> u64 {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        let c0 = std::arch::aarch64::__crc32cd(0x9E37_79B9, key);
        let c1 = std::arch::aarch64::__crc32cd(c0, key.rotate_right(32) ^ 0xBF58_476D_1CE4_E5B9);
        ((c0 as u64) << 32) | (c1 as u64)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut x = key;
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    }
}

#[repr(align(64))]
struct AlignedShardMutex(Mutex<FlatSimdShard>);

pub struct SimdDedupSet {
    shards: [AlignedShardMutex; NUM_SHARDS],
}

impl SimdDedupSet {
    pub fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| AlignedShardMutex(Mutex::new(FlatSimdShard::with_groups(16)))),
        }
    }

    /// Combines device ID, object ID (`ino` or APFS `clone_id`), and kind flag into a single 64-bit key
    /// and performs 16-way NEON deduplication lookup. Returns `true` on FIRST sight.
    #[inline]
    pub fn insert(&self, dev: i32, id: u64, is_clone: bool) -> bool {
        let dev_tag = ((dev as u32 as u64) & 0x7FF) << 52;
        let clone_bit = if is_clone { 1u64 << 63 } else { 0u64 };
        let packed_key = clone_bit | dev_tag | (id & 0x000F_FFFF_FFFF_FFFF);
        let h = fast_hash_u64(packed_key);
        let shard_idx = (h as usize) & (NUM_SHARDS - 1);
        if let Ok(mut guard) = self.shards[shard_idx].0.lock() {
            guard.insert(packed_key, h)
        } else {
            true
        }
    }
}

impl Default for SimdDedupSet {
    fn default() -> Self {
        Self::new()
    }
}
