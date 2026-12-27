use serde::Deserialize;

pub const INPUT_DIM_CONST: usize = 88;
pub const HIDDEN_DIM_CONST: usize = 24;
pub const NUM_CLASSES_CONST: usize = 4;
pub const FUSED_OUT_DIM: usize = HIDDEN_DIM_CONST + NUM_CLASSES_CONST; // 28

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum GbdtNode {
    Split {
        feature: usize,
        threshold: f32,
        left: Box<GbdtNode>,
        right: Box<GbdtNode>,
    },
    Leaf {
        leaf: f32,
    },
}

#[derive(Clone, Debug, Deserialize)]
pub struct ModelWeights {
    pub model_id: String,
    pub architecture: String,
    pub dense_dim: usize,
    pub hash_dim: usize,
    pub hidden_dim: usize,
    pub num_classes: usize,
    pub validation_accuracy: f32,
    pub gbdt_learning_rate: f32,
    pub class_names: Vec<String>,
    pub w_lin: Vec<Vec<f32>>,
    pub b_lin: Vec<f32>,
    pub w1: Vec<Vec<f32>>,
    pub b1: Vec<f32>,
    pub w2: Vec<Vec<f32>>,
    pub gbdt_trees: Vec<Vec<GbdtNode>>,
}

/// Cache-line friendly 8-byte flat GBDT node (8 nodes per 64-byte L1 cache line, zero heap pointers).
/// If `feature == u16::MAX`, this node is a Leaf and `threshold_or_val` holds `lr * leaf`.
/// Otherwise, left child is implicitly at `idx + 1`, and right child is at `right_idx`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FlatGbdtNode {
    pub feature: u16,
    pub right_idx: u16,
    pub threshold_or_val: f32,
}

/// 64-byte cache-line aligned fused matrix [28 x 88] combining W1 (24x88) and W_lin (4x88)
/// for single-pass Apple Silicon AMX (`Accelerate` `cblas_sgemm`) and ARM64 NEON FMA evaluation.
#[repr(C, align(64))]
#[derive(Clone)]
pub struct AlignedFusedMatrix {
    pub rows: [[f32; INPUT_DIM_CONST]; FUSED_OUT_DIM],
}

#[repr(C, align(64))]
#[derive(Clone)]
pub struct CompiledWeights {
    pub fused_w: AlignedFusedMatrix,
    pub b1: [f32; HIDDEN_DIM_CONST],
    pub b_lin: [f32; NUM_CLASSES_CONST],
    pub w2: [[f32; HIDDEN_DIM_CONST]; NUM_CLASSES_CONST],
    pub model_id: String,
    pub architecture: String,
    pub validation_accuracy: f32,
    pub flat_gbdt: Vec<FlatGbdtNode>,
    pub tree_roots: [Vec<u16>; NUM_CLASSES_CONST],
}

impl CompiledWeights {
    pub fn from_raw(raw: ModelWeights) -> Self {
        let mut fused_w = AlignedFusedMatrix {
            rows: [[0.0f32; INPUT_DIM_CONST]; FUSED_OUT_DIM],
        };
        let mut b1 = [0.0f32; HIDDEN_DIM_CONST];
        let mut b_lin = [0.0f32; NUM_CLASSES_CONST];
        let mut w2 = [[0.0f32; HIDDEN_DIM_CONST]; NUM_CLASSES_CONST];

        let h_lim = raw.hidden_dim.min(HIDDEN_DIM_CONST);
        for j in 0..h_lim {
            b1[j] = raw.b1.get(j).copied().unwrap_or(0.0);
            if let Some(r) = raw.w1.get(j) {
                let k_lim = r.len().min(INPUT_DIM_CONST);
                fused_w.rows[j][..k_lim].copy_from_slice(&r[..k_lim]);
            }
        }

        let c_lim = raw.num_classes.min(NUM_CLASSES_CONST);
        for c in 0..c_lim {
            b_lin[c] = raw.b_lin.get(c).copied().unwrap_or(0.0);
            if let Some(rlin) = raw.w_lin.get(c) {
                let k_lim = rlin.len().min(INPUT_DIM_CONST);
                fused_w.rows[HIDDEN_DIM_CONST + c][..k_lim].copy_from_slice(&rlin[..k_lim]);
            }
            if let Some(rw2) = raw.w2.get(c) {
                let j_lim = rw2.len().min(HIDDEN_DIM_CONST);
                w2[c][..j_lim].copy_from_slice(&rw2[..j_lim]);
            }
        }

        let mut flat_gbdt = Vec::with_capacity(256);
        let mut tree_roots: [Vec<u16>; NUM_CLASSES_CONST] = Default::default();
        let lr = raw.gbdt_learning_rate;

        fn flatten_tree(node: &GbdtNode, lr: f32, out: &mut Vec<FlatGbdtNode>) -> u16 {
            let idx = out.len() as u16;
            match node {
                GbdtNode::Leaf { leaf } => {
                    out.push(FlatGbdtNode {
                        feature: u16::MAX,
                        right_idx: 0,
                        threshold_or_val: (*leaf) * lr,
                    });
                }
                GbdtNode::Split {
                    feature,
                    threshold,
                    left,
                    right,
                } => {
                    out.push(FlatGbdtNode {
                        feature: *feature as u16,
                        right_idx: 0,
                        threshold_or_val: *threshold,
                    });
                    let _left_idx = flatten_tree(left, lr, out);
                    let right_idx = flatten_tree(right, lr, out);
                    out[idx as usize].right_idx = right_idx;
                }
            }
            idx
        }

        for c in 0..c_lim {
            if let Some(trees) = raw.gbdt_trees.get(c) {
                for t in trees {
                    let root_idx = flatten_tree(t, lr, &mut flat_gbdt);
                    tree_roots[c].push(root_idx);
                }
            }
        }

        Self {
            fused_w,
            b1,
            b_lin,
            w2,
            model_id: raw.model_id,
            architecture: raw.architecture,
            validation_accuracy: raw.validation_accuracy,
            flat_gbdt,
            tree_roots,
        }
    }

    #[inline(always)]
    pub fn eval_class_trees(&self, class_idx: usize, x: &[f32; INPUT_DIM_CONST]) -> f32 {
        let nodes = self.flat_gbdt.as_slice();
        let mut acc = 0.0f32;
        for &root in &self.tree_roots[class_idx] {
            let mut cur = root as usize;
            loop {
                // SAFETY: tree indices were validated during deterministic construction
                let n = unsafe { *nodes.get_unchecked(cur) };
                if n.feature == u16::MAX {
                    acc += n.threshold_or_val;
                    break;
                }
                let feat_val = x.get(n.feature as usize).copied().unwrap_or(0.0);
                if feat_val <= n.threshold_or_val {
                    cur += 1;
                } else {
                    cur = n.right_idx as usize;
                }
            }
        }
        acc
    }
}
