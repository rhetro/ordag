mod common;
use common::*;
use ordag::prelude::*;

/// 1. Cross-Layer Write-Write (Use-After-Mutate) must be rejected at compile time.
#[test]
#[should_panic(
    expected = "Compile Error: Structural Alias Detected (Cross-Layer Write-Write / Use-After-Mutate)"
)]
fn verify_fix_cross_layer_write_write_rejected() {
    let mut engine = OrdagEngine::<TestOp>::new();

    let node_a = engine.add_node(
        TestOp::MeshCircle {
            radius: 1.0,
            vertices: 1,
        },
        vec![],
    );
    let node_x = engine.add_node(
        TestOp::MeshCircle {
            radius: 1.0,
            vertices: 1,
        },
        vec![],
    );

    let _node_b = engine.add_node(
        TestOp::Transform {
            translation: [100.0, 0.0, 0.0],
        },
        vec![node_a],
    );
    let node_y = engine.add_node(
        TestOp::Transform {
            translation: [1.0, 0.0, 0.0],
        },
        vec![node_x],
    );

    // Layer 2 attempts to write to stale `node_a` after Layer 1's `node_b` mutated it.
    let _node_c = engine.add_node(TestOp::Merge, vec![node_a, node_y]);
    engine.compile();
}

/// 2. Cross-Layer Write-Read (Use-After-Mutate) must be rejected at compile time.
#[test]
#[should_panic(
    expected = "Compile Error: Structural Alias Detected (Cross-Layer Read-Write / Use-After-Mutate)"
)]
fn verify_fix_cross_layer_write_read_rejected() {
    let mut engine = OrdagEngine::<TestOp>::new();

    let node_a = engine.add_node(
        TestOp::MeshCircle {
            radius: 1.0,
            vertices: 1,
        },
        vec![],
    );
    let node_x = engine.add_node(
        TestOp::MeshCircle {
            radius: 1.0,
            vertices: 1,
        },
        vec![],
    );

    let _node_b = engine.add_node(
        TestOp::Transform {
            translation: [100.0, 0.0, 0.0],
        },
        vec![node_a],
    );
    let node_y = engine.add_node(
        TestOp::Transform {
            translation: [0.0, 0.0, 0.0],
        },
        vec![node_x],
    );

    // Layer 2 attempts to read stale `node_a` after Layer 1's `node_b` mutated it.
    let _node_c = engine.add_node(TestOp::Merge, vec![node_y, node_a]);
    engine.compile();
}

/// 3. Mixed valid Read and stale Read of the same stream in the same layer must be rejected.
#[test]
#[should_panic(
    expected = "Compile Error: Structural Alias Detected (Cross-Layer Read-Write / Use-After-Mutate)"
)]
fn verify_fix_same_layer_mixed_fresh_and_stale_read_rejected() {
    let mut engine = OrdagEngine::<TestOp>::new();

    let a0 = engine.add_node(
        TestOp::MeshCircle {
            radius: 1.0,
            vertices: 1,
        },
        vec![],
    );
    let x = engine.add_node(
        TestOp::MeshCircle {
            radius: 1.0,
            vertices: 1,
        },
        vec![],
    );
    let y = engine.add_node(
        TestOp::MeshCircle {
            radius: 1.0,
            vertices: 1,
        },
        vec![],
    );

    // Layer 1: a1 mutates a0; x1 and y1 push readers to Layer 2.
    let a1 = engine.add_node(
        TestOp::Transform {
            translation: [5.0, 0.0, 0.0],
        },
        vec![a0],
    );
    let x1 = engine.add_node(
        TestOp::Transform {
            translation: [0.0, 0.0, 0.0],
        },
        vec![x],
    );
    let y1 = engine.add_node(
        TestOp::Transform {
            translation: [0.0, 0.0, 0.0],
        },
        vec![y],
    );

    // Layer 2: first node reads valid head `a1`, second node reads stale `a0`.
    let _valid_reader = engine.add_node(TestOp::Merge, vec![x1, a1]);
    let _stale_reader = engine.add_node(TestOp::Merge, vec![y1, a0]);

    engine.compile();
}

