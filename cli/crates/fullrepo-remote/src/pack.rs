//! Pack codec (§6.1).
//!
//! Wire form: one zstd stream whose decompressed content is
//! `"CVP1" | count:u32be | count × (id:32 | len:u64be | data:len)`.
//!
//! Both directions stream: the encoder copies each object from a reader, the decoder hands
//! out each object as a bounded [`Read`] that verifies its SHA-256 when it reaches the end.
//! Neither ever holds a whole pack (or a whole object) in memory.

use std::io::{self, BufReader, Read, Write};

use sha2::{Digest, Sha256};

use crate::id::ObjectId;

pub const MAGIC: &[u8; 4] = b"CVP1";
/// Per-object size limit: 2 GiB.
pub const MAX_OBJECT_LEN: u64 = 2 * 1024 * 1024 * 1024;
/// MIME type of a pack body.
pub const CONTENT_TYPE: &str = "application/x-fullrepo-pack";
const COPY_BUF: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum PackError {
    #[error("pack I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("not a FullRepo pack (bad magic)")]
    BadMagic,
    #[error("pack is truncated")]
    Truncated,
    #[error("pack has trailing data after the last object")]
    TrailingData,
    #[error("object {id} is {len} bytes, above the 2 GiB limit")]
    ObjectTooLarge { id: ObjectId, len: u64 },
    #[error("object hash mismatch: header says {expected}, content hashes to {actual}")]
    HashMismatch {
        expected: ObjectId,
        actual: ObjectId,
    },
    #[error("pack object count mismatch: declared {declared}, got {actual}")]
    CountMismatch { declared: u32, actual: u32 },
    #[error("object {id}: source provided {actual} bytes, expected {expected}")]
    SourceLength {
        id: ObjectId,
        expected: u64,
        actual: u64,
    },
    #[error("pack entry was used after an earlier error")]
    Poisoned,
}

impl PackError {
    /// True for the integrity/format class (the data itself is bad), false for plain I/O.
    pub fn is_corruption(&self) -> bool {
        !matches!(self, PackError::Io(_))
    }
}

// ---------------------------------------------------------------------------------------
// Encoder
// ---------------------------------------------------------------------------------------

/// Streaming pack encoder. Declare the number of objects up front, [`add`](Self::add)
/// exactly that many, then [`finish`](Self::finish).
pub struct PackWriter<W: Write> {
    enc: zstd::stream::write::Encoder<'static, W>,
    declared: u32,
    written: u32,
    buf: Vec<u8>,
}

impl<W: Write> PackWriter<W> {
    pub fn new(out: W, count: u32) -> Result<Self, PackError> {
        Self::with_level(out, count, 3)
    }

    pub fn with_level(out: W, count: u32, level: i32) -> Result<Self, PackError> {
        let mut enc = zstd::stream::write::Encoder::new(out, level)?;
        enc.include_checksum(true)?;
        enc.write_all(MAGIC)?;
        enc.write_all(&count.to_be_bytes())?;
        Ok(PackWriter {
            enc,
            declared: count,
            written: 0,
            buf: vec![0u8; COPY_BUF],
        })
    }

