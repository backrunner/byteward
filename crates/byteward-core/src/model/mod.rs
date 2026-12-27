pub mod features;
pub mod weights;

use crate::scanner::arena::DiskNode;
use features::{extract_node_features, INPUT_DIM};
use serde::Serialize;
use std::time::Instant;
use weights::{CompiledWeights, ModelWeights, FUSED_OUT_DIM, HIDDEN_DIM_CONST, NUM_CLASSES_CONST};

const EMBEDDED_WEIGHTS_JSON: &str = include_str!("../../models/decision_model_v1.json");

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
    /// Probability-calibrated uselessness / reclaim score in [0.0, 1.0]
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
    /// Human-readable explainable reasons derived from top active features
    pub reasons: Vec<String>,
    /// Per-class probabilities [cache, artifact, archive, valuable]
    pub class_probabilities: [f32; 4],
}

impl DecisionVerdict {
    pub fn neutral_grouped() -> Self {
        Self {
            reclaim_score: 0.15,
            confidence: 0.80,
            predicted_class: "valuable_data".to_string(),
            badge_label: "零散聚合项".to_string(),
            recommended_action: "keep".to_string(),
            safety_tier: "review".to_string(),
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
            reasons: vec!["后台工作线程正按优先级渐进扫描剩余磁盘块".to_string()],
            class_probabilities: [0.0, 0.0, 0.0, 1.0],
        }
    }

