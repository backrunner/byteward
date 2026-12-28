pub mod features;
pub mod policy;
pub mod weights;

use crate::scanner::{arena::DiskNode, evidence};
use features::INPUT_DIM;
use serde::Serialize;
use std::time::Instant;
use weights::{CompiledWeights, ModelWeights, FUSED_OUT_DIM, HIDDEN_DIM_CONST, NUM_CLASSES_CONST};

const EMBEDDED_WEIGHTS_JSON: &str = include_str!("../../models/decision_model_v2.json");
const CLASS_NAMES: [&str; 4] = [
    "ephemeral_cache",
    "reproducible_artifact",
    "stale_archive",
    "valuable_data",
];

// Apple Accelerate.framework BLAS interface (dispatches directly to Apple Silicon AMX matrix hardware)
const CBLAS_ROW_MAJOR: i32 = 101;
const CBLAS_NO_TRANS: i32 = 111;
const CBLAS_TRANS: i32 = 112;

#[link(name = "Accelerate", kind = "framework")]
extern "C" {
    fn cblas_sgemm(
        order: i32,
        trans_a: i32,
        trans_b: i32,
        m: i32,
        n: i32,
        k: i32,
        alpha: f32,
        a: *const f32,
        lda: i32,
        b: *const f32,
        ldb: i32,
        beta: f32,
        c: *mut f32,
        ldc: i32,
    );
}

#[derive(Clone, Debug, Serialize)]
pub struct DecisionVerdict {
    /// Priority among eligible items only. Not a probability of safe deletion.
    pub reclaim_score: f32,
    /// Confidence in predicted class [0.0, 1.0]
    pub confidence: f32,
    /// Predicted class slug: "ephemeral_cache", "reproducible_artifact", "stale_archive", "valuable_data"
    pub predicted_class: String,
    /// Localized concise label for UI badge
    pub badge_label: String,
    /// Recommended action: "safe_clean", "rebuildable_clean", "review", "keep"
    pub recommended_action: String,
    /// Safety tier: "safe", "recreate_cost", "review", "protected"
    pub safety_tier: String,
    /// A non-overridable path or credential restriction, separate from ordinary abstentions.
    pub hard_protected: bool,
    /// Human-readable explainable reasons derived from top active features
    pub reasons: Vec<String>,
    /// Per-class probabilities [cache, artifact, archive, valuable]
    pub class_probabilities: [f32; 4],
    /// Opaque metadata stamp paired with the assessed selection, never an input feature.
    pub change_token: u64,
    pub recovery: policy::Recovery,
}

impl DecisionVerdict {
    pub fn neutral_grouped() -> Self {
        Self {
            reclaim_score: 0.0,
            confidence: 0.80,
            predicted_class: "valuable_data".to_string(),
            badge_label: "零散聚合项".to_string(),
            recommended_action: "keep".to_string(),
            safety_tier: "review".to_string(),
            hard_protected: false,
            change_token: 0,
            recovery: policy::Recovery::None,
            reasons: vec!["包含多个较小文件或子项的聚合视图".to_string()],
            class_probabilities: [0.05, 0.05, 0.10, 0.80],
        }
    }

    pub fn unscanned_placeholder() -> Self {
        Self {
            reclaim_score: 0.0,
            confidence: 1.0,
            predicted_class: "valuable_data".to_string(),
            badge_label: "正在渐进扫描".to_string(),
            recommended_action: "keep".to_string(),
            safety_tier: "protected".to_string(),
            hard_protected: false,
            change_token: 0,
            recovery: policy::Recovery::None,
            reasons: vec!["后台工作线程正按优先级渐进扫描剩余磁盘块".to_string()],
            class_probabilities: [0.0, 0.0, 0.0, 1.0],
        }
    }

    /// Scored builds with matching source participate in ordinary selection.
    /// An install receipt alone never opts a dependency into a batch.
    pub fn bulk_selectable(&self, threshold: f32) -> bool {
        matches!(
            self.recovery,
            policy::Recovery::None | policy::Recovery::ProjectBuild
        ) && self.recommended(threshold)
    }