    /// Append one object, copying exactly `len` bytes from `src`. The content is hashed
    /// while copying; if it does not hash to `id` (e.g. a corrupt local blob) the pack is
    /// unusable and an error is returned, so a corrupt object is never sent.
    pub fn add(&mut self, id: &ObjectId, len: u64, src: &mut dyn Read) -> Result<(), PackError> {
        if self.written >= self.declared {
            return Err(PackError::CountMismatch {
                declared: self.declared,
                actual: self.written.saturating_add(1),
            });
        }
        if len > MAX_OBJECT_LEN {
            return Err(PackError::ObjectTooLarge { id: *id, len });
        }
        self.enc.write_all(id.as_bytes())?;
        self.enc.write_all(&len.to_be_bytes())?;
        let mut hasher = Sha256::new();
        let mut remaining = len;
        while remaining > 0 {
            let want = remaining.min(self.buf.len() as u64) as usize;
            let n = match src.read(&mut self.buf[..want]) {
                Ok(0) => {
                    return Err(PackError::SourceLength {
                        id: *id,
                        expected: len,
                        actual: len - remaining,
                    })
                }
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            hasher.update(&self.buf[..n]);
            self.enc.write_all(&self.buf[..n])?;
            remaining -= n as u64;
        }
        // The source must not be longer than declared.
        let mut probe = [0u8; 1];
        loop {
            match src.read(&mut probe) {
                Ok(0) => break,
                Ok(_) => {
                    return Err(PackError::SourceLength {
                        id: *id,
                        expected: len,
                        actual: len + 1,
                    })
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
        let actual = ObjectId(hasher.finalize().into());
        if actual != *id {
            return Err(PackError::HashMismatch {
                expected: *id,
                actual,
            });
        }
        self.written += 1;
        Ok(())
    }

    /// Finish the zstd frame and return the underlying writer.
    pub fn finish(self) -> Result<W, PackError> {
        if self.written != self.declared {
            return Err(PackError::CountMismatch {
                declared: self.declared,
                actual: self.written,
            });
        }
        Ok(self.enc.finish()?)
    }
}

/// Convenience: encode `objects` (id, len, reader) into `out`.
pub fn encode_pack<W, I, R>(out: W, count: u32, objects: I) -> Result<W, PackError>
where
    W: Write,
    I: IntoIterator<Item = (ObjectId, u64, R)>,
    R: Read,
{
    let mut w = PackWriter::new(out, count)?;
    for (id, len, mut r) in objects {
        w.add(&id, len, &mut r)?;
    }
    w.finish()
}

// ---------------------------------------------------------------------------------------
// Decoder
// ---------------------------------------------------------------------------------------

struct Current {
    id: ObjectId,
    remaining: u64,
    hasher: Sha256,
}

/// Streaming pack decoder.
///
/// ```ignore
/// let mut pack = PackReader::new(body)?;
/// while let Some(mut entry) = pack.next_entry()? {
///     store(entry.id(), entry.len(), &mut entry)?;   // entry: Read, verifies at EOF
/// }
/// ```
/// `next_entry` returns `None` only after the declared count was read and the stream is
/// verified to end there. An entry's `read` returns an `InvalidData` error instead of EOF if
/// its content does not match its id, so a consumer that stores "until EOF" can never
/// commit a corrupt object. After any failure the reader is poisoned and
/// [`failure`](Self::failure) tells why.
pub struct PackReader<R: Read> {
    dec: zstd::stream::read::Decoder<'static, BufReader<R>>,
    declared: u32,
    seen: u32,
    current: Option<Current>,
    failure: Option<PackError>,
    done: bool,
}

impl<R: Read> PackReader<R> {
    /// Start decoding; reads and checks the header.
    pub fn new(inner: R) -> Result<Self, PackError> {
        let dec = zstd::stream::read::Decoder::new(inner)?;
        let mut me = PackReader {
            dec,
            declared: 0,
            seen: 0,
            current: None,
            failure: None,
            done: false,
        };
        let mut header = [0u8; 8];
        me.read_exact_or_truncated(&mut header)?;
        if &header[..4] != MAGIC {
            return Err(PackError::BadMagic);
        }
        me.declared = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
        Ok(me)
    }

    /// Number of objects declared in the header.
    pub fn count(&self) -> u32 {
        self.declared
    }

    /// The error that poisoned this reader, if any.
    pub fn failure(&self) -> Option<&PackError> {
        self.failure.as_ref()
    }

    /// Take the poisoning error, if any.
    pub fn take_failure(&mut self) -> Option<PackError> {
        self.failure.take()
    }

    fn poison(&mut self, e: PackError) -> PackError {
        let report = clone_pack_error(&e);
        self.failure = Some(e);
        report
    }

    fn read_exact_or_truncated(&mut self, buf: &mut [u8]) -> Result<(), PackError> {
        let mut off = 0;
        while off < buf.len() {
            match self.dec.read(&mut buf[off..]) {
                Ok(0) => return Err(PackError::Truncated),
                Ok(n) => off += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(classify_io(e)),
            }
        }
        Ok(())
    }

    /// Advance to the next object. A previous entry that was not read to the end is drained
    /// (and verified) first.
    pub fn next_entry(&mut self) -> Result<Option<PackEntry<'_, R>>, PackError> {
        if self.failure.is_some() {
            return Err(PackError::Poisoned);
        }
        if self.current.is_some() {
            let mut sink = vec![0u8; COPY_BUF];
            loop {
                match self.entry_read(&mut sink) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) => {
                        return Err(self
                            .failure
                            .as_ref()
                            .map(clone_pack_error)
                            .unwrap_or(PackError::Poisoned))
                    }
                }
            }
        }
        if self.seen == self.declared {
            if !self.done {
                // Must be exactly at the end of the decompressed stream (and the zstd
                // decoder only reports EOF at a frame boundary with no input left).
                let mut probe = [0u8; 1];
                loop {
                    match self.dec.read(&mut probe) {
                        Ok(0) => break,
                        Ok(_) => return Err(self.poison(PackError::TrailingData)),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(e) => {
                            let e = classify_io(e);
                            return Err(self.poison(e));
                        }
                    }
                }
                self.done = true;
            }
            return Ok(None);
        }
        let mut head = [0u8; 40];
        if let Err(e) = self.read_exact_or_truncated(&mut head) {
            return Err(self.poison(e));
        }
        let mut idb = [0u8; 32];
        idb.copy_from_slice(&head[..32]);
        let id = ObjectId(idb);
        let mut lenb = [0u8; 8];
        lenb.copy_from_slice(&head[32..]);
        let len = u64::from_be_bytes(lenb);
        if len > MAX_OBJECT_LEN {
            return Err(self.poison(PackError::ObjectTooLarge { id, len }));
        }
        self.seen += 1;
        self.current = Some(Current {
            id,
            remaining: len,
            hasher: Sha256::new(),
        });
        Ok(Some(PackEntry {
            pack: self,
            id,
            len,
        }))
    }

    fn entry_read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.failure.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                PackError::Poisoned,
            ));
        }
        let Some(cur) = self.current.as_mut() else {
            return Ok(0);
        };
        if cur.remaining == 0 {
            let cur = self.current.take().expect("checked above");
            let actual = ObjectId(cur.hasher.finalize().into());
            if actual != cur.id {
                let e = PackError::HashMismatch {
                    expected: cur.id,
                    actual,
                };
                let msg = e.to_string();
                self.failure = Some(e);
                return Err(io::Error::new(io::ErrorKind::InvalidData, msg));
            }
            // Keep a finished marker so further reads of this entry return EOF.
            return Ok(0);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let want = cur.remaining.min(buf.len() as u64) as usize;
        let n = loop {
            match self.dec.read(&mut buf[..want]) {
                Ok(n) => break n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    let msg = e.to_string();
                    let kind = e.kind();
                    self.failure = Some(classify_io(e));
                    return Err(io::Error::new(kind, msg));
                }
            }
        };
        if n == 0 {
            self.failure = Some(PackError::Truncated);
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                PackError::Truncated.to_string(),
            ));
        }
        let cur = self.current.as_mut().expect("still present");
        cur.hasher.update(&buf[..n]);
        cur.remaining -= n as u64;
        // The bytes returned now are not yet verified; the consumer only ever sees EOF
        // (Ok(0)) after successful verification.
        Ok(n)
    }
}

