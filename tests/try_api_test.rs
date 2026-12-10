mod common;
use common::*;
use ordag::prelude::*;

#[test]
fn try_golden_path_compiles_and_executes() {
    let mut engine = OrdagEngine::<TestOp>::new();
    let mut buffers = OrdexArena::<TestBuffer>::new();

    let a = engine
        .try_add_node(
            TestOp::MeshCircle {
                radius: 1.0,
                vertices: 4,
            },
            [],
        )
        .unwrap();
    let b = engine
        .try_add_node(
            TestOp::Transform {
                translation: [3.0, 0.0, 0.0],
            },
            [a],
        )
        .unwrap();

    let layers_len = engine.try_compile().unwrap().len();
    assert_eq!(layers_len, 2);

    execute_test_layers(
        &mut engine.nodes,
        &engine.input_pool,
        &mut buffers,
        &engine.execution_layers,
    );

    let buf_id = engine.nodes.get(b).unwrap().payload_id.unwrap();
    let buf = buffers.get(buf_id).unwrap();
    assert_eq!(buf.positions.len(), 4);
    assert!((buf.positions[0][0] - 4.0).abs() < f32::EPSILON);
}

enum BadPinOp {
    Root,
    BadMut,
    BadRead,
}

impl TopologyRules for BadPinOp {
    fn mutable_input_indices(&self) -> &[usize] {
        match self {
            Self::Root => &[],
            Self::BadMut => &[4],
            Self::BadRead => &[],
        }
    }
    fn read_input_indices(&self) -> &[usize] {
        match self {
            Self::Root => &[],
            Self::BadMut => &[],
            Self::BadRead => &[2],
        }
    }
    fn expected_input_count(&self) -> usize {
        match self {
            Self::Root => 0,
            Self::BadMut | Self::BadRead => 1,
        }
    }
}

#[test]
fn try_add_node_errors_preserve_engine_state() {
    let mut engine = OrdagEngine::<TestOp>::new();
    let n0 = engine
        .try_add_node(
            TestOp::MeshCircle {
                radius: 1.0,
                vertices: 2,
            },
            [],
        )
        .unwrap();
    assert_eq!(engine.try_compile().unwrap().len(), 1);

    // 1. InputCountMismatch
    let err = engine.try_add_node(TestOp::Merge, [n0]).unwrap_err();
    assert_eq!(
        err,
        OrdagError::InputCountMismatch {
            expected: 2,
            actual: 1
        }
    );

    // 2. InvalidInputNode (foreign arena handle)
    let mut other = OrdagEngine::<TestOp>::new();
    let _ = other
        .try_add_node(
            TestOp::MeshCircle {
                radius: 1.0,
                vertices: 1,
            },
            [],
        )
        .unwrap();
    let foreign = other
        .try_add_node(
            TestOp::MeshCircle {
                radius: 1.0,
                vertices: 1,
            },
            [],
        )
        .unwrap();

    let err = engine
        .try_add_node(
            TestOp::Transform {
                translation: [1.0, 0.0, 0.0],
            },
            [foreign],
        )
        .unwrap_err();
    assert_eq!(
        err,
        OrdagError::InvalidInputNode {
            input_slot: 0,
            input_id: foreign
        }
    );

    // Strong exception safety: failed insertions left prior graph and compiled layers intact.
    assert_eq!(engine.all_nodes.len(), 1);
    assert_eq!(engine.input_pool.len(), 0);
    assert_eq!(engine.execution_layers.len(), 1);

    // 3. InvalidPinIndex (Write & Read)
    let mut bad_engine = OrdagEngine::<BadPinOp>::new();
    let root = bad_engine.try_add_node(BadPinOp::Root, []).unwrap();
    assert_eq!(
        bad_engine.try_add_node(BadPinOp::BadMut, [root]),
        Err(OrdagError::InvalidPinIndex {
            access: AccessKind::Write,
            pin: 4,
            expected_inputs: 1,
        })
    );
    assert_eq!(
        bad_engine.try_add_node(BadPinOp::BadRead, [root]),
        Err(OrdagError::InvalidPinIndex {
            access: AccessKind::Read,
            pin: 2,
            expected_inputs: 1,
        })
    );
    assert_eq!(bad_engine.all_nodes.len(), 1);
}