    pub fn recommended(&self, threshold: f32) -> bool {
        matches!(
            self.recommended_action.as_str(),
            "safe_clean" | "rebuildable_clean"
        ) && self.reclaim_score >= threshold
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelBenchmarkReport {
    pub model_id: String,
    pub architecture: String,
    pub validation_accuracy: f32,
    pub parameter_footprint_bytes: usize,
    pub iterations: u32,
    pub total_elapsed_us: u64,
    pub avg_latency_us: f64,
    pub throughput_dirs_per_sec: f64,
}

pub struct TinyDecisionModel {
    pub compiled: CompiledWeights,
}

impl TinyDecisionModel {
    pub fn load_embedded() -> Self {
        let raw: ModelWeights = serde_json::from_str(EMBEDDED_WEIGHTS_JSON)
            .expect("Embedded decision_model_v2.json must be valid");
        Self {
            compiled: CompiledWeights::from_raw(raw),
        }
    }

    pub fn evaluate_node(&self, node: &DiskNode) -> DecisionVerdict {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let x = features::extract_at(node, now);
        self.verdict(node, &x, self.infer_probabilities(&x), now)
    }

    pub fn verdict(
        &self,
        node: &DiskNode,
        x: &[f32; INPUT_DIM],
        probs: [f32; 4],
        now: i64,
    ) -> DecisionVerdict {
        policy::assess(node, x, now).verdict(probs, node.selection_token(now))
    }

    /// Single-node unbranched ARM64 NEON SIMD inference (24 x float32x4_t FMA per row).
    #[inline]
    pub fn infer_probabilities(&self, x: &[f32; INPUT_DIM]) -> [f32; 4] {
        let cw = &self.compiled;
        let mut fused_out = [0.0f32; FUSED_OUT_DIM];

        #[cfg(target_arch = "aarch64")]
        unsafe {
            use std::arch::aarch64::*;
            let x_ptr = x.as_ptr();
            for r in 0..FUSED_OUT_DIM {
                let row_ptr = cw.fused_w.rows[r].as_ptr();
                let mut acc0 = vdupq_n_f32(0.0);
                let mut acc1 = vdupq_n_f32(0.0);
                let mut k = 0usize;
                while k + 8 <= INPUT_DIM {
                    let vx0 = vld1q_f32(x_ptr.add(k));
                    let vw0 = vld1q_f32(row_ptr.add(k));
                    acc0 = vfmaq_f32(acc0, vw0, vx0);

                    let vx1 = vld1q_f32(x_ptr.add(k + 4));
                    let vw1 = vld1q_f32(row_ptr.add(k + 4));
                    acc1 = vfmaq_f32(acc1, vw1, vx1);
                    k += 8;
                }
                let sum = vaddvq_f32(vaddq_f32(acc0, acc1));
                fused_out[r] = sum;
            }
        }

        #[cfg(not(target_arch = "aarch64"))]
        {
            for r in 0..FUSED_OUT_DIM {
                let row = &cw.fused_w.rows[r];
                let mut sum = 0.0f32;
                for k in 0..INPUT_DIM {
                    sum += row[k] * x[k];
                }
                fused_out[r] = sum;
            }
        }

        let mut hidden = [0.0f32; HIDDEN_DIM_CONST];
        for j in 0..HIDDEN_DIM_CONST {
            let v = fused_out[j] + cw.b1[j];
            hidden[j] = if v > 0.0 { v } else { 0.0 };
        }

        let mut logits = [0.0f32; NUM_CLASSES_CONST];
        for c in 0..NUM_CLASSES_CONST {
            let mut s = fused_out[HIDDEN_DIM_CONST + c] + cw.b_lin[c];
            let rw2 = &cw.w2[c];
            for j in 0..HIDDEN_DIM_CONST {
                s += rw2[j] * hidden[j];
            }
            s += cw.eval_class_trees(c, x);
            logits[c] = s;
        }

        softmax4(logits)
    }

    /// Hardware-accelerated batch inference via macOS `Accelerate.framework` (`cblas_sgemm` on Apple AMX).
    pub fn infer_probabilities_batch(&self, batch_x: &[[f32; INPUT_DIM]], out_probs: &mut [[f32; 4]]) {
        let n = batch_x.len().min(out_probs.len());
        if n == 0 {
            return;
        }
        if n < 4 {
            for i in 0..n {
                out_probs[i] = self.infer_probabilities(&batch_x[i]);
            }
            return;
        }

        let cw = &self.compiled;
        let mut gemm_out = vec![0.0f32; n * FUSED_OUT_DIM];
        unsafe {
            cblas_sgemm(
                CBLAS_ROW_MAJOR,
                CBLAS_NO_TRANS,
                CBLAS_TRANS,
                n as i32,
                FUSED_OUT_DIM as i32,
                INPUT_DIM as i32,
                1.0,
                batch_x.as_ptr() as *const f32,
                INPUT_DIM as i32,
                cw.fused_w.rows.as_ptr() as *const f32,
                INPUT_DIM as i32,
                0.0,
                gemm_out.as_mut_ptr(),
                FUSED_OUT_DIM as i32,
            );
        }

        for i in 0..n {
            let row_out = &gemm_out[i * FUSED_OUT_DIM..(i + 1) * FUSED_OUT_DIM];
            let mut hidden = [0.0f32; HIDDEN_DIM_CONST];
            for j in 0..HIDDEN_DIM_CONST {
                let v = row_out[j] + cw.b1[j];
                hidden[j] = if v > 0.0 { v } else { 0.0 };
            }

            let mut logits = [0.0f32; NUM_CLASSES_CONST];
            let x_ref = &batch_x[i];
            for c in 0..NUM_CLASSES_CONST {
                let mut s = row_out[HIDDEN_DIM_CONST + c] + cw.b_lin[c];
                let rw2 = &cw.w2[c];
                for j in 0..HIDDEN_DIM_CONST {
                    s += rw2[j] * hidden[j];
                }
                s += cw.eval_class_trees(c, x_ref);
                logits[c] = s;
            }
            out_probs[i] = softmax4(logits);
        }
    }

    pub fn benchmark(&self, iterations: u32) -> ModelBenchmarkReport {
        let iters = iterations.clamp(128, 500_000);
        const BATCH: usize = 128;
        let mut batch_x = [[0.12f32; INPUT_DIM]; BATCH];
        for (b, row) in batch_x.iter_mut().enumerate() {
            row[3] = ((b & 63) as f32) * 0.015;
            row[6] = 0.84;
            row[20] = 1.0;
            row[23] = 1.0;
        }
        let mut batch_out = [[0.0f32; 4]; BATCH];

        let start = Instant::now();
        let mut sink = 0.0f32;
        let full_batches = (iters as usize) / BATCH;
        let rem = (iters as usize) % BATCH;
        for step in 0..full_batches {
            batch_x[step & (BATCH - 1)][3] = ((step & 63) as f32) * 0.012;
            self.infer_probabilities_batch(&batch_x, &mut batch_out);
            sink += batch_out[0][0];
        }
        for x in batch_x.iter().take(rem) {
            let p = self.infer_probabilities(x);
            sink += p[0];
        }
        std::hint::black_box(sink);

        let elapsed_ns = start.elapsed().as_nanos() as u64;
        let elapsed_us = (elapsed_ns / 1000).max(1);
        let avg_us = (elapsed_ns as f64 / 1000.0) / (iters as f64);
        let throughput = if elapsed_ns > 0 {
            (iters as f64) / ((elapsed_ns as f64) / 1_000_000_000.0)
        } else {
            0.0
        };

        ModelBenchmarkReport {
            model_id: self.compiled.model_id.clone(),
            architecture: self.compiled.architecture.clone(),
            validation_accuracy: self.compiled.validation_accuracy,
            parameter_footprint_bytes: EMBEDDED_WEIGHTS_JSON.len(),
            iterations: iters,
            total_elapsed_us: elapsed_us,
            avg_latency_us: avg_us,
            throughput_dirs_per_sec: throughput,
        }
    }
}

#[inline(always)]
fn softmax4(logits: [f32; 4]) -> [f32; 4] {
    let max_l = logits[0].max(logits[1]).max(logits[2]).max(logits[3]);
    let e0 = (logits[0] - max_l).exp();
    let e1 = (logits[1] - max_l).exp();
    let e2 = (logits[2] - max_l).exp();
    let e3 = (logits[3] - max_l).exp();
    let sum = e0 + e1 + e2 + e3;
    if sum > 0.0 {
        let inv = 1.0 / sum;
        [e0 * inv, e1 * inv, e2 * inv, e3 * inv]
    } else {
        [0.25, 0.25, 0.25, 0.25]
    }
}

pub fn is_hard_protected_path(path: &str, name: &str) -> bool {
    let ancestors = evidence::ancestor_signals(std::path::Path::new(path));
    protected_with_evidence(path, name, ancestors)
}

// Assessment already has the path context and subtree evidence. Preflight
// and copy comparison must also reject a path below a credential directory.
fn protected_with_evidence(path: &str, name: &str, flags: u32) -> bool {
    if flags & evidence::PRIVATE != 0 {
        return true;
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" || trimmed == "/Users" || trimmed == "/Applications" {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    let lower_name = name.to_ascii_lowercase();

    if ["/system", "/usr", "/bin", "/sbin", "/library", "/private/etc"]
        .iter()
        .any(|root| std::path::Path::new(&lower).starts_with(root))
        || lower.split('/').any(|part| {
            matches!(
                part,
                ".." | ".aws"
                    | ".kube"
                    | ".ssh"
                    | ".gnupg"
                    | ".git"
                    | "keychains"
                    | "passwords"
                    | "com~apple~clouddocs"
            )
        })
        || lower_name == ".git"
        || evidence::classify(name).1 & evidence::PRIVATE != 0
    {
        return true;
    }

    if let Ok(home) = std::env::var("HOME") {
        let h = home.trim_end_matches('/').to_ascii_lowercase();
        if lower == h
            || lower == format!("{}/desktop", h)
            || lower == format!("{}/documents", h)
            || lower == format!("{}/downloads", h)
            || lower == format!("{}/pictures", h)
            || lower == format!("{}/movies", h)
            || lower == format!("{}/music", h)
            || lower == format!("{}/library", h)
            || lower == format!("{}/.cache", h)
        {
            return true;
        }
    }

    false
}
