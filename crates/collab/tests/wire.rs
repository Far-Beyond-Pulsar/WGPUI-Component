#![allow(dead_code)]
//! Robustness of every decoder: round trips, truncation, bit flips, random
//! bytes, length bombs, bad tags, trailing bytes and the limits.

use collab::protocol::MAGIC;
use collab::*;
use std::time::Instant;

// ---------------------------------------------------------------- helpers

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn byte(&mut self) -> u8 {
        (self.next() >> 24) as u8
    }
}

fn lim() -> Limits {
    Limits::default()
}
fn doc() -> DocumentId {
    DocumentId::new("level", "maps/a.level").unwrap()
}
fn oid(owner: u32, n: u64) -> ObjectId {
    ObjectId { owner, n }
}
fn key() -> FieldKey {
    FieldKey { obj: oid(3, 9), field: 4 }
}

fn all_values() -> Vec<Value> {
    vec![
        Value::Bool(true),
        Value::Bool(false),
        Value::Int(0),
        Value::Int(-1),
        Value::Int(i64::MIN),
        Value::Int(i64::MAX),
        Value::UInt(0),
        Value::UInt(u64::MAX),
        Value::Float(0.0),
        Value::Float(-0.0),
        Value::Float(1.5e300),
        Value::Float(f64::MIN_POSITIVE),
        Value::Float(f64::INFINITY),
        Value::Float(f64::NEG_INFINITY),
        Value::Str(String::new()),
        Value::Str("h\u{e9}llo \u{2713} \u{1F600}".into()),
        Value::Bytes(vec![]),
        Value::Bytes(vec![0, 255, 7]),
        Value::List(vec![]),
        Value::List(vec![Value::Bool(true), Value::Bool(false)]),
        Value::List(vec![Value::Int(-4), Value::Int(i64::MAX)]),
        Value::List(vec![Value::UInt(1), Value::UInt(u64::MAX)]),
        Value::List(vec![Value::Float(0.5), Value::Float(-2.25)]),
        Value::List(vec![Value::Str("a".into()), Value::Str(String::new())]),
    ]
}

fn all_ops() -> Vec<StateOp> {
    let o = oid(2, 7);
    let single = vec![
        StateOp::Create { obj: o, class: 0, init: vec![Value::Bool(true), Value::Str("x".into()), Value::List(vec![Value::Int(1)])] },
        StateOp::Create { obj: o, class: 3, init: vec![] },
        StateOp::Delete { obj: o },
        StateOp::Set { obj: o, field: 0, value: Value::Float(2.5) },
        StateOp::Set { obj: o, field: u16::MAX, value: Value::Bytes(vec![1, 2, 3]) },
        StateOp::SetAdd { obj: o, field: 6, items: vec![Value::Str("a".into()), Value::Str("b".into())] },
        StateOp::SetAdd { obj: o, field: 6, items: vec![] },
        StateOp::SetRemove { obj: o, field: 6, items: vec![Value::Str("a".into())] },
    ];
    let mut out = single.clone();
    out.push(StateOp::Batch(vec![]));
    out.push(StateOp::Batch(single));
    out
}

fn all_presence() -> Vec<Presence> {
    vec![
        Presence::default(),
        Presence { color: 0x00FF_88AA, active: true, ..Default::default() },
        Presence {
            color: 1,
            pointer: Some([1.5, -2.0, 1e10]),
            selection: vec![oid(1, 1), oid(2, 2), oid(u32::MAX, u64::MAX)],
            focus: Some(key()),
            caret: Some((3, 9)),
            active: true,
            look: Some([-1.5, 0.25]),
            name: "Ana".to_string(),
        },
        Presence { pointer: Some([-0.0, f32::MIN_POSITIVE, f32::MAX]), ..Default::default() },
        Presence { selection: (0..64).map(|i| oid(1, i)).collect(), ..Default::default() },
    ]
}

fn all_frames() -> Vec<Frame> {
    vec![
        Frame::Hello { version: 1, name: "ann".into(), resume: None, schemas: vec![], auth: vec![] },
        Frame::Hello {
            version: 7,
            name: "b\u{e9}n".into(),
            resume: Some((5, 99)),
            schemas: vec![("Light".into(), 0xDEAD_BEEF), ("Other".into(), 1)],
            auth: vec![1, 2, 3],
        },
        Frame::Welcome { participant: 4, token: u64::MAX, term: 2, role: 1 },
        Frame::Refuse { reason: RefuseReason::SchemaMismatch, detail: 3 },
        Frame::Bye { code: 9 },
        Frame::JoinDoc { doc: doc(), last_seq: None, term: 1 },
        Frame::JoinDoc { doc: doc(), last_seq: Some(42), term: 1 },
        Frame::Joined { doc: doc(), seq: 5, snapshot: true, my_high: 3 },
        Frame::SnapshotChunk { doc: doc(), seq: 5, index: 1, total: 3, checksum: 77, data: vec![9; 100] },
        Frame::Submit { doc: doc(), n: 12, op: vec![1, 2, 3, 4] },
        Frame::Accepted { doc: doc(), seq: 13, from: 2, n: 12, op: vec![5; 10] },
        Frame::Rejected { doc: doc(), n: 12, reject: Reject::with(RejectCode::LeaseHeld, 3) },
        Frame::LeaseReq { doc: doc(), key: key() },
        Frame::LeaseGrant { doc: doc(), key: key(), holder: 2, ttl_ms: 10_000 },
        Frame::LeaseDeny { doc: doc(), key: key(), holder: 2 },
        Frame::LeaseRelease { doc: doc(), key: key() },
        Frame::LeaseFree { doc: doc(), key: key() },
        Frame::Resync { doc: doc() },
        Frame::Digest { doc: doc(), seq: 8, hash: 0x1234_5678_9ABC_DEF0 },
        Frame::Presence { doc: doc(), from: 2, counter: 17, data: vec![1; 20] },
        Frame::Preview { doc: doc(), from: 2, key: key(), value: Value::List(vec![Value::Float(1.0), Value::Float(2.0)]) },
        Frame::RoleChanged { role: 2 },
        Frame::Leave { doc: doc() },
        Frame::Ping { t: 1_000_000 },
        Frame::Pong { t: 1_000_001 },
    ]
}

