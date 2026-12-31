// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A key's text, written and read: the grammar's bytes, and nothing of what they mean.
//!
//! This module is the one that is verified. Aeneas translates it to Lean (`proofs/`), where
//! the theorems about it are proved, so it is written in the Rust Aeneas reads: bytes in
//! vectors and slices, loops with no return inside them, no closures, no iterators, no
//! `str` methods. [`Key`](crate::Key)'s text and [`parse`](crate::parse) are this module's,
//! with the step ID rule and the record kinds checked around it.

// `(b'0'..=b'9').contains(&b)` goes through a trait Aeneas does not model, and `is_empty`
// on a vector Aeneas has proved empty is translated to Lean that does not type-check.
#![allow(clippy::manual_range_contains, clippy::len_zero)]

/// A frame as bytes: a step ID, and its passes.
pub struct RawFrame {
    pub step_id: Vec<u8>,
    pub passes: Vec<u32>,
}

/// A record as bytes: its kind's letters, and its number.
pub struct RawRecord {
    pub letters: Vec<u8>,
    pub number: Option<u32>,
}

/// A key as bytes: frames, outermost first, and a record.
pub struct RawKey {
    pub frames: Vec<RawFrame>,
    pub record: Option<RawRecord>,
}

/// What was expected where a text stops being a key.
pub enum Expected {
    /// A step ID: 1 to [`MAX_STEP_ID_LEN`](crate::MAX_STEP_ID_LEN) of `a-z`, `0-9`, `-`.
    StepId,
    /// A number: digits with no leading zero, at most `u32::MAX`.
    Number,
    /// A record kind's lowercase letters.
    Letters,
    /// `.`, `_` or the end, after a frame; the end, after a record.
    End,
    /// A frame or a record: a key is not empty.
    Something,
}

/// Where a text stops being a key, and what was expected there.
pub struct DecodeError {
    pub at: usize,
    pub expected: Expected,
}

/// The longest step ID, in bytes.
pub const MAX_STEP_ID: usize = 64;

pub fn is_digit(b: u8) -> bool {
    b >= b'0' && b <= b'9'
}

pub fn is_lower(b: u8) -> bool {
    b >= b'a' && b <= b'z'
}

pub fn is_id_byte(b: u8) -> bool {
    is_lower(b) || is_digit(b) || b == b'-'
}

/// Write `n` in decimal, with no leading zero.
pub fn encode_u32(n: u32, out: &mut Vec<u8>) {
    let mut digits: Vec<u8> = Vec::new();
    let mut m = n;
    digits.push(b'0' + (m % 10) as u8);
    m /= 10;
    while m > 0 {
        digits.push(b'0' + (m % 10) as u8);
        m /= 10;
    }
    let mut i = digits.len();
    while i > 0 {
        i -= 1;
        out.push(digits[i]);
    }
}

/// Read the decimal number at `start`, up to the first byte that is no digit: the number
/// and where it ends. Refused with no digit, a leading zero, or more than `u32::MAX`.
pub fn decode_u32(bytes: &[u8], start: usize) -> Result<(u32, usize), DecodeError> {
    let refused = DecodeError {
        at: start,
        expected: Expected::Number,
    };
    let mut i = start;
    let mut n: u64 = 0;
    let mut fits = true;
    while i < bytes.len() && is_digit(bytes[i]) {
        if n > u32::MAX as u64 {
            fits = false;
        } else {
            n = n * 10 + (bytes[i] - b'0') as u64;
        }
        i += 1;
    }
    if i == start || !fits || n > u32::MAX as u64 || (bytes[start] == b'0' && i > start + 1) {
        Err(refused)
    } else {
        Ok((n as u32, i))
    }
}

/// Write the bytes of `src`.
pub fn push_all(src: &[u8], out: &mut Vec<u8>) {
    let mut i = 0;
    while i < src.len() {
        out.push(src[i]);
        i += 1;
    }
}

/// Whether `b` is in a run: a record's letters where `letters`, else a step ID's bytes.
pub fn in_run(letters: bool, b: u8) -> bool {
    if letters { is_lower(b) } else { is_id_byte(b) }
}

/// Read the longest run at `start` (see [`in_run`]): its bytes, and where it ends.
pub fn read_run(bytes: &[u8], start: usize, letters: bool) -> (Vec<u8>, usize) {
    let mut i = start;
    let mut run: Vec<u8> = Vec::new();
    while i < bytes.len() && in_run(letters, bytes[i]) {
        run.push(bytes[i]);
        i += 1;
    }
    (run, i)
}

pub fn encode_frame(frame: &RawFrame, out: &mut Vec<u8>) {
    push_all(&frame.step_id, out);
    let mut j = 0;
    while j < frame.passes.len() {
        out.push(b'~');
        encode_u32(frame.passes[j], out);
        j += 1;
    }
}

