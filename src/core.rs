use ordex::prelude::*;
use std::fmt;
use std::num::NonZero;

/// Maximum number of nodes supported (`0x7FFF_FFFF`), reserving the MSB of `u32`
/// in `BuildWorkspace::stream_head` to encode consumed streams without extra allocations.
const CONSUMED_BIT: u32 = 1 << 31;
const MAX_NODES: usize = (CONSUMED_BIT - 1) as usize;

// ==========================================
// 0. Static Proof Error Types (Zero-Alloc, Copy)
// ==========================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessKind {
    Read,
    Write,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrdagError {
    /// Input slice length did not match `Op::expected_input_count()`.
    InputCountMismatch { expected: usize, actual: usize },
    /// `TopologyRules` returned a pin index `>= expected_input_count()`.
    InvalidPinIndex {
        access: AccessKind,
        pin: usize,
        expected_inputs: usize,
    },
    /// Referenced parent `Index` does not exist in `OrdagEngine::nodes` (foreign or stale).
    InvalidInputNode { input_slot: usize, input_id: Index },
    /// Node count exceeded `0x7FFF_FFFF` or edge pool exceeded `u32::MAX`.
    CapacityExceeded,
    /// Public engine fields (`nodes`, `input_pool`, `all_nodes`) were mutated inconsistently.
    CorruptedGraph,
    /// Graph contains a cycle (`processed_count != total`).
    CyclicDependency { resolved: usize, total: usize },
    /// Two mutable accesses targeted the same `stream` in the same execution layer.
    WriteWriteConflict {
        stream: u32,
        first_node: Index,
        second_node: Index,
    },
    /// Mutable and immutable accesses targeted the same `stream` in the same execution layer.
    ReadWriteConflict {
        stream: u32,
        writer_node: Index,
        reader_node: Index,
    },
    /// A node accessed a stale handle of `stream` after `active_head` already mutated it.
    UseAfterMutate {
        access: AccessKind,
        stream: u32,
        active_head: Index,
        stale_target: Index,
        offending_node: Index,
    },
    /// A node accessed a handle of `stream` after `consumed_by` consumed it as an extra mutable input.
    UseAfterConsume {
        access: AccessKind,
        stream: u32,
        consumed_by: Index,
        stale_target: Index,
        offending_node: Index,
    },
}

impl fmt::Display for OrdagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::InputCountMismatch { expected, actual } => write!(
                f,
                "Critical Error: Input count mismatch for the given operation (expected {}, got {}).",
                expected, actual
            ),
            Self::InvalidPinIndex {
                access,
                pin,
                expected_inputs,
            } => {
                let kind = match access {
                    AccessKind::Write => "Mutable",
                    AccessKind::Read => "Read",
                };
                write!(
                    f,
                    "Critical Error: {} input pin index {} out of bounds for expected_input_count {}.",
                    kind, pin, expected_inputs
                )
            }
            Self::InvalidInputNode {
                input_slot,
                input_id,
            } => write!(
                f,
                "Critical Error: Input node {:?} (slot {}) does not exist.",
                input_id, input_slot
            ),
            Self::CapacityExceeded => write!(
                f,
                "Critical Error: OrdagEngine node or input pool capacity exceeded limit."
            ),
            Self::CorruptedGraph => write!(
                f,
                "Compile Error: Inconsistent internal graph state (public fields were modified out of contract)."
            ),
            Self::CyclicDependency { resolved, total } => write!(
                f,
                "Compile Error: Cycle detected in node graph (resolved {}/{} nodes). Must be a strictly acyclic DAG.",
                resolved, total
            ),
            Self::WriteWriteConflict {
                stream,
                first_node,
                second_node,
            } => write!(
                f,
                "Compile Error: Structural Alias Detected (Write-Write conflict). Multiple write accesses to Stream ID {} in the same execution layer ({:?} and {:?}). Transaction aborted.",
                stream, first_node, second_node
            ),
            Self::ReadWriteConflict {
                stream,
                writer_node,
                reader_node,
            } => write!(
                f,
                "Compile Error: Structural Alias Detected (Read-Write conflict). Read and Write accesses to Stream ID {} in the same execution layer (writer {:?}, reader {:?}). Transaction aborted.",
                stream, writer_node, reader_node
            ),
            Self::UseAfterMutate {
                access,
                stream,
                active_head,
                stale_target,
                offending_node,
            } => {
                let tag = match access {
                    AccessKind::Write => "Cross-Layer Write-Write / Use-After-Mutate",
                    AccessKind::Read => "Cross-Layer Read-Write / Use-After-Mutate",
                };
                write!(
                    f,
                    "Compile Error: Structural Alias Detected ({}). Stream ID {} was already mutated by a prior layer (active head {:?}, stale target {:?}, node {:?}). Transaction aborted.",
                    tag, stream, active_head, stale_target, offending_node
                )
            }
            Self::UseAfterConsume {
                access,
                stream,
                consumed_by,
                stale_target,
                offending_node,
            } => {
                let tag = match access {
                    AccessKind::Write => "Cross-Layer Write-Write / Use-After-Mutate",
                    AccessKind::Read => "Cross-Layer Read-Write / Use-After-Mutate",
                };
                write!(
                    f,
                    "Compile Error: Structural Alias Detected ({}). Stream ID {} was already consumed in-place by {:?} (stale target {:?}, node {:?}). Transaction aborted.",
                    tag, stream, consumed_by, stale_target, offending_node
                )
            }
        }
    }
}