/// 4. Safe sequential Read (Layer 1) followed by Write (Layer 2) must still be accepted.
#[test]
fn verify_safe_read_then_later_layer_write_allowed() {
    let mut engine = OrdagEngine::<TestOp>::new();
    let mut buffers = OrdexArena::<TestBuffer>::new();

    // Layer 0
    let a0 = engine.add_node(
        TestOp::MeshCircle {
            radius: 1.0,
            vertices: 1,
        },
        vec![],
    );
    let x0 = engine.add_node(
        TestOp::MeshCircle {
            radius: 1.0,
            vertices: 1,
        },
        vec![],
    );
    let y0 = engine.add_node(
        TestOp::MeshCircle {
            radius: 1.0,
            vertices: 1,
        },
        vec![],
    );

    // Layer 1: x0 merges (reads) a0; y1 advances y0 to Layer 1.
    let reader = engine.add_node(TestOp::Merge, vec![x0, a0]);
    let y1 = engine.add_node(
        TestOp::Transform {
            translation: [2.0, 0.0, 0.0],
        },
        vec![y0],
    );

    // Layer 2: a0 is mutated only AFTER Layer 1's read has fully completed.
    let writer = engine.add_node(TestOp::Merge, vec![a0, y1]);

    engine.compile();
    execute_test_layers(
        &mut engine.nodes,
        &engine.input_pool,
        &mut buffers,
        &engine.execution_layers,
    );

    let reader_buf = buffers
        .get(engine.nodes.get(reader).unwrap().payload_id.unwrap())
        .unwrap();
    let writer_buf = buffers
        .get(engine.nodes.get(writer).unwrap().payload_id.unwrap())
        .unwrap();

    // Reader saw original a0 (x = 1.0), writer mutated a0 afterward by appending y1 (x = 3.0)
    assert_eq!(reader_buf.positions.len(), 2);
    assert!((reader_buf.positions[1][0] - 1.0).abs() < f32::EPSILON);
    assert_eq!(writer_buf.positions.len(), 2);
    assert!((writer_buf.positions[1][0] - 3.0).abs() < f32::EPSILON);
}

/// 5. Invalid TopologyRules pin indices must fail fast inside `add_node`.
enum BadRuleOp {
    Root,
    BadMutPin,
    BadReadPin,
}

impl TopologyRules for BadRuleOp {
    fn mutable_input_indices(&self) -> &[usize] {
        match self {
            Self::Root => &[],
            Self::BadMutPin => &[5],
            Self::BadReadPin => &[],
        }
    }
    fn read_input_indices(&self) -> &[usize] {
        match self {
            Self::Root => &[],
            Self::BadMutPin => &[],
            Self::BadReadPin => &[3],
        }
    }
    fn expected_input_count(&self) -> usize {
        match self {
            Self::Root => 0,
            Self::BadMutPin | Self::BadReadPin => 1,
        }
    }
}

#[test]
#[should_panic(expected = "Critical Error: Mutable input pin index 5 out of bounds")]
fn verify_fix_invalid_mut_pin_fails_fast_in_add_node() {
    let mut engine = OrdagEngine::<BadRuleOp>::new();
    let root = engine.add_node(BadRuleOp::Root, vec![]);
    let _ = engine.add_node(BadRuleOp::BadMutPin, vec![root]);
}

#[test]
#[should_panic(expected = "Critical Error: Read input pin index 3 out of bounds")]
fn verify_fix_invalid_read_pin_fails_fast_in_add_node() {
    let mut engine = OrdagEngine::<BadRuleOp>::new();
    let root = engine.add_node(BadRuleOp::Root, vec![]);
    let _ = engine.add_node(BadRuleOp::BadReadPin, vec![root]);
}
