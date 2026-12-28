use crate::scanner::arena::{
    DiskNode, EXT_BUCKET_ARCHIVE, EXT_BUCKET_BUILD, EXT_BUCKET_CACHE_LOG, EXT_BUCKET_DOCUMENT,
    EXT_BUCKET_MEDIA, EXT_BUCKET_SOURCE, EXT_BUCKET_WEIGHTS_DB,
};
use crate::scanner::evidence;
use std::time::{SystemTime, UNIX_EPOCH};

pub const DENSE_DIM: usize = 32;
pub const HASH_DIM: usize = 64;
pub const INPUT_DIM: usize = DENSE_DIM + HASH_DIM; // 96

// Hereditary path context bitflags propagated O(1) down the directory tree (eliminates full-path string allocs!)
pub const PATH_CTX_CACHES: u16 = 1 << 0;
pub const PATH_CTX_LOGS: u16 = 1 << 1;
pub const PATH_CTX_DOWNLOADS_TRASH: u16 = 1 << 2;
pub const PATH_CTX_PRECIOUS_ROOT: u16 = 1 << 3;
// Scanner-only context. Never fed into the 96-dimensional classifier.
const PATH_CTX_ORIGIN: u16 = 1 << 4;

pub(crate) fn inspect_origin(flags: u16) -> bool {
    flags & PATH_CTX_ORIGIN != 0
}

/// Only trees that can enter a cleanup rule need file attribute names.
/// Derive the component set directly from the catalogue so additions are
/// covered. Matching elsewhere is conservative and never grants eligibility.
fn origin_root(name: &str) -> bool {
    use std::{collections::HashSet, sync::OnceLock};
    static ROOTS: OnceLock<HashSet<&'static str>> = OnceLock::new();
    name == ".cache"
        || evidence::family(name) != 0
        || ROOTS
            .get_or_init(|| {
                crate::rules::catalog::BUILTIN_CACHE_RULES
                    .iter()
                    .filter(|r| r.safety_tier != "review")
                    .filter_map(|r| r.relative_path.rsplit('/').next())
                    .collect()
            })
            .contains(name)
}

#[inline(always)]
pub fn fnv1a_32(data: &[u8]) -> u32 {
    let mut h: u32 = 2_166_136_261;
    for &b in data {
        h ^= b as u32;
        h = h.wrapping_mul(16_777_619);
    }
    h
}