impl std::error::Error for OrdagError {}

// ==========================================
// 1. Trait to be implemented by the user (Contract)
// ==========================================

pub trait TopologyRules {
    /// Indices of input pins where this node performs a mutable access (Write).
    /// This defines which incoming data streams will be updated in-place.
    fn mutable_input_indices(&self) -> &[usize];

    /// Indices of input pins where this node performs an immutable access (Read).
    /// This defines which incoming data streams will be read without modification.
    fn read_input_indices(&self) -> &[usize];

    /// [Fail-fast] The exact number of input pins required by this node.
    /// Used to validate the node topology at the moment of insertion.
    fn expected_input_count(&self) -> usize;
}

// ==========================================
// 2. Generic Node Structure
// ==========================================

pub struct Node<Op: TopologyRules> {
    pub op: Op,
    /// Start offset into `OrdagEngine::input_pool` for this node's input indices.
    pub input_start: u32,
    /// Number of input pins stored in `OrdagEngine::input_pool`.
    pub input_len: u32,
    /// A generic field for the user to freely associate an ID from their own
    /// data arena (payload) during the execution phase. The engine routes this
    /// internally without needing to know the underlying data type.
    pub payload_id: Option<Index>,
}

impl<Op: TopologyRules> Node<Op> {
    /// Returns a zero-copy slice of this node's input indices from the shared pool.
    #[inline(always)]
    pub fn inputs<'a>(&self, pool: &'a [Index]) -> &'a [Index] {
        let start = self.input_start as usize;
        let end = start + self.input_len as usize;
        &pool[start..end]
    }

    /// Returns a single input `Index` at `pin` from the shared pool.
    #[inline(always)]
    pub fn pin(&self, pool: &[Index], pin: usize) -> Index {
        debug_assert!(pin < self.input_len as usize);
        pool[self.input_start as usize + pin]
    }
}

// ==========================================
// 3. Flat Build Workspace (CSR + Epoch)
// ==========================================

struct BuildWorkspace {
    in_degree: Vec<u32>,
    csr_offsets: Vec<u32>,
    write_cursor: Vec<u32>,
    csr_edges: Vec<Index>,
    stream_origins: Vec<u32>,
    stream_head: Vec<u32>,
    access_epoch: Vec<u32>,
    access_mode: Vec<AccessKind>,
    access_node: Vec<u32>,
    current_epoch: u32,
}