fn hdr(tag: u8) -> Writer {
    let mut w = Writer::new();
    w.u8(MAGIC);
    w.u8(tag);
    w
}
fn with_doc(tag: u8) -> Writer {
    let mut w = hdr(tag);
    doc().encode(&mut w);
    w
}
fn dec_frame(b: &[u8]) -> Result<Frame, DecodeError> {
    Frame::from_bytes(b, lim())
}
fn too_large(r: &Result<impl std::fmt::Debug, DecodeError>) -> bool {
    matches!(r, Err(DecodeError::TooLarge(_)))
}

// ------------------------------------------------------------- round trips

#[test]
fn every_frame_variant_round_trips() {
    for f in all_frames() {
        let bytes = f.to_bytes();
        assert_eq!(dec_frame(&bytes).as_ref(), Ok(&f), "frame {f:?}");
        // Encoding is deterministic.
        assert_eq!(f.to_bytes(), bytes);
    }
}

#[test]
fn frame_tags_are_one_through_twenty_three_in_variant_order() {
    let frames = all_frames();
    // The list holds two Hellos and two JoinDocs; collect the distinct tags.
    let mut tags: Vec<u8> = frames.iter().map(|f| f.to_bytes()[1]).collect();
    assert!(frames.iter().all(|f| f.to_bytes()[0] == MAGIC));
    tags.dedup();
    assert_eq!(tags, (1..=23).collect::<Vec<u8>>());
}

#[test]
fn frame_lanes() {
    for f in all_frames() {
        let lossy = matches!(f, Frame::Presence { .. } | Frame::Preview { .. });
        assert_eq!(f.lane(), if lossy { Lane::Lossy } else { Lane::Reliable }, "{f:?}");
    }
}

#[test]
fn every_reject_code_round_trips_in_a_rejected_frame() {
    for code in 1u8..=19 {
        let rc = RejectCode::from_u8(code).expect("assigned code");
        assert_eq!(rc as u8, code);
        let f = Frame::Rejected { doc: doc(), n: 1, reject: Reject::with(rc, code as u32 * 1000) };
        assert_eq!(dec_frame(&f.to_bytes()), Ok(f));
    }
    assert_eq!(RejectCode::from_u8(0), None);
    assert_eq!(RejectCode::from_u8(20), None);
    assert_eq!(RejectCode::from_u8(255), None);
}

#[test]
fn every_refuse_reason_round_trips() {
    for code in 1u8..=9 {
        let reason = RefuseReason::from_u8(code).expect("assigned reason");
        assert_eq!(reason as u8, code);
        let f = Frame::Refuse { reason, detail: u32::MAX };
        assert_eq!(dec_frame(&f.to_bytes()), Ok(f));
    }
    assert_eq!(RefuseReason::from_u8(0), None);
    assert_eq!(RefuseReason::from_u8(10), None);
}

#[test]
fn every_state_op_variant_round_trips() {
    for op in all_ops() {
        let b = op.to_bytes();
        assert_eq!(StateOp::from_bytes(&b, lim()).as_ref(), Ok(&op), "{op:?}");
    }
}

#[test]
fn every_value_kind_round_trips() {
    for v in all_values() {
        let b = v.to_bytes();
        let back = Value::from_bytes(&b, lim()).unwrap_or_else(|e| panic!("{v:?}: {e}"));
        assert_eq!(back, v);
        // Bit-exact (distinguishes -0.0 from 0.0).
        assert_eq!(back.to_bytes(), b);
    }
}