/// Zero-allocation stack-buffered 3-gram & token feature hashing with ARM64 NEON 4-lane FNV-1a
/// and NEON vectorized L2 normalization.
pub fn extract_hash_ngrams(name: &str, out_slice: &mut [f32]) {
    assert_eq!(out_slice.len(), HASH_DIM);
    out_slice.fill(0.0);
    let trimmed = name.trim().as_bytes();
    if trimmed.is_empty() {
        return;
    }

    // Lowercase & pad "^name$" on stack (cap to 124 bytes so stack buffer is fixed 128B)
    let cap_len = trimmed.len().min(124);
    let mut lower_buf = [0u8; 128];
    let mut padded = [0u8; 128];
    padded[0] = b'^';
    for i in 0..cap_len {
        let mut c = trimmed[i];
        if c.is_ascii_uppercase() {
            c |= 0x20;
        }
        lower_buf[i] = c;
        padded[i + 1] = c;
    }
    padded[cap_len + 1] = b'$';
    let pad_len = cap_len + 2;

    if pad_len >= 3 {
        let trigram_cnt = pad_len - 2;
        let mut i = 0usize;

        #[cfg(target_arch = "aarch64")]
        unsafe {
            use std::arch::aarch64::*;
            let v_offset = vdupq_n_u32(2_166_136_261);
            let v_prime = vdupq_n_u32(16_777_619);

            while i + 4 <= trigram_cnt {
                let b0 = [
                    padded[i] as u32,
                    padded[i + 1] as u32,
                    padded[i + 2] as u32,
                    padded[i + 3] as u32,
                ];
                let b1 = [
                    padded[i + 1] as u32,
                    padded[i + 2] as u32,
                    padded[i + 3] as u32,
                    padded[i + 4] as u32,
                ];
                let b2 = [
                    padded[i + 2] as u32,
                    padded[i + 3] as u32,
                    padded[i + 4] as u32,
                    padded[i + 5] as u32,
                ];

                let mut vh = veorq_u32(v_offset, vld1q_u32(b0.as_ptr()));
                vh = vmulq_u32(vh, v_prime);
                vh = veorq_u32(vh, vld1q_u32(b1.as_ptr()));
                vh = vmulq_u32(vh, v_prime);
                vh = veorq_u32(vh, vld1q_u32(b2.as_ptr()));
                vh = vmulq_u32(vh, v_prime);

                let mut hashes = [0u32; 4];
                vst1q_u32(hashes.as_mut_ptr(), vh);
                out_slice[(hashes[0] as usize) & 63] += 1.0;
                out_slice[(hashes[1] as usize) & 63] += 1.0;
                out_slice[(hashes[2] as usize) & 63] += 1.0;
                out_slice[(hashes[3] as usize) & 63] += 1.0;
                i += 4;
            }
        }

        while i < trigram_cnt {
            let idx = (fnv1a_32(&padded[i..i + 3]) as usize) & 63;
            out_slice[idx] += 1.0;
            i += 1;
        }
    }

    // Zero-allocation token hashing directly over stack `lower_buf[..cap_len]`
    let lower_slice = &lower_buf[..cap_len];
    let mut tok_start = 0usize;
    for pos in 0..=cap_len {
        let is_sep = pos == cap_len || {
            let b = lower_slice[pos];
            b == b'-' || b == b'_' || b == b'.' || b.is_ascii_whitespace()
        };
        if is_sep {
            let tok_len = pos - tok_start;
            if tok_len >= 2 {
                // Hash "tok:" prefix inline without heap Vec!
                let mut h: u32 = 2_166_136_261;
                for &pb in b"tok:" {
                    h ^= pb as u32;
                    h = h.wrapping_mul(16_777_619);
                }
                for &tb in &lower_slice[tok_start..pos] {
                    h ^= tb as u32;
                    h = h.wrapping_mul(16_777_619);
                }
                out_slice[(h as usize) & 63] += 1.25;
            }
            tok_start = pos + 1;
        }
    }

    // Vectorized L2 normalization across 64 floats (16 x float32x4_t)
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let ptr = out_slice.as_mut_ptr();
        let mut vsum0 = vdupq_n_f32(0.0);
        let mut vsum1 = vdupq_n_f32(0.0);
        let mut k = 0usize;
        while k < 64 {
            let v0 = vld1q_f32(ptr.add(k));
            let v1 = vld1q_f32(ptr.add(k + 4));
            vsum0 = vfmaq_f32(vsum0, v0, v0);
            vsum1 = vfmaq_f32(vsum1, v1, v1);
            k += 8;
        }
        let norm_sq = vaddvq_f32(vaddq_f32(vsum0, vsum1));
        if norm_sq > 1e-16 {
            let inv_norm = 1.0f32 / norm_sq.sqrt();
            let vinv = vdupq_n_f32(inv_norm);
            let mut j = 0usize;
            while j < 64 {
                let v0 = vmulq_f32(vld1q_f32(ptr.add(j)), vinv);
                let v1 = vmulq_f32(vld1q_f32(ptr.add(j + 4)), vinv);
                vst1q_f32(ptr.add(j), v0);
                vst1q_f32(ptr.add(j + 4), v1);
                j += 8;
            }
        }
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        let norm_sq: f32 = out_slice.iter().map(|v| v * v).sum();
        let norm = norm_sq.sqrt();
        if norm > 1e-8 {
            for v in out_slice.iter_mut() {
                *v /= norm;
            }
        }
    }
}

/// Computes initial `path_ctx_flags` for a scan root path once at scan startup.
pub fn compute_root_path_ctx_flags(root_path: &str) -> u16 {
    let mut flags = 0;
    let mut library = false;
    for part in root_path.split('/').filter(|s| !s.is_empty()) {
        flags = inherit_child_path_ctx_flags(flags, library, part);
        library = part.eq_ignore_ascii_case("library");
    }
    flags
}