impl BuildWorkspace {
    fn new() -> Self {
        Self {
            in_degree: Vec::new(),
            csr_offsets: Vec::new(),
            write_cursor: Vec::new(),
            csr_edges: Vec::new(),
            stream_origins: Vec::new(),
            stream_head: Vec::new(),
            access_epoch: Vec::new(),
            access_mode: Vec::new(),
            access_node: Vec::new(),
            current_epoch: 0,
        }
    }

    #[inline]
    fn prepare_nodes(&mut self, node_count: usize) {
        self.in_degree.clear();
        self.in_degree.resize(node_count, 0);

        self.csr_offsets.clear();
        self.csr_offsets.resize(node_count + 1, 0);

        self.stream_origins.clear();
        self.stream_origins.resize(node_count, 0);

        self.stream_head.clear();
        self.stream_head.resize(node_count, u32::MAX);

        if self.access_epoch.len() < node_count {
            self.access_epoch.resize(node_count, 0);
            self.access_mode.resize(node_count, AccessKind::Read);
            self.access_node.resize(node_count, 0);
        }
    }

    #[inline]
    fn prepare_edges(&mut self, edge_count: usize) {
        let dummy_index = Index {
            index: 0,
            generation: NonZero::new(1).unwrap(),
        };
        self.csr_edges.clear();
        self.csr_edges.resize(edge_count, dummy_index);
    }

    #[inline(always)]
    fn next_epoch(&mut self) -> u32 {
        self.current_epoch = self.current_epoch.wrapping_add(1);
        if self.current_epoch == 0 {
            self.access_epoch.fill(0);
            self.current_epoch = 1;
        }
        self.current_epoch
    }
}

// ==========================================
// 4. Generic DAG Engine (Compiler & Prover)
// ==========================================

pub struct OrdagEngine<Op: TopologyRules> {
    pub nodes: OrdexArena<Node<Op>>,
    pub input_pool: Vec<Index>,
    pub all_nodes: Vec<Index>,
    pub execution_layers: Vec<Vec<Index>>,
    ws: BuildWorkspace,
    is_dirty: bool,
}

impl<Op: TopologyRules> OrdagEngine<Op> {
    pub fn new() -> Self {
        Self {
            nodes: OrdexArena::new(),
            input_pool: Vec::new(),
            all_nodes: Vec::new(),
            execution_layers: Vec::new(),
            ws: BuildWorkspace::new(),
            is_dirty: false,
        }
    }

    /// Non-panicking node insertion for runtime / untrusted graph construction.
    /// Guarantees strong exception safety: on `Err`, engine state is completely unmodified.
    pub fn try_add_node<I: AsRef<[Index]>>(
        &mut self,
        op: Op,
        inputs: I,
    ) -> Result<Index, OrdagError> {
        let inputs_slice = inputs.as_ref();
        let expected_inputs = op.expected_input_count();

        if inputs_slice.len() != expected_inputs {
            return Err(OrdagError::InputCountMismatch {
                expected: expected_inputs,
                actual: inputs_slice.len(),
            });
        }

        for &pin in op.mutable_input_indices() {
            if pin >= expected_inputs {
                return Err(OrdagError::InvalidPinIndex {
                    access: AccessKind::Write,
                    pin,
                    expected_inputs,
                });
            }
        }

        for &pin in op.read_input_indices() {
            if pin >= expected_inputs {
                return Err(OrdagError::InvalidPinIndex {
                    access: AccessKind::Read,
                    pin,
                    expected_inputs,
                });
            }
        }

        for (slot, &input_id) in inputs_slice.iter().enumerate() {
            if self.nodes.get(input_id).is_none() {
                return Err(OrdagError::InvalidInputNode {
                    input_slot: slot,
                    input_id,
                });
            }
        }

        if self.all_nodes.len() >= MAX_NODES {
            return Err(OrdagError::CapacityExceeded);
        }

        let new_pool_len = self
            .input_pool
            .len()
            .checked_add(inputs_slice.len())
            .ok_or(OrdagError::CapacityExceeded)?;
        if new_pool_len > u32::MAX as usize {
            return Err(OrdagError::CapacityExceeded);
        }

        let input_start = self.input_pool.len() as u32;
        let input_len = inputs_slice.len() as u32;

        self.input_pool.extend_from_slice(inputs_slice);

        let id = self.nodes.insert(Node {
            op,
            input_start,
            input_len,
            payload_id: None,
        });

        if id.index as usize != self.all_nodes.len() {
            self.input_pool.truncate(input_start as usize);
            return Err(OrdagError::CorruptedGraph);
        }

        self.all_nodes.push(id);
        self.is_dirty = true;
        self.execution_layers.clear();
        Ok(id)
    }

