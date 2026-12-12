//! Validate inline FHIR attachment bytes and their metadata.
//!
//! # Contents
//! Base64 decoding, byte count and the SHA-1 digest defined by Attachment.hash.
//!
//! # Invariants
//! Memory use is bounded independently of payload size. Never fetch a URL.
//! The primitive validator owns diagnostics for malformed base64 values.

use super::{FhirSchemaErrorCode, FhirValidator, JsonValue, ValidationError};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha1::{Digest, Sha1};

/// Keep the final block until end of input so only it can contain padding.
fn decode(text: &str, mut consume: impl FnMut(&[u8])) -> Option<usize> {
    let mut encoded = [0; 1024];
    let mut decoded = [0; 768];
    let mut used = 0;
    let mut total = 0;
    for b in text.bytes() {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            continue;
        }
        if used == encoded.len() {
            let n = STANDARD.decode_slice(&encoded[..], &mut decoded).ok()?;
            if n != decoded.len() {
                return None;
            }
            consume(&decoded);
            total += n;
            used = 0;
        }
        encoded[used] = b;
        used += 1;
    }
    if used == 0 {
        return None;
    }
    let n = STANDARD.decode_slice(&encoded[..used], &mut decoded).ok()?;
    consume(&decoded[..n]);
    Some(total + n)
}

pub(super) fn valid_base64(text: &str) -> bool {
    decode(text, |_| {}).is_some()
}

/// Enforce questionnaire byte limits against inline bytes even if the declared
/// size is wrong. For a remote attachment only its declared size is available.
pub(super) fn byte_count(value: &JsonValue) -> Option<u64> {
    match value.get("data") {
        Some(data) => decode(data.as_str()?, |_| {}).map(|n| n as u64),
        None => value
            .get("size")
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok())),
    }
}

impl FhirValidator {
    pub(super) fn validate_attachment(
        &self,
        value: &JsonValue,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let Some(data) = value.get("data").and_then(JsonValue::as_str) else {
            return;
        };
        // R4 uses unsignedInt, R5 uses integer64.
        let size = value
            .get("size")
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()));
        let hash = value.get("hash").and_then(JsonValue::as_str);
        if size.is_none() && hash.is_none() {
            return;
        }
        let mut digest = hash.map(|_| Sha1::new());
        let Some(len) = decode(data, |block| {
            if let Some(d) = &mut digest {
                d.update(block);
            }
        }) else {
            return;
        };
        let mut mismatch = |field: &str, message: &str| {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::InvalidValue.to_string(),
                path: self.path_to_vec(&format!("{path}.{field}")),
                message: Some(message.to_owned()),
                value: None,
                expected: None,
                got: None,
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
        };
        if size.is_some_and(|n| usize::try_from(n) != Ok(len)) {
            mismatch(
                "size",
                "Attachment.size differs from the decoded byte count",
            );
        }
        if let (Some(hash), Some(digest)) = (hash, digest) {
            let expected = digest.finalize();
            let mut matches = false;
            let length = decode(hash, |chunk| matches = chunk == expected.as_slice());
            if length.is_some_and(|n| n != expected.len() || !matches) {
                mismatch(
                    "hash",
                    "Attachment.hash differs from the SHA-1 of decoded data",
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_only_at_end_across_decode_blocks() {
        let block = "YWJj".repeat(256);
        assert_eq!(decode(&block, |_| {}), Some(768));
        assert_eq!(decode(&format!("{block}\r\nYQ== "), |_| {}), Some(769));
        assert!(!valid_base64(&format!("{}YQ==YWJj", &block[..1020])));
        for bad in ["", " ", "YWJjZ", "YQ", "YQ=", "YQ=!", "Y===", "YR=="] {
            assert!(!valid_base64(bad), "{bad:?}");
        }
    }
}