/// I/O errors (transport failures, including a body cut short under a Content-Length, and
/// zstd decoding errors) stay `Io`, which callers may retry. `Truncated` is reserved for a
/// cleanly ended stream that is shorter than its header promised.
fn classify_io(e: io::Error) -> PackError {
    PackError::Io(e)
}

fn clone_pack_error(e: &PackError) -> PackError {
    match e {
        PackError::Io(io) => PackError::Io(io::Error::new(io.kind(), io.to_string())),
        PackError::BadMagic => PackError::BadMagic,
        PackError::Truncated => PackError::Truncated,
        PackError::TrailingData => PackError::TrailingData,
        PackError::ObjectTooLarge { id, len } => PackError::ObjectTooLarge { id: *id, len: *len },
        PackError::HashMismatch { expected, actual } => PackError::HashMismatch {
            expected: *expected,
            actual: *actual,
        },
        PackError::CountMismatch { declared, actual } => PackError::CountMismatch {
            declared: *declared,
            actual: *actual,
        },
        PackError::SourceLength {
            id,
            expected,
            actual,
        } => PackError::SourceLength {
            id: *id,
            expected: *expected,
            actual: *actual,
        },
        PackError::Poisoned => PackError::Poisoned,
    }
}

/// One object of a pack being decoded. Reading it yields exactly `len()` bytes, then EOF —
/// or an `InvalidData` error if the content does not hash to `id()`.
pub struct PackEntry<'a, R: Read> {
    pack: &'a mut PackReader<R>,
    id: ObjectId,
    len: u64,
}

impl<R: Read> PackEntry<'_, R> {
    /// The id declared in the pack (verified against the content at EOF).
    pub fn id(&self) -> ObjectId {
        self.id
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Read the remainder and verify it; returns the error that a short consumer would
    /// otherwise only see on its next read.
    pub fn verify_to_end(&mut self) -> Result<(), PackError> {
        let mut sink = vec![0u8; COPY_BUF];
        loop {
            match self.read(&mut sink) {
                Ok(0) => return Ok(()),
                Ok(_) => {}
                Err(e) => {
                    return Err(self
                        .pack
                        .failure
                        .as_ref()
                        .map(clone_pack_error)
                        .unwrap_or(PackError::Io(e)))
                }
            }
        }
    }
}

