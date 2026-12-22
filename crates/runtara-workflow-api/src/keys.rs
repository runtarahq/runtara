//! Durability keys in paths, and idempotency keys.

/// Check a durability key (`runtara_durable_keys`): a checkpoint id, a
/// signal id, a state key or a wait key. A key is written in a path as it
/// is, as one segment, never encoded: it holds only `a-z`, `0-9`, `-`, `.`,
/// `~` and `_`, which no URL, proxy or relay changes. The error says why a
/// text is not one.
pub fn validate_key(key: &str) -> Result<(), String> {
    runtara_durable_keys::parse(key)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdempotencyKeyError {
    Empty,
    TooLong,
    NotPrintableAscii,
}

/// An `Idempotency-Key` is 1–128 printable ASCII bytes.
pub fn validate_idempotency_key(key: &str) -> Result<(), IdempotencyKeyError> {
    if key.is_empty() {
        return Err(IdempotencyKeyError::Empty);
    }
    if key.len() > 128 {
        return Err(IdempotencyKeyError::TooLong);
    }
    if !key.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(IdempotencyKeyError::NotPrintableAscii);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_checked_against_the_grammar() {
        for key in [
            "charge",
            "each-order~3.charge_e7",
            "_e4",
            "_c",
            "charge_c",
            "each-order~3_c",
            "approve_w",
            "save_s",
        ] {
            assert_eq!(validate_key(key), Ok(()), "{key}");
        }
        for text in [
            "",
            "step/loop[2]/agent:invoke",
            "Charge",
            "charge%2Fx",
            "100%done",
            "ünïcode key",
            "charge_x1",
            "[\"agent\",\"wf\"]",
        ] {
            assert!(validate_key(text).is_err(), "{text}");
        }
    }

    #[test]
    fn idempotency_keys() {
        assert!(validate_idempotency_key("launch-1:42").is_ok());
        assert_eq!(
            validate_idempotency_key(""),
            Err(IdempotencyKeyError::Empty)
        );
        assert_eq!(
            validate_idempotency_key(&"k".repeat(129)),
            Err(IdempotencyKeyError::TooLong)
        );
        assert_eq!(
            validate_idempotency_key("has space"),
            Err(IdempotencyKeyError::NotPrintableAscii)
        );
    }
}