/// Propagates `path_ctx_flags` from parent directory to child in O(1) using only child's short name!
#[inline]
pub fn inherit_child_path_ctx_flags(parent_flags: u16, parent_is_library: bool, child_name: &str) -> u16 {
    let mut flags = parent_flags;
    if !inspect_origin(flags) && origin_root(child_name) {
        flags |= PATH_CTX_ORIGIN;
    }
    // Every relevant component is short. ASCII case folding keeps UTF-8 valid.
    let mut buf = [0u8; 32];
    if child_name.len() > buf.len() {
        return flags;
    }
    let bytes = &mut buf[..child_name.len()];
    bytes.copy_from_slice(child_name.as_bytes());
    bytes.make_ascii_lowercase();
    let low = std::str::from_utf8(bytes).unwrap();
    if low == ".cache" || (parent_is_library && low == "caches") {
        flags |= PATH_CTX_CACHES;
    }
    if (parent_is_library && low == "logs") || low == "diagnosticreports" || low == "crashreporter" {
        flags |= PATH_CTX_LOGS;
    }
    if low == "downloads" || low == ".trash" {
        flags |= PATH_CTX_DOWNLOADS_TRASH;
    }
    if matches!(low, "documents" | "desktop" | "pictures" | "movies" | "music") {
        flags |= PATH_CTX_PRECIOUS_ROOT;
    }
    flags
}

pub fn extract_node_features(node: &DiskNode) -> [f32; INPUT_DIM] {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    extract_at(node, now)
}

pub fn extract_at(node: &DiskNode, now_unix: i64) -> [f32; INPUT_DIM] {
    let flags = compute_root_path_ctx_flags(&node.path);
    extract_with_context(node, flags, now_unix)
}

pub fn extract_with_context(node: &DiskNode, path_ctx_flags: u16, now_unix: i64) -> [f32; INPUT_DIM] {
    let mut x = [0.0f32; INPUT_DIM];
    let name = node.name.as_str();
    let size_bytes = node.size_bytes;
    let file_count = node.file_count;
    let latest_mtime = node.latest_mtime;
    let comp = &node.comp;
    let bucket_bytes = &comp.bucket_bytes;
    let stale_90d_bytes = comp.stale_90d_bytes;
    let stale_180d_bytes = comp.stale_180d_bytes;
    let max_single_file_bytes = comp.max_single_file_bytes;

    let total_bytes = (size_bytes.max(1)) as f64;
    let size_mb = size_bytes as f64 / 1_048_576.0;
    let files = file_count as f64;

    let days_stale = if latest_mtime > 0 && now_unix > latest_mtime {
        ((now_unix - latest_mtime) as f64) / 86_400.0
    } else {
        0.0
    };

    x[0] = (((size_mb + 1.0).ln() / 10.0) as f32).clamp(0.0, 1.5);
    x[1] = (((files + 1.0).ln() / 12.0) as f32).clamp(0.0, 1.5);
    x[2] = (((files / size_mb.max(0.1)).ln_1p() / 8.0) as f32).clamp(0.0, 1.5);
    x[3] = ((days_stale / 365.0) as f32).clamp(0.0, 2.0);
    x[4] = ((stale_90d_bytes as f64 / total_bytes) as f32).clamp(0.0, 1.0);
    x[5] = ((stale_180d_bytes as f64 / total_bytes) as f32).clamp(0.0, 1.0);

    let bucket_sum: u64 = bucket_bytes.iter().sum();
    let denom = (bucket_sum.max(1)) as f64;

    x[6] = ((bucket_bytes[EXT_BUCKET_BUILD] as f64 / denom) as f32).clamp(0.0, 1.0);
    x[7] = ((bucket_bytes[EXT_BUCKET_CACHE_LOG] as f64 / denom) as f32).clamp(0.0, 1.0);
    x[8] = ((bucket_bytes[EXT_BUCKET_ARCHIVE] as f64 / denom) as f32).clamp(0.0, 1.0);
    x[9] = ((bucket_bytes[EXT_BUCKET_SOURCE] as f64 / denom) as f32).clamp(0.0, 1.0);
    x[10] = ((bucket_bytes[EXT_BUCKET_DOCUMENT] as f64 / denom) as f32).clamp(0.0, 1.0);
    x[11] = ((bucket_bytes[EXT_BUCKET_MEDIA] as f64 / denom) as f32).clamp(0.0, 1.0);
    x[12] = ((bucket_bytes[EXT_BUCKET_WEIGHTS_DB] as f64 / denom) as f32).clamp(0.0, 1.0);
    x[13] = ((max_single_file_bytes as f64 / total_bytes) as f32).clamp(0.0, 1.0);

    let mut entropy = 0.0f64;
    if bucket_sum > 0 {
        for &bv in bucket_bytes {
            if bv > 0 {
                let p = bv as f64 / denom;
                entropy -= p * p.ln();
            }
        }
        entropy /= (8.0f64).ln();
    }
    x[14] = (entropy as f32).clamp(0.0, 1.0);

    // Never truncate a name inside a multibyte UTF-8 character.
    let lower = name.to_ascii_lowercase();
    x[15] = f32::from(name.starts_with('.') && lower != ".git");
    let catalog_cache = path_ctx_flags & (PATH_CTX_LOGS | PATH_CTX_CACHES) == 0
        && matches!(
            crate::rules::catalog::location_tier(std::path::Path::new(&node.path)),
            Some("safe" | "recreate_cost")
        );
    x[16] = f32::from(path_ctx_flags & PATH_CTX_CACHES != 0 || catalog_cache);
    x[17] = if (path_ctx_flags & PATH_CTX_LOGS) != 0 {
        1.0
    } else {
        0.0
    };
    x[18] = if (path_ctx_flags & PATH_CTX_DOWNLOADS_TRASH) != 0 {
        1.0
    } else {
        0.0
    };

    x[19] = f32::from(path_ctx_flags & PATH_CTX_PRECIOUS_ROOT != 0);
    x[20] = f32::from(comp.parent_project.has_manifest());
    x[21] = f32::from(comp.has_project_manifest);
    x[22] = f32::from(comp.has_git_repo);
    x[23] = f32::from(node.is_dir && is_known_artifact_dirname(&lower));
    x[24] = f32::from(comp.evidence & evidence::BACKUP != 0);
    x[25] = f32::from(comp.evidence & evidence::OBJECT != 0);
    x[26] = f32::from(comp.evidence & evidence::DATABASE != 0);
    x[27] = f32::from(comp.evidence & evidence::MODEL != 0);
    x[28] = f32::from(node.is_dir && comp.parent_project.matches(name));
    x[29] = f32::from(node.is_dir && comp.parent_project.locked(name));
    x[30] = f32::from(node.is_dir && matches!(lower.as_str(), "dist" | "build" | "out"));
    x[31] = f32::from(node.is_dir);

    extract_hash_ngrams(name, &mut x[DENSE_DIM..]);
    x
}