    pub fn hard_protected() -> Self {
        Self {
            reclaim_score: 0.0,
            confidence: 1.0,
            predicted_class: "valuable_data".to_string(),
            badge_label: "系统受保护".to_string(),
            recommended_action: "keep".to_string(),
            safety_tier: "protected".to_string(),
            reasons: vec!["位于 macOS 系统核心目录或密钥凭证保护区，禁止清理".to_string()],
            class_probabilities: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

/// Lock-free 32-bit memoized verdict stored in `AtomicU32` on each `LiveNode` (`0` = not yet evaluated).
/// Layout: bit 31 = valid(1), bits 16..30 = reclaim_score (0..10000), bits 8..15 = confidence (0..255),
/// bits 4..7 = pred_idx (0..3, or 4 = hard_protected).
pub struct CompactVerdict;

impl CompactVerdict {
    #[inline]
    pub fn pack(reclaim_score: f32, confidence: f32, pred_idx: u8, is_hard_protected: bool) -> u32 {
        let code: u32 = if is_hard_protected { 4 } else { (pred_idx & 3) as u32 };
        let sc = ((reclaim_score.clamp(0.0, 1.0) * 10_000.0).round() as u32).min(10_000);
        let cf = ((confidence.clamp(0.0, 1.0) * 255.0).round() as u32).min(255);
        0x8000_0000 | (sc << 16) | (cf << 8) | code
    }

    #[inline]
    pub fn unpack(bits: u32) -> Option<(f32, f32, u8, bool)> {
        if (bits & 0x8000_0000) == 0 {
            return None;
        }
        let sc = ((bits >> 16) & 0x7FFF) as f32 / 10_000.0;
        let cf = ((bits >> 8) & 0xFF) as f32 / 255.0;
        let code = (bits & 0xF) as u8;
        if code == 4 {
            Some((0.0, 1.0, 3, true))
        } else {
            Some((sc, cf, code & 3, false))
        }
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
            .expect("Embedded decision_model_v1.json must be valid");
        Self {
            compiled: CompiledWeights::from_raw(raw),
        }
    }

    pub fn evaluate_node(&self, node: &DiskNode) -> DecisionVerdict {
        if is_hard_protected_path(&node.path, &node.name) {
            return DecisionVerdict::hard_protected();
        }
        let x = extract_node_features(node);
        let probs = self.infer_probabilities(&x);
        self.verdict_from_features_and_probs(&x, probs, &node.name)
    }

    pub fn verdict_from_features_and_probs(
        &self,
        x: &[f32; INPUT_DIM],
        mut probs: [f32; 4],
        node_name: &str,
    ) -> DecisionVerdict {
        let is_project_root = (x[21] > 0.5 || x[22] > 0.5) && x[23] < 0.5;
        let is_precious_content_subdir =
            x[23] < 0.5 && x[16] < 0.5 && x[17] < 0.5 && (x[9] + x[10] + x[11]) >= 0.30;
        if is_project_root || is_precious_content_subdir {
            probs = [
                probs[0] * 0.03,
                probs[1] * 0.05,
                probs[2] * 0.10,
                probs[3] + 0.92,
            ];
            normalize_probs(&mut probs);
        }

        let (pred_idx, &confidence) = probs
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
            .unwrap_or((3, &1.0));

        let raw_reclaim = (probs[0] * 1.00 + probs[1] * 0.88 + probs[2] * 0.68).clamp(0.0, 1.0);
        let (predicted_class, badge_label, action, safety_tier) = class_metadata(pred_idx);
        let reasons = explain_prediction(x, pred_idx, node_name);

        DecisionVerdict {
            reclaim_score: raw_reclaim,
            confidence,
            predicted_class: predicted_class.to_string(),
            badge_label: badge_label.to_string(),
            recommended_action: action.to_string(),
            safety_tier: safety_tier.to_string(),
            reasons,
            class_probabilities: probs,
        }
    }

    pub fn verdict_from_cached(
        &self,
        reclaim_score: f32,
        confidence: f32,
        pred_idx: u8,
        is_hard_protected: bool,
        x: &[f32; INPUT_DIM],
        node_name: &str,
    ) -> DecisionVerdict {
        if is_hard_protected {
            return DecisionVerdict::hard_protected();
        }
        let idx = (pred_idx & 3) as usize;
        let (predicted_class, badge_label, action, safety_tier) = class_metadata(idx);
        let mut probs = [0.0f32; 4];
        probs[idx] = confidence;
        let rem = (1.0 - confidence).max(0.0) / 3.0;
        for (i, p) in probs.iter_mut().enumerate() {
            if i != idx {
                *p = rem;
            }
        }
        DecisionVerdict {
            reclaim_score,
            confidence,
            predicted_class: predicted_class.to_string(),
            badge_label: badge_label.to_string(),
            recommended_action: action.to_string(),
            safety_tier: safety_tier.to_string(),
            reasons: explain_prediction(x, idx, node_name),
            class_probabilities: probs,
        }
    }

    /// Single-node unbranched ARM64 NEON SIMD inference (22 x float32x4_t FMA per row).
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
        for r in 0..rem {
            let p = self.infer_probabilities(&batch_x[r]);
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
            architecture: format!("{} [Accelerate AMX + NEON]", self.compiled.architecture),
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

#[inline]
pub fn class_metadata(pred_idx: usize) -> (&'static str, &'static str, &'static str, &'static str) {
    match pred_idx {
        0 => (
            "ephemeral_cache",
            "建议清理 · 缓存残留",
            "safe_clean",
            "safe",
        ),
        1 => (
            "reproducible_artifact",
            "可清理 · 构建/依赖产物",
            "rebuildable_clean",
            "recreate_cost",
        ),
        2 => (
            "stale_archive",
            "建议核查 · 陈旧归档",
            "review",
            "review",
        ),
        _ => ("valuable_data", "建议保留 · 活跃数据", "keep", "protected"),
    }
}

fn normalize_probs(probs: &mut [f32; 4]) {
    let s: f32 = probs.iter().sum();
    if s > 0.0 {
        let inv = 1.0 / s;
        for p in probs.iter_mut() {
            *p *= inv;
        }
    }
}

pub fn explain_prediction(x: &[f32; INPUT_DIM], pred_idx: usize, node_name: &str) -> Vec<String> {
    let mut reasons = Vec::with_capacity(3);
    let days = (x[3] * 365.0).round() as u32;

    match pred_idx {
        0 => {
            if x[16] > 0.5 {
                reasons.push("位于系统或应用缓存目录 (Caches / .cache)，删除后应用按需自动重建".to_string());
            } else if x[17] > 0.5 {
                reasons.push("属于运行日志或崩溃诊断记录目录，不影响程序功能".to_string());
            }
            if x[7] >= 0.30 {
                reasons.push(format!("临时与缓存日志类文件体积占比达 {:.0}%", x[7] * 100.0));
            }
            if days >= 30 {
                reasons.push(format!("最近一次文件修改距今已 {} 天", days));
            }
            if reasons.is_empty() {
                reasons.push(format!("目录命名「{}」与文件密度特征高度符合临时缓存模式", node_name));
            }
        }
        1 => {
            if x[20] > 0.5 {
                reasons.push("父目录包含工程清单 (如 Cargo.toml / package.json)，属于项目派生目录".to_string());
            }
            if x[6] >= 0.25 {
                reasons.push(format!("编译中间产物与二进制库占比 {:.0}%，可通过构建命令完整恢复", x[6] * 100.0));
            } else if x[23] > 0.5 {
                reasons.push(format!("标准工程构建或依赖目录「{}」，不含独立 Git 历史", node_name));
            }
            if days >= 14 {
                reasons.push(format!("该项目构建产物已闲置 {} 天未更新", days));
            }
        }
        2 => {
            if x[8] >= 0.50 {
                reasons.push(format!("安装包或压缩归档 (.dmg/.pkg/.zip) 占比 {:.0}%，安装完成后通常可移除", x[8] * 100.0));
            } else if x[12] >= 0.50 {
                reasons.push(format!("包含大型模型权重或本地数据文件 (占比 {:.0}%)，建议确认仍在使用", x[12] * 100.0));
            }
            if x[18] > 0.5 {
                reasons.push("位于下载或废纸篓暂存区域".to_string());
            }
            if days >= 30 {
                reasons.push(format!("已陈旧留存 {} 天，超过 90 天未动数据占比 {:.0}%", days, x[4] * 100.0));
            }
            if reasons.is_empty() {
                reasons.push("大体积低频访问归档项，建议人工核查后移至废纸篓".to_string());
            }
        }
        _ => {
            if x[22] > 0.5 || x[21] > 0.5 {
                reasons.push("包含 Git 版本库或活跃工程清单，请展开子目录仅清理构建产物".to_string());
            }
            if x[9] >= 0.25 {
                reasons.push(format!("包含 {:.0}% 源代码与配置文件", x[9] * 100.0));
            }
            if x[10] >= 0.20 || x[11] >= 0.20 {
                reasons.push("包含个人文档或多媒体创作资产".to_string());
            }
            if reasons.is_empty() {
                reasons.push("包含用户常规应用数据或活跃文件，建议保留".to_string());
            }
        }
    }

    reasons
}

pub fn is_hard_protected_path(path: &str, name: &str) -> bool {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" || trimmed == "/Users" || trimmed == "/Applications" {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    let lower_name = name.to_ascii_lowercase();

    if lower.starts_with("/system")
        || lower.starts_with("/usr")
        || lower.starts_with("/bin")
        || lower.starts_with("/sbin")
        || lower.starts_with("/library/apple")
        || lower.starts_with("/private/etc")
        || lower.contains("/.ssh")
        || lower.contains("/.gnupg")
        || lower.contains("/library/keychains")
        || lower.contains("/library/passwords")
        || lower.contains("/mobile documents/com~apple~clouddocs")
        || lower_name == ".git"
        || lower_name == ".ssh"
        || lower_name == "keychains"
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
        {
            return true;
        }
    }

    false
}
