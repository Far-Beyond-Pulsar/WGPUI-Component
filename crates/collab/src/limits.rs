//! Every bound the protocol enforces, in one place. Decoding, queues, logs and
//! rates all read these; nothing in the crate allocates from an unchecked
//! length taken off the wire.

/// Resource limits for one session. `Default` is the production setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Largest accepted frame, bytes.
    pub max_frame: usize,
    /// Longest string on the wire, bytes.
    pub max_string: usize,
    /// Longest byte blob inside one value or op, bytes.
    pub max_bytes: usize,
    /// Most elements in one list value.
    pub max_list: usize,
    /// Most ops in one batch op.
    pub max_batch: usize,
    /// Sustained ops per second one peer may submit (token bucket rate).
    pub ops_per_second: u32,
    /// Burst a peer may submit at once (bucket size).
    pub op_burst: u32,
    /// Most unacknowledged local ops a replica keeps before refusing more.
    pub max_pending: usize,
    /// Edits one participant can undo.
    pub max_undo: usize,
    /// Largest snapshot, bytes.
    pub max_snapshot: usize,
    /// Snapshot chunk size, bytes.
    pub snapshot_chunk: usize,
    /// Most participants in a session.
    pub max_participants: usize,
    /// Most documents in a session.
    pub max_docs: usize,
    /// Most objects in one state document.
    pub max_objects: usize,
    /// Accepted ops the authority retains per document for replay.
    pub max_log: usize,
    /// Largest presence payload, bytes.
    pub max_presence: usize,
    /// Largest pose sample payload, bytes.
    pub max_pose: usize,
    /// Pose samples per second per peer.
    pub poses_per_second: u32,
    /// Presence updates per second per peer.
    pub presence_per_second: u32,
    /// Lease lifetime without renewal, milliseconds.
    pub lease_ttl_ms: u64,
    /// Presence expiry without refresh, milliseconds.
    pub presence_ttl_ms: u64,
    /// Most leases one peer may hold.
    pub max_leases_per_peer: usize,
    /// Most outcomes remembered per peer for duplicate detection.
    pub max_outcomes: usize,
    /// Malformed frames from one connection before it is dropped.
    pub max_strikes: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_frame: 1 << 20,
            max_string: 64 * 1024,
            max_bytes: 256 * 1024,
            max_list: 4096,
            max_batch: 256,
            ops_per_second: 500,
            op_burst: 1000,
            max_pending: 1024,
            max_undo: 256,
            max_snapshot: 64 << 20,
            snapshot_chunk: 32 * 1024,
            max_participants: 64,
            max_docs: 64,
            max_objects: 1_000_000,
            max_log: 8192,
            max_presence: 2048,
            max_pose: 16 * 1024,
            poses_per_second: 240,
            presence_per_second: 120,
            lease_ttl_ms: 10_000,
            presence_ttl_ms: 5_000,
            max_leases_per_peer: 64,
            max_outcomes: 2048,
            max_strikes: 8,
        }
    }
}