#[test]
fn nan_round_trips_bit_exactly() {
    let nan = f64::from_bits(0x7FF8_0000_DEAD_BEEF);
    let v = Value::Float(nan);
    let back = Value::from_bytes(&v.to_bytes(), lim()).unwrap();
    match back {
        Value::Float(x) => assert_eq!(x.to_bits(), nan.to_bits()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn presence_round_trips() {
    for p in all_presence() {
        let b = p.to_bytes();
        assert_eq!(Presence::from_bytes(&b, lim()).as_ref(), Ok(&p));
    }
}

#[test]
fn presence_selection_is_capped_on_encode() {
    let p = Presence { selection: (0..200).map(|i| oid(1, i)).collect(), ..Default::default() };
    let back = Presence::from_bytes(&p.to_bytes(), lim()).unwrap();
    assert_eq!(back.selection.len(), presence::MAX_SELECTION);
    assert_eq!(back.selection, p.selection[..presence::MAX_SELECTION]);
}

#[test]
fn presence_pointer_zero_sign_preserved() {
    let p = Presence { pointer: Some([-0.0, 0.0, -0.0]), ..Default::default() };
    let back = Presence::from_bytes(&p.to_bytes(), lim()).unwrap();
    let bits: Vec<u32> = back.pointer.unwrap().iter().map(|c| c.to_bits()).collect();
    assert_eq!(bits, vec![(-0.0f32).to_bits(), 0.0f32.to_bits(), (-0.0f32).to_bits()]);
}

#[test]
fn document_id_and_keys_round_trip() {
    let d = doc();
    assert_eq!(DocumentId::from_bytes(&d.to_bytes(), lim()), Ok(d));
    assert_eq!(ObjectId::from_bytes(&oid(5, 6).to_bytes(), lim()), Ok(oid(5, 6)));
    assert_eq!(ObjectId::from_bytes(&oid(u32::MAX, u64::MAX).to_bytes(), lim()), Ok(oid(u32::MAX, u64::MAX)));
    assert_eq!(FieldKey::from_bytes(&key().to_bytes(), lim()), Ok(key()));
    let r = Reject::with(RejectCode::NotOwner, 77);
    assert_eq!(Reject::from_bytes(&r.to_bytes(), lim()), Ok(r));
}

#[test]
fn primitive_reader_writer_round_trip() {
    let mut w = Writer::new();
    assert!(w.is_empty());
    w.u8(7);
    w.bool(true);
    w.bool(false);
    w.u16(0xBEEF);
    w.u32(0xDEAD_BEEF);
    w.u64(u64::MAX - 1);
    w.i64(-5);
    w.f64(-1.25);
    w.str("hi");
    w.bytes(&[1, 2, 3]);
    w.raw(&[9, 9]);
    assert_eq!(w.len(), 1 + 1 + 1 + 2 + 4 + 8 + 8 + 8 + 6 + 7 + 2);
    let b = w.finish();
    let mut r = Reader::new(&b, lim());
    assert_eq!(r.u8(), Ok(7));
    assert_eq!(r.bool(), Ok(true));
    assert_eq!(r.bool(), Ok(false));
    assert_eq!(r.u16(), Ok(0xBEEF));
    assert_eq!(r.u32(), Ok(0xDEAD_BEEF));
    assert_eq!(r.u64(), Ok(u64::MAX - 1));
    assert_eq!(r.i64(), Ok(-5));
    assert_eq!(r.f64(), Ok(-1.25));
    assert_eq!(r.string(10, "s"), Ok("hi".to_string()));
    assert_eq!(r.bytes(10, "b"), Ok(&[1u8, 2, 3][..]));
    assert_eq!(r.remaining(), 2);
    assert_eq!(r.rest(), &[9, 9]);
    assert_eq!(r.remaining(), 0);
    assert_eq!(r.finish(), Ok(()));
}

#[test]
fn reader_primitives_report_truncation() {
    let mut r = Reader::new(&[1, 2, 3], lim());
    assert_eq!(r.u32(), Err(DecodeError::Truncated));
    // A failed read does not consume.
    assert_eq!(r.remaining(), 3);
    assert_eq!(r.u16(), Ok(0x0201));
    assert_eq!(r.u64(), Err(DecodeError::Truncated));
    assert_eq!(r.u8(), Ok(3));
    assert_eq!(r.u8(), Err(DecodeError::Truncated));
}

#[test]
fn reader_bool_rejects_other_bytes() {
    for t in 2u8..=255 {
        let buf = [t];
        let mut r = Reader::new(&buf, lim());
        assert_eq!(r.bool(), Err(DecodeError::BadTag { what: "bool", tag: t }));
    }
}

#[test]
fn reader_string_rejects_bad_utf8() {
    let mut w = Writer::new();
    w.bytes(&[0xFF, 0xFE, 0x80]);
    let b = w.finish();
    assert_eq!(Reader::new(&b, lim()).string(10, "s"), Err(DecodeError::BadUtf8));
    // A truncated multibyte sequence is also bad UTF-8, not a panic.
    let mut w = Writer::new();
    w.bytes(&[0xE2, 0x9C]);
    let b = w.finish();
    assert_eq!(Reader::new(&b, lim()).string(10, "s"), Err(DecodeError::BadUtf8));
}

#[test]
fn reader_finish_reports_trailing() {
    let mut r = Reader::new(&[1, 2], lim());
    r.u8().unwrap();
    assert_eq!(r.finish(), Err(DecodeError::Trailing));
}

#[test]
fn fnv64_is_the_published_fnv1a() {
    use collab::codec::fnv64;
    assert_eq!(fnv64(b""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(fnv64(b"a"), 0xaf63_dc4c_8601_ec8c);
    assert_eq!(fnv64(b"foobar"), 0x8594_4171_f739_67e8);
}

// -------------------------------------------------------------- truncation

fn assert_all_prefixes_fail<T: std::fmt::Debug>(bytes: &[u8], what: &str, dec: impl Fn(&[u8]) -> Result<T, DecodeError>) {
    for n in 0..bytes.len() {
        let r = dec(&bytes[..n]);
        assert!(r.is_err(), "{what}: prefix {n}/{} decoded as {r:?}", bytes.len());
    }
    assert!(dec(bytes).is_ok(), "{what}: full encoding must decode");
}

#[test]
fn every_frame_truncation_fails() {
    for f in all_frames() {
        assert_all_prefixes_fail(&f.to_bytes(), &format!("{f:?}"), dec_frame);
    }
}

#[test]
fn every_state_op_truncation_fails() {
    for op in all_ops() {
        assert_all_prefixes_fail(&op.to_bytes(), &format!("{op:?}"), |b| StateOp::from_bytes(b, lim()));
    }
}

#[test]
fn every_value_truncation_fails() {
    for v in all_values() {
        assert_all_prefixes_fail(&v.to_bytes(), &format!("{v:?}"), |b| Value::from_bytes(b, lim()));
    }
}

#[test]
fn every_presence_truncation_fails() {
    for p in all_presence() {
        assert_all_prefixes_fail(&p.to_bytes(), &format!("{p:?}"), |b| Presence::from_bytes(b, lim()));
    }
}

#[test]
fn document_id_truncation_fails() {
    assert_all_prefixes_fail(&doc().to_bytes(), "doc id", |b| DocumentId::from_bytes(b, lim()));
}

// --------------------------------------------------------------- bit flips

/// Flip each byte three ways. Decoding must not panic; when it succeeds the
/// result must be canonical (re-encoding gives the mutated bytes back), so two
/// different byte strings never mean the same message.
fn flip_all<T: std::fmt::Debug>(bytes: &[u8], dec: impl Fn(&[u8]) -> Result<T, DecodeError>, enc: impl Fn(&T) -> Vec<u8>) {
    for i in 0..bytes.len() {
        for mask in [0xFFu8, 0x01, 0x80] {
            let mut m = bytes.to_vec();
            m[i] ^= mask;
            if let Ok(v) = dec(&m) {
                assert_eq!(enc(&v), m, "non-canonical decode after flipping byte {i} with {mask:#x}: {v:?}");
            }
        }
    }
}

#[test]
fn flipping_any_frame_byte_never_panics() {
    for f in all_frames() {
        flip_all(&f.to_bytes(), dec_frame, |f: &Frame| f.to_bytes());
    }
}

#[test]
fn flipping_any_state_op_byte_never_panics() {
    for op in all_ops() {
        flip_all(&op.to_bytes(), |b| StateOp::from_bytes(b, lim()), |o: &StateOp| o.to_bytes());
    }
}

#[test]
fn flipping_any_value_byte_never_panics() {
    for v in all_values() {
        flip_all(&v.to_bytes(), |b| Value::from_bytes(b, lim()), |v: &Value| v.to_bytes());
    }
}

#[test]
fn flipping_any_presence_byte_never_panics() {
    for p in all_presence() {
        flip_all(&p.to_bytes(), |b| Presence::from_bytes(b, lim()), |p: &Presence| p.to_bytes());
    }
}

#[test]
fn flipping_any_document_id_byte_never_panics() {
    flip_all(&doc().to_bytes(), |b| DocumentId::from_bytes(b, lim()), |d: &DocumentId| d.to_bytes());
}

// ------------------------------------------------------------------ fuzzing

fn random_bytes(rng: &mut Rng, max_len: u64) -> Vec<u8> {
    let n = rng.below(max_len + 1) as usize;
    (0..n).map(|_| rng.byte()).collect()
}

#[test]
fn fuzz_200k_random_byte_strings_into_every_decoder() {
    let mut rng = Rng::new(0x9E37_79B9_7F4A_7C15);
    let limits = lim();
    for i in 0..200_000u32 {
        let mut b = random_bytes(&mut rng, 48);
        // Reach past the magic and tag check most of the time.
        if i % 4 != 0 && b.len() >= 2 {
            b[0] = MAGIC;
            b[1] = 1 + rng.below(24) as u8;
        }
        let _ = Frame::from_bytes(&b, limits);
        let _ = StateOp::from_bytes(&b, limits);
        let _ = Value::from_bytes(&b, limits);
        let _ = Presence::from_bytes(&b, limits);
        let _ = DocumentId::from_bytes(&b, limits);
        let _ = Reject::from_bytes(&b, limits);
        let _ = FieldKey::from_bytes(&b, limits);
    }
}

#[test]
fn fuzz_random_bytes_that_start_with_a_valid_document_id() {
    // Random bytes never get past the id; give them one.
    let mut rng = Rng::new(0xDEAD_BEEF_1234_5678);
    let mut id = Writer::new();
    doc().encode(&mut id);
    let id = id.finish();
    for tag in 5u8..=21 {
        for _ in 0..4000 {
            let mut b = vec![MAGIC, tag];
            b.extend_from_slice(&id);
            b.extend(random_bytes(&mut rng, 40));
            let _ = Frame::from_bytes(&b, lim());
        }
    }
}

#[test]
fn fuzz_multi_byte_mutations_of_valid_encodings() {
    let mut rng = Rng::new(42);
    let frames: Vec<Vec<u8>> = all_frames().iter().map(Frame::to_bytes).collect();
    let ops: Vec<Vec<u8>> = all_ops().iter().map(|o| o.to_bytes()).collect();
    let vals: Vec<Vec<u8>> = all_values().iter().map(|o| o.to_bytes()).collect();
    let pres: Vec<Vec<u8>> = all_presence().iter().map(|o| o.to_bytes()).collect();
    for _ in 0..40_000 {
        fn mutate(rng: &mut Rng, src: &[u8]) -> Vec<u8> {
            let mut m = src.to_vec();
            for _ in 0..1 + rng.below(4) {
                if m.is_empty() {
                    break;
                }
                let i = rng.below(m.len() as u64) as usize;
                match rng.below(4) {
                    0 => m[i] = rng.byte(),
                    1 => m[i] ^= 1 << rng.below(8),
                    2 => {
                        m.remove(i);
                    }
                    _ => m.insert(i, rng.byte()),
                }
            }
            m
        }
        let i = rng.below(frames.len() as u64) as usize;
        let _ = Frame::from_bytes(&mutate(&mut rng, &frames[i]), lim());
        let i = rng.below(ops.len() as u64) as usize;
        let _ = StateOp::from_bytes(&mutate(&mut rng, &ops[i]), lim());
        let i = rng.below(vals.len() as u64) as usize;
        let _ = Value::from_bytes(&mutate(&mut rng, &vals[i]), lim());
        let i = rng.below(pres.len() as u64) as usize;
        let _ = Presence::from_bytes(&mutate(&mut rng, &pres[i]), lim());
    }
}

// -------------------------------------------------------------- length bombs

const BOMB: u32 = u32::MAX;

#[test]
fn value_length_bombs_fail_fast() {
    let t = Instant::now();
    for tag in [4u8, 5, 6] {
        let mut w = Writer::new();
        w.u8(tag);
        w.u32(BOMB);
        let r = Value::from_bytes(&w.finish(), lim());
        assert!(too_large(&r), "tag {tag}: {r:?}");
    }
    // Same bomb as the element of a list.
    for elem_tag in [4u8] {
        let mut w = Writer::new();
        w.u8(6);
        w.u32(1);
        w.u8(elem_tag);
        w.u32(BOMB);
        let r = Value::from_bytes(&w.finish(), lim());
        assert!(too_large(&r), "{r:?}");
    }
    assert!(t.elapsed().as_millis() < 1000, "bomb decoding was slow: {:?}", t.elapsed());
}

#[test]
fn list_count_within_limit_but_without_the_bytes_is_truncated() {
    // max_list elements promised, no body: caught by Reader::count, not by a
    // 4096 * element-size allocation or a loop that runs dry mid-way.
    let mut w = Writer::new();
    w.u8(6);
    w.u32(lim().max_list as u32);
    assert_eq!(Value::from_bytes(&w.finish(), lim()), Err(DecodeError::Truncated));
    // Not enough for the minimum element size either: 3 elements, 5 bytes.
    let mut w = Writer::new();
    w.u8(6);
    w.u32(3);
    w.raw(&[0, 1, 0, 1, 0]);
    assert_eq!(Value::from_bytes(&w.finish(), lim()), Err(DecodeError::Truncated));
}

#[test]
fn string_and_bytes_within_limit_but_past_the_input_are_truncated() {
    for tag in [4u8, 5] {
        let mut w = Writer::new();
        w.u8(tag);
        w.u32(1000);
        w.raw(&[1, 2, 3]);
        assert_eq!(Value::from_bytes(&w.finish(), lim()), Err(DecodeError::Truncated));
    }
}

#[test]
fn state_op_length_bombs_fail_fast() {
    let t = Instant::now();
    let o = oid(1, 1);
    // Create: init count.
    let mut w = Writer::new();
    w.u8(0);
    o.encode(&mut w);
    w.u16(0);
    w.u32(BOMB);
    assert!(too_large(&StateOp::from_bytes(&w.finish(), lim())));
    // Set: a string value.
    let mut w = Writer::new();
    w.u8(2);
    o.encode(&mut w);
    w.u16(0);
    w.u8(4);
    w.u32(BOMB);
    assert!(too_large(&StateOp::from_bytes(&w.finish(), lim())));
    // SetAdd / SetRemove: item count.
    for tag in [3u8, 4] {
        let mut w = Writer::new();
        w.u8(tag);
        o.encode(&mut w);
        w.u16(0);
        w.u32(BOMB);
        assert!(too_large(&StateOp::from_bytes(&w.finish(), lim())));
    }
    // Batch: op count.
    let mut w = Writer::new();
    w.u8(5);
    w.u32(BOMB);
    assert!(too_large(&StateOp::from_bytes(&w.finish(), lim())));
    // Batch within the limit but with no ops behind it.
    let mut w = Writer::new();
    w.u8(5);
    w.u32(lim().max_batch as u32);
    assert_eq!(StateOp::from_bytes(&w.finish(), lim()), Err(DecodeError::Truncated));
    assert!(t.elapsed().as_millis() < 1000);
}

#[test]
fn presence_length_bombs_fail_fast() {
    let t = Instant::now();
    let mut w = Writer::new();
    w.u32(0);
    w.bool(false);
    w.u32(BOMB);
    assert!(too_large(&Presence::from_bytes(&w.finish(), lim())));
    // Within MAX_SELECTION but no bodies.
    let mut w = Writer::new();
    w.u32(0);
    w.bool(false);
    w.u32(presence::MAX_SELECTION as u32);
    assert_eq!(Presence::from_bytes(&w.finish(), lim()), Err(DecodeError::Truncated));
    assert!(t.elapsed().as_millis() < 1000);
}

#[test]
fn document_id_length_bomb_fails() {
    let mut w = Writer::new();
    w.u32(BOMB);
    assert!(too_large(&DocumentId::from_bytes(&w.finish(), lim())));
}

#[test]
fn frame_length_bombs_fail_fast() {
    let t = Instant::now();
    let mut cases: Vec<(&str, Vec<u8>)> = Vec::new();

    let mut w = hdr(1);
    w.u16(1);
    w.u32(BOMB);
    cases.push(("hello name", w.finish()));

    let mut w = hdr(1);
    w.u16(1);
    w.str("n");
    w.bool(false);
    w.u32(BOMB);
    cases.push(("hello schema count", w.finish()));

    let mut w = hdr(1);
    w.u16(1);
    w.str("n");
    w.bool(false);
    w.u32(1);
    w.u32(BOMB);
    w.raw(&[0; 8]);
    cases.push(("hello class name", w.finish()));

    let mut w = hdr(1);
    w.u16(1);
    w.str("n");
    w.bool(false);
    w.u32(0);
    w.u32(BOMB);
    cases.push(("hello auth", w.finish()));

    let mut w = with_doc(7);
    w.u64(1);
    w.u32(0);
    w.u32(1);
    w.u64(0);
    w.u32(BOMB);
    cases.push(("snapshot chunk data", w.finish()));

    let mut w = with_doc(8);
    w.u64(1);
    w.u32(BOMB);
    cases.push(("submit op", w.finish()));

    let mut w = with_doc(9);
    w.u64(1);
    w.u32(1);
    w.u64(1);
    w.u32(BOMB);
    cases.push(("accepted op", w.finish()));

    let mut w = with_doc(18);
    w.u32(1);
    w.u64(1);
    w.u32(BOMB);
    cases.push(("presence data", w.finish()));

    let mut w = with_doc(19);
    w.u32(1);
    key().encode(&mut w);
    w.u8(4);
    w.u32(BOMB);
    cases.push(("preview string", w.finish()));

    let mut w = with_doc(19);
    w.u32(1);
    key().encode(&mut w);
    w.u8(6);
    w.u32(BOMB);
    cases.push(("preview list", w.finish()));

    let mut w = hdr(5);
    w.u32(BOMB);
    cases.push(("join doc id", w.finish()));

    for (name, b) in cases {
        let r = dec_frame(&b);
        assert!(too_large(&r), "{name}: {r:?}");
    }
    assert!(t.elapsed().as_millis() < 1000, "slow: {:?}", t.elapsed());
}

#[test]
fn frame_blob_within_max_frame_but_past_the_input_is_truncated() {
    let mut w = with_doc(8);
    w.u64(1);
    w.u32(500_000);
    w.raw(&[0; 8]);
    assert_eq!(dec_frame(&w.finish()), Err(DecodeError::Truncated));
}

#[test]
fn reader_count_rejects_counts_whose_minimum_size_exceeds_the_remaining_bytes() {
    let mut w = Writer::new();
    w.u32(10);
    w.raw(&[0; 5]);
    let b = w.finish();
    // 10 elements of >= 1 byte cannot fit in 5.
    assert_eq!(Reader::new(&b, lim()).count(100, 1, "x"), Err(DecodeError::Truncated));
    // 5 elements of 1 byte would fit, but the count says 10.
    // 10 elements of 0 bytes: a zero minimum is treated as one byte.
    assert_eq!(Reader::new(&b, lim()).count(100, 0, "x"), Err(DecodeError::Truncated));

    let mut w = Writer::new();
    w.u32(5);
    w.raw(&[0; 10]);
    let b = w.finish();
    assert_eq!(Reader::new(&b, lim()).count(100, 2, "x"), Ok(5));
    assert_eq!(Reader::new(&b, lim()).count(100, 3, "x"), Err(DecodeError::Truncated));
    assert_eq!(Reader::new(&b, lim()).count(4, 1, "x"), Err(DecodeError::TooLarge("x")));
    // The limit check comes before the size check.
    assert_eq!(Reader::new(&b, lim()).count(4, 1000, "y"), Err(DecodeError::TooLarge("y")));
}

#[test]
fn reader_count_survives_multiplication_overflow() {
    let mut w = Writer::new();
    w.u32(u32::MAX);
    w.raw(&[0; 8]);
    let b = w.finish();
    assert_eq!(Reader::new(&b, lim()).count(usize::MAX, usize::MAX, "x"), Err(DecodeError::Truncated));
    assert_eq!(Reader::new(&b, lim()).count(usize::MAX, 1, "x"), Err(DecodeError::Truncated));
}

#[test]
fn reader_count_exact_fit_is_accepted() {
    let mut w = Writer::new();
    w.u32(4);
    w.raw(&[0; 8]);
    let b = w.finish();
    assert_eq!(Reader::new(&b, lim()).count(4, 2, "x"), Ok(4));
}

// ----------------------------------------------------------------- bad tags

#[test]
fn bad_value_tags() {
    for tag in [7u8, 8, 16, 100, 255] {
        assert_eq!(Value::from_bytes(&[tag], lim()), Err(DecodeError::BadTag { what: "value", tag }));
    }
    // Bool payload other than 0/1.
    assert_eq!(Value::from_bytes(&[0, 2], lim()), Err(DecodeError::BadTag { what: "bool", tag: 2 }));
    // A bad scalar tag inside a list.
    let mut w = Writer::new();
    w.u8(6);
    w.u32(1);
    w.u8(9);
    w.u8(0);
    assert_eq!(Value::from_bytes(&w.finish(), lim()), Err(DecodeError::BadTag { what: "value", tag: 9 }));
    // Lists do not nest on the wire: tag 6 inside a list is not a scalar.
    let mut w = Writer::new();
    w.u8(6);
    w.u32(1);
    w.u8(6);
    w.u32(0);
    assert_eq!(Value::from_bytes(&w.finish(), lim()), Err(DecodeError::BadTag { what: "value", tag: 6 }));
}

#[test]
fn bad_state_op_tags() {
    for tag in [6u8, 7, 50, 255] {
        assert_eq!(StateOp::from_bytes(&[tag], lim()), Err(DecodeError::BadTag { what: "state op", tag }));
    }
    // A bad tag inside a batch.
    let mut w = Writer::new();
    w.u8(5);
    w.u32(1);
    w.u8(99);
    w.u8(0);
    assert_eq!(StateOp::from_bytes(&w.finish(), lim()), Err(DecodeError::BadTag { what: "state op", tag: 99 }));
}

#[test]
fn bad_frame_tags_and_magic() {
    for tag in [0u8, 25, 26, 128, 255] {
        let mut w = hdr(tag);
        w.raw(&[0; 32]);
        assert_eq!(dec_frame(&w.finish()), Err(DecodeError::BadTag { what: "frame", tag }));
    }
    for magic in [0u8, 1, 0xC1, 0xFF] {
        let mut b = Frame::Ping { t: 1 }.to_bytes();
        b[0] = magic;
        assert_eq!(dec_frame(&b), Err(DecodeError::Invalid("magic")));
    }
    assert_eq!(dec_frame(&[]), Err(DecodeError::Truncated));
    assert_eq!(dec_frame(&[MAGIC]), Err(DecodeError::Truncated));
}

#[test]
fn bad_refuse_and_reject_codes_in_frames() {
    for t in [0u8, 10, 200] {
        let mut w = hdr(3);
        w.u8(t);
        w.u32(0);
        assert_eq!(dec_frame(&w.finish()), Err(DecodeError::BadTag { what: "refuse", tag: t }));
    }
    for t in [0u8, 20, 255] {
        let mut w = with_doc(10);
        w.u64(1);
        w.u8(t);
        w.u32(0);
        assert_eq!(dec_frame(&w.finish()), Err(DecodeError::BadTag { what: "reject", tag: t }));
    }
}

#[test]
fn bad_bool_tags_in_frames_and_presence() {
    // Joined.snapshot.
    let mut w = with_doc(6);
    w.u64(1);
    w.u8(2);
    w.u64(0);
    assert_eq!(dec_frame(&w.finish()), Err(DecodeError::BadTag { what: "bool", tag: 2 }));
    // JoinDoc.last_seq presence flag.
    let mut w = with_doc(5);
    w.u8(7);
    assert_eq!(dec_frame(&w.finish()), Err(DecodeError::BadTag { what: "bool", tag: 7 }));
    // Hello.resume flag.
    let mut w = hdr(1);
    w.u16(1);
    w.str("n");
    w.u8(3);
    assert_eq!(dec_frame(&w.finish()), Err(DecodeError::BadTag { what: "bool", tag: 3 }));
    // Presence flags: pointer, focus, caret, active.
    let good = Presence { pointer: Some([1.0, 2.0, 3.0]), selection: vec![oid(1, 1)], focus: Some(key()), caret: Some((1, 2)), active: true, ..Default::default() }.to_bytes();
    let n = good.len();
    // active is the last byte before the name; caret flag is 9 bytes before it.
    let mut m = good.clone();
    m[n - 1 - 4] = 2; // the empty name follows it
    assert_eq!(Presence::from_bytes(&m, lim()), Err(DecodeError::BadTag { what: "bool", tag: 2 }));
    let mut m = good.clone();
    m[4] = 2; // pointer flag follows the u32 color
    assert_eq!(Presence::from_bytes(&m, lim()), Err(DecodeError::BadTag { what: "bool", tag: 2 }));
}

// ----------------------------------------------------------------- trailing

#[test]
fn trailing_bytes_are_rejected_everywhere() {
    for f in all_frames() {
        let mut b = f.to_bytes();
        b.push(0);
        assert_eq!(dec_frame(&b), Err(DecodeError::Trailing), "{f:?}");
    }
    for op in all_ops() {
        let mut b = op.to_bytes();
        b.push(0);
        assert_eq!(StateOp::from_bytes(&b, lim()), Err(DecodeError::Trailing), "{op:?}");
    }
    for v in all_values() {
        let mut b = v.to_bytes();
        b.push(0);
        assert_eq!(Value::from_bytes(&b, lim()), Err(DecodeError::Trailing), "{v:?}");
    }
    for p in all_presence() {
        let mut b = p.to_bytes();
        b.extend_from_slice(&[1, 2, 3]);
        assert_eq!(Presence::from_bytes(&b, lim()), Err(DecodeError::Trailing));
    }
    let mut b = doc().to_bytes();
    b.push(b'x');
    assert_eq!(DocumentId::from_bytes(&b, lim()), Err(DecodeError::Trailing));
    let mut b = oid(1, 2).to_bytes();
    b.push(0);
    assert_eq!(ObjectId::from_bytes(&b, lim()), Err(DecodeError::Trailing));
}

// ------------------------------------------------------- structural limits

#[test]
fn a_frame_larger_than_max_frame_is_rejected_before_parsing() {
    let big = vec![0u8; lim().max_frame + 1];
    assert_eq!(dec_frame(&big), Err(DecodeError::TooLarge("frame")));
    // Even garbage that would otherwise fail as bad magic reports size first.
    let ping = Frame::Ping { t: 5 }.to_bytes();
    assert_eq!(ping.len(), 10);
    let exact = Limits { max_frame: 10, ..lim() };
    assert_eq!(Frame::from_bytes(&ping, exact), Ok(Frame::Ping { t: 5 }));
    let under = Limits { max_frame: 9, ..lim() };
    assert_eq!(Frame::from_bytes(&ping, under), Err(DecodeError::TooLarge("frame")));
}

#[test]
fn a_large_op_frame_is_rejected_under_a_small_max_frame() {
    let f = Frame::Submit { doc: doc(), n: 1, op: vec![0; 100] };
    let small = Limits { max_frame: 64, ..lim() };
    assert_eq!(Frame::from_bytes(&f.to_bytes(), small), Err(DecodeError::TooLarge("frame")));
    assert_eq!(Frame::from_bytes(&f.to_bytes(), lim()), Ok(f));
}

#[test]
fn nested_batch_is_rejected_on_decode() {
    let nested = StateOp::Batch(vec![StateOp::Batch(vec![])]);
    assert_eq!(StateOp::from_bytes(&nested.to_bytes(), lim()), Err(DecodeError::Invalid("nested batch")));
    // Deeper, with real ops around it.
    let o = oid(1, 1);
    let nested = StateOp::Batch(vec![StateOp::Delete { obj: o }, StateOp::Batch(vec![StateOp::Delete { obj: o }])]);
    assert_eq!(StateOp::from_bytes(&nested.to_bytes(), lim()), Err(DecodeError::Invalid("nested batch")));
    // A flat batch is fine.
    let flat = StateOp::Batch(vec![StateOp::Delete { obj: o }, StateOp::Delete { obj: o }]);
    assert_eq!(StateOp::from_bytes(&flat.to_bytes(), lim()), Ok(flat));
}

#[test]
fn a_list_containing_bytes_is_rejected_on_decode() {
    let v = Value::List(vec![Value::Bytes(vec![1])]);
    assert_eq!(Value::from_bytes(&v.to_bytes(), lim()), Err(DecodeError::BadTag { what: "value", tag: 5 }));
    // Also in the middle of a list of valid elements.
    let v = Value::List(vec![Value::Int(1), Value::Bytes(vec![]), Value::Int(2)]);
    assert!(Value::from_bytes(&v.to_bytes(), lim()).is_err());
    // And as an op payload.
    let op = StateOp::Set { obj: oid(1, 1), field: 0, value: Value::List(vec![Value::Bytes(vec![0])]) };
    assert!(StateOp::from_bytes(&op.to_bytes(), lim()).is_err());
    // A top-level Bytes value is fine.
    assert!(Value::from_bytes(&Value::Bytes(vec![1]).to_bytes(), lim()).is_ok());
}

#[test]
fn nan_or_infinite_pointer_is_rejected() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::from_bits(0x7FC0_1234)] {
        for slot in 0..3 {
            let mut p = [0.0f32; 3];
            p[slot] = bad;
            let b = Presence { pointer: Some(p), ..Default::default() }.to_bytes();
            assert_eq!(Presence::from_bytes(&b, lim()), Err(DecodeError::Invalid("pointer")), "{bad} in slot {slot}");
        }
    }
    // Large but finite is fine.
    let b = Presence { pointer: Some([f32::MAX, f32::MIN, 0.0]), ..Default::default() }.to_bytes();
    assert!(Presence::from_bytes(&b, lim()).is_ok());
}

#[test]
fn presence_selection_count_above_the_cap_is_rejected() {
    let mut w = Writer::new();
    w.u32(0);
    w.bool(false);
    w.u32(presence::MAX_SELECTION as u32 + 1);
    for i in 0..=presence::MAX_SELECTION as u64 {
        oid(1, i).encode(&mut w);
    }
    w.bool(false);
    w.bool(false);
    w.bool(false);
    assert_eq!(Presence::from_bytes(&w.finish(), lim()), Err(DecodeError::TooLarge("selection")));
}

#[test]
fn snapshot_chunk_index_and_total_are_validated() {
    let mk = |index: u32, total: u32| {
        let mut w = with_doc(7);
        w.u64(1);
        w.u32(index);
        w.u32(total);
        w.u64(0);
        w.bytes(&[1]);
        w.finish()
    };
    assert_eq!(dec_frame(&mk(0, 0)), Err(DecodeError::Invalid("chunk index")));
    assert_eq!(dec_frame(&mk(1, 1)), Err(DecodeError::Invalid("chunk index")));
    assert_eq!(dec_frame(&mk(5, 2)), Err(DecodeError::Invalid("chunk index")));
    assert_eq!(dec_frame(&mk(u32::MAX, u32::MAX)), Err(DecodeError::Invalid("chunk index")));
    assert!(dec_frame(&mk(0, 1)).is_ok());
    assert!(dec_frame(&mk(u32::MAX - 1, u32::MAX)).is_ok());
}

#[test]
fn frame_with_a_non_normalized_document_id_is_rejected() {
    for bad in ["level:a//b", "level:./a", "level:a\\b", "level:/a", "level:a/../b", "Level:a", "nokind", "level:", ""] {
        let mut w = hdr(16);
        w.str(bad);
        let r = dec_frame(&w.finish());
        assert!(r.is_err(), "{bad:?} accepted: {r:?}");
    }
    let mut w = hdr(16);
    w.str("level:a/b");
    assert!(dec_frame(&w.finish()).is_ok());
}

#[test]
fn document_id_over_the_wire_bound_is_rejected() {
    let long = format!("level:{}", "a".repeat(ids::MAX_DOC_ID_LEN));
    let mut w = Writer::new();
    w.str(&long);
    assert!(too_large(&DocumentId::from_bytes(&w.finish(), lim())));
    // Exactly at the bound is accepted.
    let ok = format!("level:{}", "a".repeat(ids::MAX_DOC_ID_LEN - 6));
    assert_eq!(ok.len(), ids::MAX_DOC_ID_LEN);
    let mut w = Writer::new();
    w.str(&ok);
    assert_eq!(DocumentId::from_bytes(&w.finish(), lim()).unwrap().as_str(), ok);
}

#[test]
fn document_id_with_bad_utf8_is_rejected() {
    let mut w = Writer::new();
    w.bytes(&[b'l', b':', 0xFF, 0xFE]);
    assert_eq!(DocumentId::from_bytes(&w.finish(), lim()), Err(DecodeError::BadUtf8));
}

// ------------------------------------------------------------ smaller limits

#[test]
fn max_string_is_honored_for_values() {
    let l = Limits { max_string: 9, ..lim() };
    let at = Value::Str("a".repeat(9));
    let over = Value::Str("a".repeat(10));
    assert_eq!(Value::from_bytes(&at.to_bytes(), l), Ok(at));
    assert!(too_large(&Value::from_bytes(&over.to_bytes(), l)));
    // The same bound applies to string elements of lists.
    let list = Value::List(vec![Value::Str("a".repeat(10))]);
    assert!(too_large(&Value::from_bytes(&list.to_bytes(), l)));
    // Bytes have their own bound.
    assert!(Value::from_bytes(&Value::Bytes(vec![0; 10]).to_bytes(), l).is_ok());
}

#[test]
fn max_bytes_is_honored_for_values() {
    let l = Limits { max_bytes: 4, ..lim() };
    assert!(Value::from_bytes(&Value::Bytes(vec![1; 4]).to_bytes(), l).is_ok());
    assert!(too_large(&Value::from_bytes(&Value::Bytes(vec![1; 5]).to_bytes(), l)));
    assert!(Value::from_bytes(&Value::Str("a".repeat(5)).to_bytes(), l).is_ok());
}

#[test]
fn max_list_is_honored_for_values_and_ops() {
    let l = Limits { max_list: 4, ..lim() };
    let list = |n: usize| Value::List((0..n).map(|i| Value::UInt(i as u64)).collect());
    assert!(Value::from_bytes(&list(4).to_bytes(), l).is_ok());
    assert!(too_large(&Value::from_bytes(&list(5).to_bytes(), l)));
    let o = oid(1, 1);
    let create = |n: usize| StateOp::Create { obj: o, class: 0, init: (0..n).map(|_| Value::Bool(true)).collect() };
    assert!(StateOp::from_bytes(&create(4).to_bytes(), l).is_ok());
    assert!(too_large(&StateOp::from_bytes(&create(5).to_bytes(), l)));
    let add = |n: usize| StateOp::SetAdd { obj: o, field: 0, items: (0..n).map(|i| Value::UInt(i as u64)).collect() };
    assert!(StateOp::from_bytes(&add(4).to_bytes(), l).is_ok());
    assert!(too_large(&StateOp::from_bytes(&add(5).to_bytes(), l)));
    let rem = StateOp::SetRemove { obj: o, field: 0, items: (0..5).map(|i| Value::UInt(i)).collect() };
    assert!(too_large(&StateOp::from_bytes(&rem.to_bytes(), l)));
}

#[test]
fn max_batch_is_honored() {
    let l = Limits { max_batch: 2, ..lim() };
    let o = oid(1, 1);
    let batch = |n: usize| StateOp::Batch((0..n).map(|_| StateOp::Delete { obj: o }).collect());
    assert!(StateOp::from_bytes(&batch(2).to_bytes(), l).is_ok());
    assert!(too_large(&StateOp::from_bytes(&batch(3).to_bytes(), l)));
    assert!(StateOp::from_bytes(&batch(3).to_bytes(), lim()).is_ok());
}

#[test]
fn max_presence_is_honored() {
    let l = Limits { max_presence: 16, ..lim() };
    let mk = |n: usize| Frame::Presence { doc: doc(), from: 1, counter: 1, data: vec![0; n] };
    assert_eq!(Frame::from_bytes(&mk(16).to_bytes(), l), Ok(mk(16)));
    assert!(too_large(&Frame::from_bytes(&mk(17).to_bytes(), l)));
    assert!(Frame::from_bytes(&mk(17).to_bytes(), lim()).is_ok());
}

#[test]
fn snapshot_chunk_limit_is_honored_and_zero_means_one() {
    let l = Limits { snapshot_chunk: 8, ..lim() };
    let mk = |n: usize| Frame::SnapshotChunk { doc: doc(), seq: 1, index: 0, total: 1, checksum: 0, data: vec![7; n] };
    assert_eq!(Frame::from_bytes(&mk(8).to_bytes(), l), Ok(mk(8)));
    assert!(too_large(&Frame::from_bytes(&mk(9).to_bytes(), l)));
    let z = Limits { snapshot_chunk: 0, ..lim() };
    assert!(Frame::from_bytes(&mk(1).to_bytes(), z).is_ok());
    assert!(too_large(&Frame::from_bytes(&mk(2).to_bytes(), z)));
}

#[test]
fn fixed_hello_bounds() {
    let hello = |name: String, schemas: Vec<(String, u64)>, auth: Vec<u8>| Frame::Hello { version: 1, name, resume: None, schemas, auth };
    // The decoder admits 256 bytes; the host truncates the stored name to 64 characters.
    assert!(dec_frame(&hello("n".repeat(256), vec![], vec![]).to_bytes()).is_ok());
    assert!(too_large(&dec_frame(&hello("n".repeat(257), vec![], vec![]).to_bytes())));
    assert!(dec_frame(&hello("n".into(), vec![("c".repeat(128), 1)], vec![]).to_bytes()).is_ok());
    assert!(too_large(&dec_frame(&hello("n".into(), vec![("c".repeat(129), 1)], vec![]).to_bytes())));
    let many = |n: usize| (0..n).map(|i| (format!("c{i}"), i as u64)).collect::<Vec<_>>();
    assert!(dec_frame(&hello("n".into(), many(256), vec![]).to_bytes()).is_ok());
    assert!(too_large(&dec_frame(&hello("n".into(), many(257), vec![]).to_bytes())));
    assert!(dec_frame(&hello("n".into(), vec![], vec![0; 4096]).to_bytes()).is_ok());
    assert!(too_large(&dec_frame(&hello("n".into(), vec![], vec![0; 4097]).to_bytes())));
}

#[test]
fn limits_reach_the_reader() {
    let l = Limits { max_list: 3, max_string: 5, ..lim() };
    let r = Reader::new(&[], l);
    assert_eq!(r.limits(), l);
    assert_ne!(r.limits(), lim());
}

#[test]
fn default_limits_are_the_documented_production_values() {
    let l = Limits::default();
    assert_eq!(l.max_frame, 1 << 20);
    assert_eq!(l.max_string, 64 * 1024);
    assert_eq!(l.max_list, 4096);
    assert_eq!(l.max_batch, 256);
    assert_eq!(l.max_presence, 2048);
    // The chunk fits inside a frame with room for the header.
    assert!(l.snapshot_chunk + 128 < l.max_frame);
    // A maximal presence payload fits in a frame too.
    assert!(l.max_presence + 128 < l.max_frame);
}

#[test]
fn a_pose_frame_round_trips_and_rides_the_lossy_lane() {
    let f = Frame::Pose { doc: doc(), from: 3, counter: 77, ts: 123_456, data: vec![1, 2, 3, 4, 5] };
    assert_eq!(f.lane(), Lane::Lossy);
    assert_eq!(dec_frame(&f.to_bytes()), Ok(f));
}