#[test]
fn try_compile_distinguishes_intra_layer_write_write_and_read_write() {
    // 1. Write-Write conflict
    let mut ww = OrdagEngine::<TestOp>::new();
    let src = ww
        .try_add_node(
            TestOp::MeshCircle {
                radius: 1.0,
                vertices: 3,
            },
            [],
        )
        .unwrap();
    let w1 = ww
        .try_add_node(
            TestOp::Transform {
                translation: [1.0, 0.0, 0.0],
            },
            [src],
        )
        .unwrap();
    let w2 = ww
        .try_add_node(
            TestOp::Transform {
                translation: [0.0, 1.0, 0.0],
            },
            [src],
        )
        .unwrap();

    assert_eq!(
        ww.try_compile(),
        Err(OrdagError::WriteWriteConflict {
            stream: src.index,
            first_node: w1,
            second_node: w2,
        })
    );

    // 2. Read-Write conflict (Write registered first, then Read)
    let mut wr = OrdagEngine::<TestOp>::new();
    let s1 = wr
        .try_add_node(
            TestOp::MeshCircle {
                radius: 1.0,
                vertices: 3,
            },
            [],
        )
        .unwrap();
    let s2 = wr
        .try_add_node(
            TestOp::MeshCircle {
                radius: 1.0,
                vertices: 3,
            },
            [],
        )
        .unwrap();
    let writer = wr
        .try_add_node(
            TestOp::Transform {
                translation: [1.0, 0.0, 0.0],
            },
            [s1],
        )
        .unwrap();
    let reader = wr.try_add_node(TestOp::Merge, [s2, s1]).unwrap();

    assert_eq!(
        wr.try_compile(),
        Err(OrdagError::ReadWriteConflict {
            stream: s1.index,
            writer_node: writer,
            reader_node: reader,
        })
    );

    // 3. Read-Write conflict (Read registered first, then Write)
    let mut rw = OrdagEngine::<TestOp>::new();
    let r_s1 = rw
        .try_add_node(
            TestOp::MeshCircle {
                radius: 1.0,
                vertices: 3,
            },
            [],
        )
        .unwrap();
    let r_s2 = rw
        .try_add_node(
            TestOp::MeshCircle {
                radius: 1.0,
                vertices: 3,
            },
            [],
        )
        .unwrap();
    let first_reader = rw.try_add_node(TestOp::Merge, [r_s2, r_s1]).unwrap();
    let second_writer = rw
        .try_add_node(
            TestOp::Transform {
                translation: [1.0, 0.0, 0.0],
            },
            [r_s1],
        )
        .unwrap();

    assert_eq!(
        rw.try_compile(),
        Err(OrdagError::ReadWriteConflict {
            stream: r_s1.index,
            writer_node: second_writer,
            reader_node: first_reader,
        })
    );
}

#[test]
fn try_compile_keeps_is_dirty_true_after_failure() {
    let mut engine = OrdagEngine::<TestOp>::new();
    let a0 = engine
        .try_add_node(
            TestOp::MeshCircle {
                radius: 1.0,
                vertices: 1,
            },
            [],
        )
        .unwrap();
    let x0 = engine
        .try_add_node(
            TestOp::MeshCircle {
                radius: 1.0,
                vertices: 1,
            },
            [],
        )
        .unwrap();
    let a1 = engine
        .try_add_node(
            TestOp::Transform {
                translation: [1.0, 0.0, 0.0],
            },
            [a0],
        )
        .unwrap();
    let x1 = engine
        .try_add_node(
            TestOp::Transform {
                translation: [0.0, 0.0, 0.0],
            },
            [x0],
        )
        .unwrap();
    let offending = engine.try_add_node(TestOp::Merge, [x1, a0]).unwrap();

    let expected = Err(OrdagError::UseAfterMutate {
        access: AccessKind::Read,
        stream: a0.index,
        active_head: a1,
        stale_target: a0,
        offending_node: offending,
    });

    // First compile fails; second compile must also fail instead of returning Ok(&[]).
    assert_eq!(engine.try_compile(), expected);
    assert_eq!(engine.try_compile(), expected);
}