impl<R: Read> Read for PackEntry<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.pack.entry_read(buf)
    }
}

/// Decode a whole pack, calling `f(id, len, reader)` for each object, and verify the end of
/// the stream. Convenience for tests and small packs; still streaming.
pub fn decode_pack<R, F>(inner: R, mut f: F) -> Result<u32, PackError>
where
    R: Read,
    F: FnMut(ObjectId, u64, &mut dyn Read) -> io::Result<()>,
{
    let mut pack = PackReader::new(inner)?;
    while let Some(mut entry) = pack.next_entry()? {
        let id = entry.id();
        let len = entry.len();
        let res = f(id, len, &mut entry);
        let verify = entry.verify_to_end();
        if let Some(e) = pack.take_failure() {
            return Err(e);
        }
        res?;
        verify?;
    }
    Ok(pack.count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn build(objs: &[Vec<u8>]) -> Vec<u8> {
        encode_pack(
            Vec::new(),
            objs.len() as u32,
            objs.iter()
                .map(|o| (ObjectId::hash_bytes(o), o.len() as u64, &o[..])),
        )
        .unwrap()
    }

    fn raw_body(objs: &[Vec<u8>]) -> Vec<u8> {
        let mut v = MAGIC.to_vec();
        v.extend_from_slice(&(objs.len() as u32).to_be_bytes());
        for o in objs {
            v.extend_from_slice(ObjectId::hash_bytes(o).as_bytes());
            v.extend_from_slice(&(o.len() as u64).to_be_bytes());
            v.extend_from_slice(o);
        }
        v
    }

    fn decode_all(bytes: &[u8]) -> Result<Vec<(ObjectId, Vec<u8>)>, PackError> {
        let mut out = Vec::new();
        decode_pack(bytes, |id, _len, r| {
            let mut v = Vec::new();
            r.read_to_end(&mut v)?;
            out.push((id, v));
            Ok(())
        })?;
        Ok(out)
    }

    #[test]
    fn roundtrip_known_pack() {
        let objs = vec![b"hello\n".to_vec(), Vec::new()];
        let packed = build(&objs);
        let decompressed = zstd::decode_all(&packed[..]).unwrap();
        assert_eq!(decompressed, raw_body(&objs));
        let got = decode_all(&packed).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].1, b"hello\n");
        assert_eq!(got[1].0, ObjectId::hash_bytes(b""));
    }

    #[test]
    fn empty_pack() {
        let packed = build(&[]);
        assert!(decode_all(&packed).unwrap().is_empty());
    }

    #[test]
    fn encoder_rejects_wrong_hash_and_count() {
        let mut w = PackWriter::new(Vec::new(), 1).unwrap();
        let bad = ObjectId::hash_bytes(b"x");
        assert!(matches!(
            w.add(&bad, 1, &mut &b"y"[..]),
            Err(PackError::HashMismatch { .. })
        ));
        let w = PackWriter::new(Vec::new(), 2).unwrap();
        assert!(matches!(w.finish(), Err(PackError::CountMismatch { .. })));
        let mut w = PackWriter::new(Vec::new(), 1).unwrap();
        let id = ObjectId::hash_bytes(b"ab");
        assert!(matches!(
            w.add(&id, 2, &mut &b"a"[..]),
            Err(PackError::SourceLength { .. })
        ));
        let mut w = PackWriter::new(Vec::new(), 1).unwrap();
        assert!(matches!(
            w.add(&id, 2, &mut &b"abc"[..]),
            Err(PackError::SourceLength { .. })
        ));
    }

    #[test]
    fn decoder_rejects_bad_magic_trailing_and_count() {
        let mut raw = raw_body(&[b"a".to_vec()]);
        raw[0] = b'X';
        let c = zstd::encode_all(&raw[..], 3).unwrap();
        assert!(matches!(decode_all(&c), Err(PackError::BadMagic)));

        let mut raw = raw_body(&[b"a".to_vec()]);
        raw.push(0);
        let c = zstd::encode_all(&raw[..], 3).unwrap();
        assert!(matches!(decode_all(&c), Err(PackError::TrailingData)));

        // Declares 2, contains 1.
        let mut raw = raw_body(&[b"a".to_vec()]);
        raw[7] = 2;
        let c = zstd::encode_all(&raw[..], 3).unwrap();
        assert!(matches!(decode_all(&c), Err(PackError::Truncated)));

        // Garbage after the zstd frame.
        let mut c = build(&[b"a".to_vec()]);
        c.extend_from_slice(b"junk");
        assert!(decode_all(&c).is_err());
    }

    #[test]
    fn decoder_rejects_oversized_object() {
        let mut raw = MAGIC.to_vec();
        raw.extend_from_slice(&1u32.to_be_bytes());
        raw.extend_from_slice(&[0u8; 32]);
        raw.extend_from_slice(&(MAX_OBJECT_LEN + 1).to_be_bytes());
        let c = zstd::encode_all(&raw[..], 3).unwrap();
        assert!(matches!(
            decode_all(&c),
            Err(PackError::ObjectTooLarge { .. })
        ));
    }

    #[test]
    fn corrupt_entry_read_never_reports_clean_eof() {
        let mut raw = raw_body(&[b"hello\n".to_vec()]);
        let last = raw.len() - 1;
        raw[last] ^= 1;
        let c = zstd::encode_all(&raw[..], 3).unwrap();
        let mut pack = PackReader::new(&c[..]).unwrap();
        let mut e = pack.next_entry().unwrap().unwrap();
        let mut v = Vec::new();
        let err = e.read_to_end(&mut v).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(matches!(
            pack.failure(),
            Some(PackError::HashMismatch { .. })
        ));
        assert!(pack.next_entry().is_err());
    }

    #[test]
    fn unread_entries_are_drained_and_verified() {
        let objs = vec![b"one".to_vec(), b"two".to_vec()];
        let packed = build(&objs);
        let mut pack = PackReader::new(&packed[..]).unwrap();
        let mut n = 0;
        while let Some(_e) = pack.next_entry().unwrap() {
            n += 1;
        }
        assert_eq!(n, 2);

        let mut raw = raw_body(&objs);
        raw[48] ^= 0xff; // first byte of "one" (8 header + 32 id + 8 len)
        let c = zstd::encode_all(&raw[..], 3).unwrap();
        let mut pack = PackReader::new(&c[..]).unwrap();
        let _ = pack.next_entry().unwrap().unwrap();
        assert!(matches!(
            pack.next_entry(),
            Err(PackError::HashMismatch { .. })
        ));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn prop_roundtrip(objs in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..300), 0..8)) {
            let packed = build(&objs);
            let got = decode_all(&packed).unwrap();
            prop_assert_eq!(got.len(), objs.len());
            for (g, o) in got.iter().zip(objs.iter()) {
                prop_assert_eq!(&g.1, o);
                prop_assert_eq!(g.0, ObjectId::hash_bytes(o));
            }
        }

        /// Flipping any byte of the decompressed body is always detected.
        #[test]
        fn prop_flipped_body_byte_detected(
            objs in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..64), 1..5),
            pos in any::<prop::sample::Index>(),
            mask in 1u8..=255,
        ) {
            let mut raw = raw_body(&objs);
            let i = pos.index(raw.len());
            raw[i] ^= mask;
            let c = zstd::encode_all(&raw[..], 1).unwrap();
            prop_assert!(decode_all(&c).is_err());
        }

        /// Flipping any byte of the compressed stream never yields wrong objects: either it
        /// is rejected, or (if zstd happens to decode it identically) the output is exact.
        #[test]
        fn prop_flipped_compressed_byte_safe(
            objs in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..64), 1..5),
            pos in any::<prop::sample::Index>(),
            mask in 1u8..=255,
        ) {
            let mut c = build(&objs);
            let i = pos.index(c.len());
            c[i] ^= mask;
            if let Ok(got) = decode_all(&c) {
                let want: Vec<_> = objs.iter().map(|o| (ObjectId::hash_bytes(o), o.clone())).collect();
                prop_assert_eq!(got, want);
            }
        }

        /// Any truncation of the compressed stream is rejected.
        #[test]
        fn prop_truncation_detected(
            objs in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..64), 0..5),
            cut in any::<prop::sample::Index>(),
        ) {
            let c = build(&objs);
            let n = cut.index(c.len());
            prop_assert!(decode_all(&c[..n]).is_err());
        }

        /// Any truncation of the decompressed body (re-compressed validly) is rejected.
        #[test]
        fn prop_body_truncation_detected(
            objs in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..64), 0..5),
            cut in any::<prop::sample::Index>(),
        ) {
            let raw = raw_body(&objs);
            let n = cut.index(raw.len());
            let c = zstd::encode_all(&raw[..n], 1).unwrap();
            prop_assert!(decode_all(&c).is_err());
        }
    }
}