pub fn is_known_artifact_dirname(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "target"
            | ".build"
            | "node_modules"
            | "deriveddata"
            | ".next"
            | ".nuxt"
            | ".turbo"
            | ".parcel-cache"
            | ".svelte-kit"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".pytest_cache"
            | ".mypy_cache"
            | ".ruff_cache"
            | "pods"
            | ".gradle"
            | "dist"
            | "build"
            | "cmake-build-debug"
            | "cmake-build-release"
            | "zig-cache"
            | ".zig-cache"
            | "bazel-bin"
            | "bazel-out"
            | "caches"
            | "cache"
            | ".cache"
            | "logs"
            | "tmp"
            | "temp"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_scope_covers_every_automatic_location_without_touching_the_rest_of_the_disk() {
        use crate::rules::catalog::BUILTIN_CACHE_RULES;
        for rule in BUILTIN_CACHE_RULES
            .iter()
            .filter(|rule| rule.safety_tier != "review")
        {
            let sample = format!("/sample/{}/nested/a", rule.relative_path);
            assert!(inspect_origin(compute_root_path_ctx_flags(&sample)), "{sample}");
        }
        for name in [
            "target",
            "node_modules",
            ".venv",
            "venv",
            ".build",
            ".next",
            ".cache",
            "__pycache__",
        ] {
            let sample = format!("/projects/demo/{name}/deep");
            assert!(inspect_origin(compute_root_path_ctx_flags(&sample)), "{sample}");
        }
        for sample in [
            "/",
            "/Volumes/example/movies/2026",
            "/sample/target-backup",
            "/projects/demo/src",
        ] {
            assert!(!inspect_origin(compute_root_path_ctx_flags(sample)), "{sample}");
        }
    }
}