    #[track_caller]
    pub fn add_node<I: AsRef<[Index]>>(&mut self, op: Op, inputs: I) -> Index {
        match self.try_add_node(op, inputs) {
            Ok(id) => id,
            Err(e) => panic!("{}", e),
        }
    }

    /// Returns a slice of input node indices registered for the given `node`.
    #[inline(always)]
    pub fn node_inputs(&self, node: &Node<Op>) -> &[Index] {
        node.inputs(&self.input_pool)
    }

    /// Returns a single input node index at `pin` registered for the given `node`.
    #[inline(always)]
    pub fn node_pin(&self, node: &Node<Op>, pin: usize) -> Index {
        node.pin(&self.input_pool, pin)
    }

    #[inline(always)]
    fn checked_node_inputs<'a>(
        pool: &'a [Index],
        node: &Node<Op>,
    ) -> Result<&'a [Index], OrdagError> {
        let start = node.input_start as usize;
        let end = start
            .checked_add(node.input_len as usize)
            .ok_or(OrdagError::CorruptedGraph)?;
        pool.get(start..end).ok_or(OrdagError::CorruptedGraph)
    }

    #[cold]
    fn make_stale_stream_error(
        &self,
        access: AccessKind,
        stream_id: usize,
        head_raw: u32,
        stale_target: Index,
        offending_node: Index,
    ) -> OrdagError {
        if head_raw == u32::MAX {
            return OrdagError::CorruptedGraph;
        }
        if (head_raw & CONSUMED_BIT) != 0 {
            let actor_idx = (head_raw & !CONSUMED_BIT) as usize;
            let Some(&consumed_by) = self.all_nodes.get(actor_idx) else {
                return OrdagError::CorruptedGraph;
            };
            OrdagError::UseAfterConsume {
                access,
                stream: stream_id as u32,
                consumed_by,
                stale_target,
                offending_node,
            }
        } else {
            let Some(&active_head) = self.all_nodes.get(head_raw as usize) else {
                return OrdagError::CorruptedGraph;
            };
            OrdagError::UseAfterMutate {
                access,
                stream: stream_id as u32,
                active_head,
                stale_target,
                offending_node,
            }
        }
    }

    /// Analyzes the DAG in O(N+E) and builds execution layers with mathematically proven safety.
    /// It tracks stream origins and active stream heads to enforce Rust's borrow checker rules statically.
    fn try_build_execution_layers(&mut self) -> Result<(), OrdagError> {
        let n = self.all_nodes.len();
        if n == 0 {
            self.execution_layers.clear();
            return Ok(());
        }
        if n > MAX_NODES {
            return Err(OrdagError::CapacityExceeded);
        }

        self.ws.prepare_nodes(n);

        // 1. Build adjacency list for the graph
        for (idx, &node_id) in self.all_nodes.iter().enumerate() {
            if node_id.index as usize != idx {
                return Err(OrdagError::CorruptedGraph);
            }
            let node = self.nodes.get(node_id).ok_or(OrdagError::CorruptedGraph)?;
            let inputs = Self::checked_node_inputs(&self.input_pool, node)?;
            self.ws.in_degree[idx] =
                u32::try_from(inputs.len()).map_err(|_| OrdagError::CapacityExceeded)?;

            for &parent_id in inputs {
                let p_idx = parent_id.index as usize;
                if self.all_nodes.get(p_idx) != Some(&parent_id) {
                    return Err(OrdagError::CorruptedGraph);
                }
                self.ws.csr_offsets[p_idx + 1] = self.ws.csr_offsets[p_idx + 1]
                    .checked_add(1)
                    .ok_or(OrdagError::CapacityExceeded)?;
            }
        }

        for i in 0..n {
            let sum = self.ws.csr_offsets[i + 1]
                .checked_add(self.ws.csr_offsets[i])
                .ok_or(OrdagError::CapacityExceeded)?;
            self.ws.csr_offsets[i + 1] = sum;
        }

        let total_edges = self.ws.csr_offsets[n] as usize;
        self.ws.prepare_edges(total_edges);

        self.ws.write_cursor.clear();
        self.ws
            .write_cursor
            .extend_from_slice(&self.ws.csr_offsets[..n]);

        for &node_id in &self.all_nodes {
            let node = self.nodes.get(node_id).ok_or(OrdagError::CorruptedGraph)?;
            for &parent_id in Self::checked_node_inputs(&self.input_pool, node)? {
                let p_idx = parent_id.index as usize;
                let pos = self.ws.write_cursor[p_idx] as usize;
                self.ws.csr_edges[pos] = node_id;
                self.ws.write_cursor[p_idx] = (pos + 1) as u32;
            }
        }

        // 2. Topological sort using Kahn's algorithm
        let mut layers = Vec::new();
        let mut current_layer: Vec<Index> = self
            .all_nodes
            .iter()
            .enumerate()
            .filter(|&(i, _)| self.ws.in_degree[i] == 0)
            .map(|(_, &id)| id)
            .collect();

        let mut processed_count = 0;

        while !current_layer.is_empty() {
            processed_count += current_layer.len();

            let mut next_layer = Vec::new();
            for &node_id in &current_layer {
                let p_idx = node_id.index as usize;
                let start = self.ws.csr_offsets[p_idx] as usize;
                let end = self.ws.csr_offsets[p_idx + 1] as usize;

                for &child_id in &self.ws.csr_edges[start..end] {
                    let c_idx = child_id.index as usize;
                    self.ws.in_degree[c_idx] -= 1;
                    if self.ws.in_degree[c_idx] == 0 {
                        next_layer.push(child_id);
                    }
                }
            }
            layers.push(current_layer);
            current_layer = next_layer;
        }

        if processed_count != n {
            return Err(OrdagError::CyclicDependency {
                resolved: processed_count,
                total: n,
            });
        }

        // 3. Static Alias Proof: Track Stream IDs and active stream heads across all layers
        for layer in &layers {
            let epoch = self.ws.next_epoch();

            for &node_id in layer {
                let node = self.nodes.get(node_id).ok_or(OrdagError::CorruptedGraph)?;
                let inputs = Self::checked_node_inputs(&self.input_pool, node)?;
                let mut_indices = node.op.mutable_input_indices();
                let read_indices = node.op.read_input_indices();

                // A. Validate Write (mutation) requests
                for &input_idx in mut_indices {
                    let &target_id = inputs.get(input_idx).ok_or(OrdagError::InvalidPinIndex {
                        access: AccessKind::Write,
                        pin: input_idx,
                        expected_inputs: inputs.len(),
                    })?;
                    let stream_id = self.ws.stream_origins[target_id.index as usize] as usize;
                    if self.ws.access_epoch[stream_id] == epoch {
                        let prev_node = self.all_nodes[self.ws.access_node[stream_id] as usize];
                        return if self.ws.access_mode[stream_id] == AccessKind::Write {
                            Err(OrdagError::WriteWriteConflict {
                                stream: stream_id as u32,
                                first_node: prev_node,
                                second_node: node_id,
                            })
                        } else {
                            Err(OrdagError::ReadWriteConflict {
                                stream: stream_id as u32,
                                writer_node: node_id,
                                reader_node: prev_node,
                            })
                        };
                    }
                    let head_raw = self.ws.stream_head[stream_id];
                    if head_raw != target_id.index {
                        return Err(self.make_stale_stream_error(
                            AccessKind::Write,
                            stream_id,
                            head_raw,
                            target_id,
                            node_id,
                        ));
                    }
                    self.ws.access_epoch[stream_id] = epoch;
                    self.ws.access_mode[stream_id] = AccessKind::Write;
                    self.ws.access_node[stream_id] = node_id.index;
                }

                // B. Validate Read (immutable) requests
                for &input_idx in read_indices {
                    let &target_id = inputs.get(input_idx).ok_or(OrdagError::InvalidPinIndex {
                        access: AccessKind::Read,
                        pin: input_idx,
                        expected_inputs: inputs.len(),
                    })?;
                    let stream_id = self.ws.stream_origins[target_id.index as usize] as usize;
                    if self.ws.access_epoch[stream_id] == epoch {
                        if self.ws.access_mode[stream_id] == AccessKind::Write {
                            let writer_node =
                                self.all_nodes[self.ws.access_node[stream_id] as usize];
                            return Err(OrdagError::ReadWriteConflict {
                                stream: stream_id as u32,
                                writer_node,
                                reader_node: node_id,
                            });
                        }
                    } else {
                        self.ws.access_epoch[stream_id] = epoch;
                        self.ws.access_mode[stream_id] = AccessKind::Read;
                        self.ws.access_node[stream_id] = node_id.index;
                    }
                    let head_raw = self.ws.stream_head[stream_id];
                    if head_raw != target_id.index {
                        return Err(self.make_stale_stream_error(
                            AccessKind::Read,
                            stream_id,
                            head_raw,
                            target_id,
                            node_id,
                        ));
                    }
                }

                // C. Record stream propagation and advance active stream heads
                if mut_indices.is_empty() {
                    self.ws.stream_origins[node_id.index as usize] = node_id.index;
                    self.ws.stream_head[node_id.index as usize] = node_id.index;
                } else {
                    let parent_id = inputs[mut_indices[0]];
                    let parent_stream = self.ws.stream_origins[parent_id.index as usize];
                    self.ws.stream_origins[node_id.index as usize] = parent_stream;
                    self.ws.stream_head[parent_stream as usize] = node_id.index;

                    for &extra_idx in &mut_indices[1..] {
                        let extra_parent = inputs[extra_idx];
                        let extra_stream = self.ws.stream_origins[extra_parent.index as usize];
                        self.ws.stream_head[extra_stream as usize] = node_id.index | CONSUMED_BIT;
                    }
                }
            }
        }

        self.execution_layers = layers;
        Ok(())
    }

    /// Non-panicking graph compilation and static alias proof.
    /// Leaves `is_dirty = true` on error so subsequent calls cannot observe an unverified plan.
    pub fn try_compile(&mut self) -> Result<&[Vec<Index>], OrdagError> {
        if self.is_dirty {
            self.try_build_execution_layers()?;
            self.is_dirty = false;
        }
        Ok(&self.execution_layers)
    }

    /// Compiles the graph and returns a reference to the safely executable layers.
    /// Re-compilation only occurs if the graph topology has been modified (`is_dirty`).
    #[track_caller]
    pub fn compile(&mut self) -> &[Vec<Index>] {
        match self.try_compile() {
            Ok(layers) => layers,
            Err(e) => panic!("{}", e),
        }
    }
}

impl<Op: TopologyRules> Default for OrdagEngine<Op> {
    fn default() -> Self {
        Self::new()
    }
}