enum MultiMutOp {
    Source,
    Step,
    SpliceConsume,
    ReadSecond,
}

impl TopologyRules for MultiMutOp {
    fn mutable_input_indices(&self) -> &[usize] {
        match self {
            Self::Source => &[],
            Self::Step | Self::ReadSecond => &[0],
            Self::SpliceConsume => &[0, 1],
        }
    }
    fn read_input_indices(&self) -> &[usize] {
        match self {
            Self::ReadSecond => &[1],
            _ => &[],
        }
    }
    fn expected_input_count(&self) -> usize {
        match self {
            Self::Source => 0,
            Self::Step => 1,
            Self::SpliceConsume | Self::ReadSecond => 2,
        }
    }
}

#[test]
fn try_compile_detects_use_after_consume_with_exact_actor() {
    let mut engine = OrdagEngine::<MultiMutOp>::new();
    let s0 = engine.try_add_node(MultiMutOp::Source, []).unwrap();
    let s1 = engine.try_add_node(MultiMutOp::Source, []).unwrap();
    let d0 = engine.try_add_node(MultiMutOp::Source, []).unwrap();

    // Layer 1: `splice` mutates `s0` and consumes `s1` in-place; `d1` advances `d0` to Layer 1.
    let splice = engine
        .try_add_node(MultiMutOp::SpliceConsume, [s0, s1])
        .unwrap();
    let d1 = engine.try_add_node(MultiMutOp::Step, [d0]).unwrap();

    // Layer 2: attempts to read consumed stream `s1`.
    let stale_reader = engine
        .try_add_node(MultiMutOp::ReadSecond, [d1, s1])
        .unwrap();

    assert_eq!(
        engine.try_compile(),
        Err(OrdagError::UseAfterConsume {
            access: AccessKind::Read,
            stream: s1.index,
            consumed_by: splice,
            stale_target: s1,
            offending_node: stale_reader,
        })
    );
}

#[test]
fn try_apis_handle_cycle_and_corrupted_public_fields_without_panic() {
    // 1. Cycle injected via public fields -> CyclicDependency
    let mut cyc = OrdagEngine::<TestOp>::new();
    let n0 = cyc
        .try_add_node(
            TestOp::MeshCircle {
                radius: 1.0,
                vertices: 1,
            },
            [],
        )
        .unwrap();
    let n1 = cyc
        .try_add_node(
            TestOp::Transform {
                translation: [1.0, 0.0, 0.0],
            },
            [n0],
        )
        .unwrap();

    cyc.input_pool.push(n1);
    let n0_mut = cyc.nodes.get_mut(n0).unwrap();
    n0_mut.input_start = 1;
    n0_mut.input_len = 1;

    assert_eq!(
        cyc.try_compile(),
        Err(OrdagError::CyclicDependency {
            resolved: 0,
            total: 2,
        })
    );

    // 2. Out-of-band insertion into `pub nodes` -> CorruptedGraph in try_add_node (no debug panic)
    let mut tampered = OrdagEngine::<TestOp>::new();
    let _rogue = tampered.nodes.insert(Node {
        op: TestOp::MeshCircle {
            radius: 1.0,
            vertices: 1,
        },
        input_start: 0,
        input_len: 0,
        payload_id: None,
    });
    assert_eq!(
        tampered.try_add_node(
            TestOp::MeshCircle {
                radius: 1.0,
                vertices: 1,
            },
            []
        ),
        Err(OrdagError::CorruptedGraph)
    );

    // 3. Truncated `pub input_pool` -> CorruptedGraph in try_compile
    let mut broken_pool = OrdagEngine::<TestOp>::new();
    let a = broken_pool
        .try_add_node(
            TestOp::MeshCircle {
                radius: 1.0,
                vertices: 1,
            },
            [],
        )
        .unwrap();
    let _b = broken_pool
        .try_add_node(
            TestOp::Transform {
                translation: [1.0, 0.0, 0.0],
            },
            [a],
        )
        .unwrap();
    broken_pool.input_pool.clear();
    assert_eq!(broken_pool.try_compile(), Err(OrdagError::CorruptedGraph));
}