/// Read the frame at `start`: a step ID and its passes, and where it ends.
pub fn decode_frame(bytes: &[u8], start: usize) -> Result<(RawFrame, usize), DecodeError> {
    let (step_id, mut i) = read_run(bytes, start, false);
    if step_id.len() == 0 || step_id.len() > MAX_STEP_ID {
        return Err(DecodeError {
            at: start,
            expected: Expected::StepId,
        });
    }
    let mut passes: Vec<u32> = Vec::new();
    let mut failed = false;
    let mut error_at = 0;
    while !failed && i < bytes.len() && bytes[i] == b'~' {
        match decode_u32(bytes, i + 1) {
            Ok((n, j)) => {
                passes.push(n);
                i = j;
            }
            Err(e) => {
                failed = true;
                error_at = e.at;
            }
        }
    }
    if failed {
        Err(DecodeError {
            at: error_at,
            expected: Expected::Number,
        })
    } else {
        Ok((RawFrame { step_id, passes }, i))
    }
}

pub fn encode_record(record: &RawRecord, out: &mut Vec<u8>) {
    push_all(&record.letters, out);
    if let Some(n) = record.number {
        encode_u32(n, out);
    }
}

/// Read the record at `start`: lowercase letters, then a number or none.
pub fn decode_record(bytes: &[u8], start: usize) -> Result<(RawRecord, usize), DecodeError> {
    let (letters, i) = read_run(bytes, start, true);
    if letters.len() == 0 {
        return Err(DecodeError {
            at: start,
            expected: Expected::Letters,
        });
    }
    if i < bytes.len() && is_digit(bytes[i]) {
        match decode_u32(bytes, i) {
            Ok((n, j)) => Ok((
                RawRecord {
                    letters,
                    number: Some(n),
                },
                j,
            )),
            Err(e) => Err(e),
        }
    } else {
        Ok((
            RawRecord {
                letters,
                number: None,
            },
            i,
        ))
    }
}

/// The frames as text, joined by `.`.
pub fn encode_path(frames: &[RawFrame], out: &mut Vec<u8>) {
    let mut i = 0;
    while i < frames.len() {
        if i > 0 {
            out.push(b'.');
        }
        encode_frame(&frames[i], out);
        i += 1;
    }
}

/// A key's text.
pub fn encode(key: &RawKey) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    encode_path(&key.frames, &mut out);
    if let Some(record) = &key.record {
        out.push(b'_');
        encode_record(record, &mut out);
    }
    out
}

/// Read a key from its text.
pub fn decode(bytes: &[u8]) -> Result<RawKey, DecodeError> {
    let mut i = 0;
    let mut frames: Vec<RawFrame> = Vec::new();
    let mut failed = false;
    let mut error = DecodeError {
        at: 0,
        expected: Expected::Something,
    };
    if i < bytes.len() && bytes[0] != b'_' {
        let mut more = true;
        while more && !failed {
            match decode_frame(bytes, i) {
                Ok((frame, j)) => {
                    frames.push(frame);
                    i = j;
                    if i < bytes.len() && bytes[i] == b'.' {
                        i += 1;
                    } else {
                        more = false;
                    }
                }
                Err(e) => {
                    failed = true;
                    error = e;
                }
            }
        }
    }
    if failed {
        return Err(error);
    }
    let mut record: Option<RawRecord> = None;
    let mut has_record = false;
    if i < bytes.len() && bytes[i] == b'_' {
        match decode_record(bytes, i + 1) {
            Ok((r, j)) => {
                record = Some(r);
                has_record = true;
                i = j;
            }
            Err(e) => return Err(e),
        }
    }
    if i != bytes.len() {
        Err(DecodeError {
            at: i,
            expected: Expected::End,
        })
    } else if frames.len() == 0 && !has_record {
        Err(DecodeError {
            at: 0,
            expected: Expected::Something,
        })
    } else {
        Ok(RawKey { frames, record })
    }
}

/// A range's prefix: `path`, then the separator `sep`.
pub fn prefix_with(path: &[u8], sep: u8) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    push_all(path, &mut out);
    out.push(sep);
    out
}

/// A range's prefix inside one pass: `path`, `~`, the pass, then the separator `sep`.
pub fn pass_prefix(path: &[u8], pass: u32, sep: u8) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    push_all(path, &mut out);
    out.push(b'~');
    encode_u32(pass, &mut out);
    out.push(sep);
    out
}

/// Whether `text` begins with `prefix`.
pub fn starts_with(text: &[u8], prefix: &[u8]) -> bool {
    if text.len() < prefix.len() {
        return false;
    }
    let mut same = true;
    let mut i = 0;
    while same && i < prefix.len() {
        same = text[i] == prefix[i];
        i += 1;
    }
    same
}

/// The first text past the range of `prefix`, in byte order: `prefix` with its last byte, a
/// separator, made the next byte. `prefix` is not empty and does not end in byte 255.
pub fn prefix_end(prefix: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i + 1 < prefix.len() {
        out.push(prefix[i]);
        i += 1;
    }
    out.push(prefix[prefix.len() - 1] + 1);
    out
}
