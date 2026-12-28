use serde::Deserialize;

pub const INPUT_DIM_CONST: usize = super::features::INPUT_DIM;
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

/// 64-byte cache-line aligned fused matrix [28 x 96] combining W1 and W_lin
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
        assert_eq!(raw.dense_dim, super::features::DENSE_DIM);
        assert_eq!(raw.hash_dim, super::features::HASH_DIM);
        assert_eq!(raw.hidden_dim, HIDDEN_DIM_CONST);
        assert_eq!(raw.num_classes, NUM_CLASSES_CONST);
        assert_eq!(raw.class_names, super::CLASS_NAMES);
        assert_eq!(raw.gbdt_trees.len(), NUM_CLASSES_CONST);
        assert_eq!(raw.w1.len(), HIDDEN_DIM_CONST);
        assert_eq!(raw.w_lin.len(), NUM_CLASSES_CONST);
        assert_eq!(raw.w2.len(), NUM_CLASSES_CONST);
        assert!(raw.gbdt_trees.iter().all(|trees| trees.len() == 12));
        let mut fused_w = AlignedFusedMatrix {
            rows: [[0.0f32; INPUT_DIM_CONST]; FUSED_OUT_DIM],
        };
        for (dst, src) in fused_w.rows.iter_mut().zip(raw.w1.iter().chain(&raw.w_lin)) {
            dst.copy_from_slice(src);
        }
        let b1 = raw.b1.try_into().expect("invalid hidden bias dimensions");
        let b_lin = raw.b_lin.try_into().expect("invalid output bias dimensions");
        let mut w2 = [[0.0f32; HIDDEN_DIM_CONST]; NUM_CLASSES_CONST];
        for (dst, src) in w2.iter_mut().zip(&raw.w2) {
            dst.copy_from_slice(src);
        }

        let mut flat_gbdt = Vec::with_capacity(256);
        let mut tree_roots: [Vec<u16>; NUM_CLASSES_CONST] = Default::default();
        let lr = raw.gbdt_learning_rate;

        fn flatten_tree(node: &GbdtNode, lr: f32, out: &mut Vec<FlatGbdtNode>) -> u16 {
            let idx = u16::try_from(out.len()).expect("model tree index overflow");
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
                    assert!(*feature < INPUT_DIM_CONST);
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

        for (roots, trees) in tree_roots.iter_mut().zip(&raw.gbdt_trees) {
            for tree in trees {
                roots.push(flatten_tree(tree, lr, &mut flat_gbdt));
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
                let feat_val = x[n.feature as usize];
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
